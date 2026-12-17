use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_channel::Sender;
use ditto_core::History;
use ditto_core::rich_text::{RichDocument, StyleChange, TextStyle};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::language::Language;
use crate::popup::button;
use crate::rich_view::rich_view;
use crate::theme::Palette;
use crate::win32::{Event, Listener};

pub struct Draft {
    pub id: Option<i64>,
    pub label: String,
    pub text: String,
    pub rtf: Option<Vec<u8>>,
    pub html: Option<Vec<u8>>,
}

impl Draft {
    fn new(language: &Language) -> Self {
        Self {
            id: None,
            label: language.new_clip(),
            text: String::new(),
            rtf: None,
            html: None,
        }
    }
}

struct Tab {
    id: Option<i64>,
    label: String,
    doc: RichDocument,
    saved_doc: RichDocument,
    has_rich: bool,
    pending_style: Option<TextStyle>,
    show_preview: bool,
    input: Entity<TextareaState>,
    _changes: Subscription,
}

#[derive(Clone, Copy)]
enum Close {
    Tab,
    Window,
}

pub struct ClipEditor {
    history: Rc<RefCell<History>>,
    database: (Rc<Cell<u64>>, u64),
    listener: Rc<Listener>,
    events: Sender<Event>,
    group: i64,
    theme: Palette,
    language: Rc<RefCell<Language>>,
    tabs: Vec<Tab>,
    active: usize,
    update_description: bool,
    confirm: Option<Close>,
    status: Option<(String, bool)>,
    _keys: Subscription,
}

impl ClipEditor {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        history: Rc<RefCell<History>>,
        database: (Rc<Cell<u64>>, u64),
        listener: Rc<Listener>,
        events: Sender<Event>,
        group: i64,
        theme: Palette,
        language: Rc<RefCell<Language>>,
        drafts: Vec<Draft>,
        cx: &mut App,
    ) -> Task<Result<(AnyWindowHandle, Entity<Self>)>> {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(610.), px(420.)),
                    cx,
                ))),
                is_minimizable: false,
                ..Default::default()
            },
            cx,
            move |window, cx| {
                window.set_window_title(&language.borrow().editor_title());
                cx.new(|cx: &mut Context<Self>| {
                    let window_id = window.window_handle().window_id();
                    let view = cx.weak_entity();
                    let keys = cx.intercept_keystrokes(move |event, window, cx| {
                        if window.window_handle().window_id() == window_id {
                            let _ = view.update(cx, |view, cx| {
                                view.key_down(&event.keystroke, window, cx);
                            });
                        }
                    });
                    let view = cx.weak_entity();
                    window.on_window_should_close(cx, move |_, cx| {
                        view.update(cx, |view, cx| view.can_close(Close::Window, cx))
                            .unwrap_or(true)
                    });
                    let mut editor = Self {
                        history,
                        database,
                        listener,
                        events,
                        group,
                        theme,
                        language,
                        tabs: drafts
                            .into_iter()
                            .map(|draft| Self::tab(draft, window, cx))
                            .collect(),
                        active: 0,
                        update_description: true,
                        confirm: None,
                        status: None,
                        _keys: keys,
                    };
                    if editor.tabs.is_empty() {
                        let draft = Draft::new(&editor.language.borrow());
                        editor.tabs.push(Self::tab(draft, window, cx));
                    }
                    editor.focus(window, cx);
                    editor
                })
            },
        )
    }

    fn tab(draft: Draft, window: &mut Window, cx: &mut Context<Self>) -> Tab {
        let normalize = |text: &str| text.replace("\r\n", "\n").replace('\r', "\n");
        let mut doc = draft
            .rtf
            .as_deref()
            .map(RichDocument::from_rtf)
            .filter(|doc| !doc.runs.is_empty())
            .or_else(|| {
                draft
                    .html
                    .as_deref()
                    .map(RichDocument::from_html)
                    .filter(|doc| !doc.runs.is_empty())
            })
            .unwrap_or_else(|| RichDocument::from_plain(&normalize(&draft.text)));
        let text = normalize(&doc.plain_text());
        doc.sync_plain_text(&text, None);
        let has_rich = draft.rtf.is_some() || draft.html.is_some();
        let input = cx.new(|cx| TextareaState::new(window, cx).default_value(text));
        let changes = cx.subscribe(&input, |view, input, event, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(tab) = view.tabs.iter_mut().find(|tab| tab.input == input)
            {
                tab.doc
                    .sync_plain_text(&input.read(cx).value(), tab.pending_style.as_ref());
                cx.notify();
            }
        });
        Tab {
            id: draft.id,
            label: draft.label,
            saved_doc: doc.clone(),
            doc,
            has_rich,
            pending_style: None,
            show_preview: has_rich,
            input,
            _changes: changes,
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.tabs[self.active].input.read(cx).focus_handle(cx), cx);
    }

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = Draft::new(&self.language.borrow());
        self.tabs.push(Self::tab(draft, window, cx));
        self.active = self.tabs.len() - 1;
        self.status = None;
        self.focus(window, cx);
        cx.notify();
    }

    fn save(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        if self.database.0.get() != self.database.1 {
            self.status = Some((self.language.borrow().database_editor_changed(), true));
            cx.notify();
            return false;
        }
        let tab = &mut self.tabs[index];
        let value = tab.input.read(cx).value();
        tab.doc.sync_plain_text(&value, tab.pending_style.as_ref());
        if value.is_empty() {
            self.status = Some((self.language.borrow().editor_enter_text(), true));
            cx.notify();
            return false;
        }
        if tab.saved_doc == tab.doc {
            return true;
        }
        let rich = tab.has_rich || !tab.doc.is_plain();
        let result = self.history.borrow_mut().save_clip_rich(
            tab.id,
            self.group,
            &value,
            rich.then(|| tab.doc.to_rtf()),
            rich.then(|| tab.doc.to_cf_html()),
            self.update_description,
        );
        match result {
            Ok(id) => {
                if tab.id.is_none() || self.update_description {
                    tab.label = value.chars().take(30).collect();
                }
                tab.id = Some(id);
                tab.has_rich = rich;
                tab.saved_doc = tab.doc.clone();
                self.status = Some((self.language.borrow().editor_clip_saved(), false));
                let _ = self.events.try_send(Event::HistoryChanged);
            }
            Err(ref error) => {
                self.status = Some((self.language.borrow().editor_save_error(error), true));
            }
        }
        cx.notify();
        result.is_ok()
    }

    fn dirty(&self, index: usize, cx: &App) -> bool {
        let tab = &self.tabs[index];
        tab.doc != tab.saved_doc
            || tab.input.read(cx).value().as_ref() != tab.saved_doc.plain_text()
    }

    fn format(
        &mut self,
        change: impl FnOnce(&TextStyle) -> StyleChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.confirm.is_some() {
            return;
        }
        let tab = &mut self.tabs[self.active];
        let input = tab.input.read(cx);
        let range = input.selected_range();
        tab.doc
            .sync_plain_text(&input.value(), tab.pending_style.as_ref());
        let current = tab.doc.style_at(range.clone());
        if range.is_empty() {
            let style = tab.pending_style.get_or_insert(current);
            change(style).apply(style);
        } else {
            tab.pending_style = None;
            tab.doc.apply_style_change(range, change(&current));
        }
        tab.show_preview = true;
        self.focus(window, cx);
        cx.notify();
    }

    fn indices(&self, close: Close) -> std::ops::Range<usize> {
        match close {
            Close::Tab => self.active..self.active + 1,
            Close::Window => 0..self.tabs.len(),
        }
    }

    fn save_changed(&mut self, close: Close, cx: &mut Context<Self>) -> bool {
        for index in self.indices(close) {
            if self.dirty(index, cx) && !self.save(index, cx) {
                return false;
            }
        }
        true
    }

    fn can_close(&mut self, close: Close, cx: &mut Context<Self>) -> bool {
        if self.indices(close).any(|index| self.dirty(index, cx)) {
            self.confirm = Some(close);
            cx.notify();
            false
        } else {
            true
        }
    }

    fn close(&mut self, close: Close, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm = None;
        if matches!(close, Close::Window) || self.tabs.len() == 1 {
            window.remove_window();
        } else {
            self.tabs.remove(self.active);
            self.active = self.active.min(self.tabs.len() - 1);
            self.status = None;
            self.focus(window, cx);
            cx.notify();
        }
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_close(Close::Tab, cx) {
            self.close(Close::Tab, window, cx);
        }
    }

    fn save_copy_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save(self.active, cx)
            && let Some(id) = self.tabs[self.active].id
        {
            let result = self
                .history
                .borrow()
                .formats(id)
                .map_err(anyhow::Error::from)
                .and_then(|formats| self.listener.copy_clip(&formats));
            match result {
                Ok(()) => self.close(Close::Tab, window, cx),
                Err(error) => {
                    self.status = Some((self.language.borrow().editor_copy_error(&error), true));
                    cx.notify();
                }
            }
        }
    }

    fn key_down(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let mods = key.modifiers;
        if mods.alt || mods.platform {
            return;
        }
        if self.confirm.is_some() {
            if key.key == "escape" {
                self.confirm = None;
                self.focus(window, cx);
                cx.notify();
            } else {
                return;
            }
        } else {
            match (mods.control, mods.shift, key.key.as_str()) {
                (true, false, "b") => self.format(toggle_bold, window, cx),
                (true, false, "i") => self.format(toggle_italic, window, cx),
                (true, false, "u") => self.format(toggle_underline, window, cx),
                (true, false, "n") => self.new_tab(window, cx),
                (true, false, "s") => {
                    self.save(self.active, cx);
                }
                (true, true, "s") => {
                    self.save_changed(Close::Window, cx);
                }
                (false, false, "escape") => self.request_close(window, cx),
                (false, true, "escape") => self.save_copy_close(window, cx),
                _ => return,
            }
        }
        cx.stop_propagation();
        window.prevent_default();
    }
}

fn toggle_bold(style: &TextStyle) -> StyleChange {
    StyleChange::Bold(!style.bold)
}

fn toggle_italic(style: &TextStyle) -> StyleChange {
    StyleChange::Italic(!style.italic)
}

fn toggle_underline(style: &TextStyle) -> StyleChange {
    StyleChange::Underline(!style.underline)
}

fn toggle_strikethrough(style: &TextStyle) -> StyleChange {
    StyleChange::Strikethrough(!style.strikethrough)
}

const FONT_SIZES: [f32; 6] = [10., 12., 14., 16., 18., 24.];
const COLORS: [(&str, Option<u32>); 6] = [
    ("Default", None),
    ("Red", Some(0xb91c1c)),
    ("Blue", Some(0x1557b0)),
    ("Green", Some(0x19733c)),
    ("Orange", Some(0xc05014)),
    ("Purple", Some(0x793da8)),
];

impl Render for ClipEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let lang = self.language.borrow();
        let tab = &self.tabs[self.active];
        let range = tab.input.read(cx).selected_range();
        let style = tab
            .pending_style
            .as_ref()
            .filter(|_| range.is_empty())
            .cloned()
            .unwrap_or_else(|| tab.doc.style_at(range));
        let toggle: [fn(&TextStyle) -> StyleChange; 4] = [
            toggle_bold,
            toggle_italic,
            toggle_underline,
            toggle_strikethrough,
        ];
        let format_labels = [
            lang.editor_bold(),
            lang.editor_italic(),
            lang.editor_underline(),
            lang.editor_strikethrough(),
        ];
        let clip_fallback = lang.editor_clip_fallback();
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family("Segoe UI")
            .text_size(px(13.))
            .text_color(rgb(theme.odd_text))
            .bg(rgb(theme.main_bg))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .when(self.confirm.is_some(), |bar| bar.opacity(0.5).occlude())
                    .child(
                        button(theme, "new-clip-tab", lang.editor_new())
                            .on_click(cx.listener(|view, _, window, cx| view.new_tab(window, cx))),
                    )
                    .child(
                        button(theme, "save-clip", lang.editor_save()).on_click(cx.listener(
                            |view, _, _, cx| {
                                view.save(view.active, cx);
                            },
                        )),
                    )
                    .child(
                        button(theme, "save-all-clips", lang.editor_save_all()).on_click(
                            cx.listener(|view, _, _, cx| {
                                view.save_changed(Close::Window, cx);
                            }),
                        ),
                    )
                    .child(
                        button(theme, "save-copy-clip", lang.editor_save_close_copy()).on_click(
                            cx.listener(|view, _, window, cx| view.save_copy_close(window, cx)),
                        ),
                    )
                    .child(button(theme, "close-clip", lang.editor_close()).on_click(
                        cx.listener(|view, _, window, cx| view.request_close(window, cx)),
                    )),
            )
            .child(
                div()
                    .id("editor-tabs")
                    .flex()
                    .overflow_x_scroll()
                    .pl_1()
                    .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                        button(
                            theme,
                            ("editor-tab", index),
                            tab.label
                                .lines()
                                .next()
                                .unwrap_or(&clip_fallback)
                                .to_owned(),
                        )
                        .rounded_none()
                        .border_1()
                        .border_color(rgb(theme.border))
                        .when(index == self.active, |tab| tab.bg(rgb(theme.odd_bg)))
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                if view.confirm.is_none() {
                                    view.active = index;
                                    view.status = None;
                                    view.focus(window, cx);
                                    cx.notify();
                                }
                            },
                        ))
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .when(self.confirm.is_some(), |bar| bar.opacity(0.5).occlude())
                    .children(
                        ["B", "I", "U", "S"]
                            .into_iter()
                            .zip(format_labels)
                            .zip(toggle)
                            .zip([
                                style.bold,
                                style.italic,
                                style.underline,
                                style.strikethrough,
                            ])
                            .map(|(((label, aria), change), active)| {
                                button(theme, label, label)
                                    .aria_label(aria)
                                    .when(active, |button| {
                                        button
                                            .bg(rgb(theme.selected_bg))
                                            .text_color(rgb(theme.selected_text))
                                    })
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.format(change, window, cx)
                                    }))
                            }),
                    )
                    .children(FONT_SIZES.into_iter().enumerate().map(|(index, size)| {
                        button(theme, ("editor-font-size", index), size.to_string())
                            .when(style.font_size_pt == Some(size), |button| {
                                button
                                    .bg(rgb(theme.selected_bg))
                                    .text_color(rgb(theme.selected_text))
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.format(|_| StyleChange::FontSize(Some(size)), window, cx);
                            }))
                    }))
                    .children(COLORS.into_iter().map(|(name, color)| {
                        button(theme, name, "")
                            .aria_label(lang.editor_color_name(name))
                            .when(style.color == color, |button| {
                                button.bg(rgb(theme.selected_bg))
                            })
                            .child(
                                div()
                                    .size(px(12.))
                                    .rounded_sm()
                                    .bg(rgb(color.unwrap_or(theme.odd_text))),
                            )
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.format(|_| StyleChange::Color(color), window, cx);
                            }))
                    }))
                    .child(
                        button(theme, "editor-preview-toggle", lang.editor_preview())
                            .when(tab.show_preview, |button| {
                                button
                                    .bg(rgb(theme.selected_bg))
                                    .text_color(rgb(theme.selected_text))
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                if view.confirm.is_none() {
                                    let tab = &mut view.tabs[view.active];
                                    tab.show_preview = !tab.show_preview;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .border_1()
                    .border_color(rgb(theme.border))
                    .child(
                        Textarea::new(&tab.input)
                            .aria_label(lang.editor_clip_text_aria())
                            .h(relative(1.))
                            .w_full()
                            .appearance(false)
                            .rounded_none()
                            .bg(rgb(theme.odd_bg))
                            .text_color(rgb(theme.odd_text))
                            .disabled(self.confirm.is_some()),
                    ),
            )
            .when(tab.show_preview, |layout| {
                layout.child(
                    div()
                        .id("editor-rich-preview")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(rgb(theme.border))
                        .bg(rgb(theme.odd_bg))
                        .p_2()
                        .child(rich_view(&tab.doc, true, theme.odd_text)),
                )
            })
            .when_some(self.confirm, |layout, close| {
                layout.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .p_1()
                        .child(lang.editor_confirm_save())
                        .child(
                            button(theme, "confirm-save-clips", lang.editor_save()).on_click(
                                cx.listener(move |view, _, window, cx| {
                                    if view.save_changed(close, cx) {
                                        view.close(close, window, cx);
                                    }
                                }),
                            ),
                        )
                        .child(
                            button(theme, "discard-clip-edits", lang.editor_dont_save()).on_click(
                                cx.listener(move |view, _, window, cx| {
                                    view.close(close, window, cx)
                                }),
                            ),
                        )
                        .child(button(theme, "cancel-close-clip", lang.cancel()).on_click(
                            cx.listener(|view, _, window, cx| {
                                view.confirm = None;
                                view.focus(window, cx);
                                cx.notify();
                            }),
                        )),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p_2()
                    .child(
                        Checkbox::new("update-clip-description")
                            .label(lang.editor_update_description())
                            .checked(self.update_description)
                            .on_click(cx.listener(|view, checked: &bool, _, cx| {
                                view.update_description = *checked;
                                cx.notify();
                            })),
                    )
                    .when_some(self.status.clone(), |row, (status, error)| {
                        row.child(
                            div()
                                .when(error, |text| text.text_color(rgb(0xb91c1c)))
                                .child(status),
                        )
                    }),
            )
    }
}
