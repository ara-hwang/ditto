use std::cell::RefCell;
use std::rc::Rc;

use async_channel::Sender;
use ditto_core::History;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::popup::button;
use crate::theme::Palette;
use crate::win32::{Event, Listener};

pub struct Draft {
    pub id: Option<i64>,
    pub label: String,
    pub text: String,
}

impl Draft {
    fn new() -> Self {
        Self {
            id: None,
            label: "New Clip".into(),
            text: String::new(),
        }
    }
}

struct Tab {
    id: Option<i64>,
    label: String,
    saved: SharedString,
    input: Entity<TextareaState>,
}

#[derive(Clone, Copy)]
enum Close {
    Tab,
    Window,
}

pub struct ClipEditor {
    history: Rc<RefCell<History>>,
    listener: Rc<Listener>,
    events: Sender<Event>,
    group: i64,
    theme: Palette,
    tabs: Vec<Tab>,
    active: usize,
    update_description: bool,
    confirm: Option<Close>,
    status: Option<(String, bool)>,
    _keys: Subscription,
}

impl ClipEditor {
    pub fn open(
        history: Rc<RefCell<History>>,
        listener: Rc<Listener>,
        events: Sender<Event>,
        group: i64,
        theme: Palette,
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
                window.set_window_title("Ditto Editor");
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
                        listener,
                        events,
                        group,
                        theme,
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
                        editor.tabs.push(Self::tab(Draft::new(), window, cx));
                    }
                    editor.focus(window, cx);
                    editor
                })
            },
        )
    }

    fn tab(draft: Draft, window: &mut Window, cx: &mut Context<Self>) -> Tab {
        let text = draft.text.replace("\r\n", "\n").replace('\r', "\n");
        Tab {
            id: draft.id,
            label: draft.label,
            saved: text.clone().into(),
            input: cx.new(|cx| TextareaState::new(window, cx).default_value(text)),
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.tabs[self.active].input.read(cx).focus_handle(cx), cx);
    }

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.push(Self::tab(Draft::new(), window, cx));
        self.active = self.tabs.len() - 1;
        self.status = None;
        self.focus(window, cx);
        cx.notify();
    }

    fn save(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let tab = &mut self.tabs[index];
        let value = tab.input.read(cx).value();
        if value.is_empty() {
            self.status = Some(("Enter some text before saving the clip.".into(), true));
            cx.notify();
            return false;
        }
        if tab.saved == value {
            return true;
        }
        let result = self.history.borrow_mut().save_clip_text(
            tab.id,
            self.group,
            &value,
            self.update_description,
        );
        match result {
            Ok(id) => {
                if tab.id.is_none() || self.update_description {
                    tab.label = value.chars().take(30).collect();
                }
                tab.id = Some(id);
                tab.saved = value;
                self.status = Some(("Clip saved.".into(), false));
                let _ = self.events.try_send(Event::HistoryChanged);
            }
            Err(ref error) => {
                self.status = Some((format!("Could not save the clip: {error}"), true));
            }
        }
        cx.notify();
        result.is_ok()
    }

    fn dirty(&self, index: usize, cx: &App) -> bool {
        let tab = &self.tabs[index];
        tab.input.read(cx).value() != tab.saved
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
                    self.status = Some((format!("Could not copy the clip: {error}"), true));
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

impl Render for ClipEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let tab = &self.tabs[self.active];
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
                        button(theme, "new-clip-tab", "New")
                            .on_click(cx.listener(|view, _, window, cx| view.new_tab(window, cx))),
                    )
                    .child(button(theme, "save-clip", "Save").on_click(cx.listener(
                        |view, _, _, cx| {
                            view.save(view.active, cx);
                        },
                    )))
                    .child(
                        button(theme, "save-all-clips", "Save All").on_click(cx.listener(
                            |view, _, _, cx| {
                                view.save_changed(Close::Window, cx);
                            },
                        )),
                    )
                    .child(
                        button(theme, "save-copy-clip", "Save, Close and Copy").on_click(
                            cx.listener(|view, _, window, cx| view.save_copy_close(window, cx)),
                        ),
                    )
                    .child(button(theme, "close-clip", "Close").on_click(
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
                            tab.label.lines().next().unwrap_or("Clip").to_owned(),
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
                    .flex_1()
                    .min_h_0()
                    .border_1()
                    .border_color(rgb(theme.border))
                    .child(
                        Textarea::new(&tab.input)
                            .aria_label("Clip text")
                            .h(relative(1.))
                            .w_full()
                            .appearance(false)
                            .rounded_none()
                            .bg(rgb(theme.odd_bg))
                            .text_color(rgb(theme.odd_text))
                            .disabled(self.confirm.is_some()),
                    ),
            )
            .when_some(self.confirm, |layout, close| {
                layout.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .p_1()
                        .child("Save changes before closing?")
                        .child(
                            button(theme, "confirm-save-clips", "Save").on_click(cx.listener(
                                move |view, _, window, cx| {
                                    if view.save_changed(close, cx) {
                                        view.close(close, window, cx);
                                    }
                                },
                            )),
                        )
                        .child(button(theme, "discard-clip-edits", "Don't Save").on_click(
                            cx.listener(move |view, _, window, cx| view.close(close, window, cx)),
                        ))
                        .child(
                            button(theme, "cancel-close-clip", "Cancel").on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.confirm = None;
                                    view.focus(window, cx);
                                    cx.notify();
                                },
                            )),
                        ),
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
                            .label("Update clip description on save?")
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
