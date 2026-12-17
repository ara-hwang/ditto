use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ditto_core::rich_text::RichDocument;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::language::Language;
use crate::popup::{button, search_ranges};
use crate::preview::FullContent;
use crate::rich_view::rich_view;
use crate::theme::Palette;
use crate::win32;

pub type Navigate = Box<dyn Fn(bool, &mut App) -> Option<FullContent>>;

#[derive(Clone, Copy, Eq, PartialEq)]
enum ViewMode {
    Image,
    Rtf,
    Html,
    Text,
}

pub struct DescriptionWindow {
    theme: Palette,
    language: Rc<RefCell<Language>>,
    text: Entity<TextareaState>,
    image: Option<(Arc<Image>, u32, u32)>,
    rtf: Option<RichDocument>,
    html: Option<RichDocument>,
    mode: ViewMode,
    fit_image: bool,
    wrap: bool,
    options: bool,
    query: String,
    navigate: Navigate,
    focus: FocusHandle,
    _keys: Subscription,
}

impl DescriptionWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        content: FullContent,
        theme: Palette,
        language: Rc<RefCell<Language>>,
        query: String,
        anchor: Point<Pixels>,
        navigate: Navigate,
        parent: &Window,
        cx: &mut App,
    ) -> Task<Result<(AnyWindowHandle, Entity<Self>)>> {
        let mut bounds = Bounds {
            origin: anchor,
            size: size(px(440.), px(300.)),
        };
        if let Some(display) = parent.display(cx) {
            let screen = display.bounds();
            bounds.origin.x = bounds
                .origin
                .x
                .min(screen.right() - bounds.size.width)
                .max(screen.left());
            bounds.origin.y = bounds
                .origin
                .y
                .min(screen.bottom() - bounds.size.height)
                .max(screen.top());
        }
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                kind: WindowKind::PopUp,
                focus: false,
                is_minimizable: false,
                ..Default::default()
            },
            cx,
            move |window, cx| {
                window.set_window_title(&language.borrow().description_title());
                cx.new(|cx: &mut Context<Self>| {
                    let id = window.window_handle().window_id();
                    let view = cx.weak_entity();
                    let keys = cx.intercept_keystrokes(move |event, window, cx| {
                        if window.window_handle().window_id() == id {
                            let _ = view.update(cx, |view, cx| {
                                view.key_down(&event.keystroke, window, cx);
                            });
                        }
                    });
                    let text = cx.new(|cx| TextareaState::new(window, cx).searchable(true));
                    cx.observe_window_activation(window, |_, window, _| {
                        if !window.is_window_active() && !win32::foreground_target().is_invalid() {
                            window.remove_window();
                        }
                    })
                    .detach();
                    let focus = cx.focus_handle();
                    let mut view = Self {
                        theme,
                        language,
                        text,
                        image: None,
                        rtf: None,
                        html: None,
                        mode: ViewMode::Text,
                        fit_image: true,
                        wrap: true,
                        options: false,
                        query,
                        navigate,
                        focus,
                        _keys: keys,
                    };
                    view.replace(content, window, cx);
                    view
                })
            },
        )
    }

    pub fn replace(&mut self, content: FullContent, window: &mut Window, cx: &mut Context<Self>) {
        self.options = false;
        self.image = content.image.map(|(png, width, height)| {
            (
                Arc::new(Image::from_bytes(ImageFormat::Png, png)),
                width,
                height,
            )
        });
        self.rtf = content.rtf;
        self.html = content.html;
        let mode = if self.image.is_some() {
            ViewMode::Image
        } else if self.rtf.is_some() {
            ViewMode::Rtf
        } else if self.html.is_some() {
            ViewMode::Html
        } else {
            ViewMode::Text
        };
        self.text
            .update(cx, |text, cx| text.set_value(content.text, window, cx));
        self.set_mode(mode, window, cx);
        if mode == ViewMode::Text {
            self.find(false, window, cx);
        }
    }

    fn set_mode(&mut self, mode: ViewMode, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = mode;
        self.options = false;
        if mode == ViewMode::Text {
            window.focus(&self.text.read(cx).focus_handle(cx), cx);
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    pub fn find(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.query.is_empty() || self.mode == ViewMode::Image {
            return;
        }
        if self.mode != ViewMode::Text {
            self.set_mode(ViewMode::Text, window, cx);
        }
        self.text.update(cx, |input, cx| {
            let matches = search_ranges(&input.value(), &self.query);
            let caret = input.selected_range();
            let next = if backwards {
                matches
                    .iter()
                    .rev()
                    .find(|m| m.end <= caret.start)
                    .or_else(|| matches.last())
            } else {
                matches
                    .iter()
                    .find(|m| m.start >= caret.end)
                    .or_else(|| matches.first())
            };
            if let Some(next) = next {
                input.set_selected_range(next.clone(), cx);
            }
        });
    }

    pub fn navigate(&mut self, previous: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(content) = (self.navigate)(previous, cx) {
            self.replace(content, window, cx);
        }
    }

    pub fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        self.text
            .update(cx, |text, cx| text.set_soft_wrap(self.wrap, window, cx));
        cx.notify();
    }

    fn key_down(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let mods = key.modifiers;
        if mods.control || mods.alt || mods.platform {
            return;
        }
        match (mods.shift, key.key.as_str()) {
            (false, "escape") => window.remove_window(),
            (shift, "f3") if !self.query.is_empty() && self.mode != ViewMode::Image => {
                self.find(shift, window, cx)
            }
            (false, "f3") => window.remove_window(),
            (false, "n") => self.navigate(false, window, cx),
            (false, "p") => self.navigate(true, window, cx),
            (false, "w") => self.toggle_wrap(window, cx),
            _ => return,
        }
        cx.stop_propagation();
        window.prevent_default();
    }
}

impl Render for DescriptionWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let lang = self.language.borrow();
        let rich = match self.mode {
            ViewMode::Rtf => self.rtf.as_ref(),
            ViewMode::Html => self.html.as_ref(),
            _ => None,
        };
        let text = rich.map_or_else(|| self.text.read(cx).value(), |doc| doc.plain_text().into());
        let image = self.mode == ViewMode::Image;
        let footer = match self.image.as_ref().filter(|_| image) {
            Some((_, width, height)) => format!("{width} × {height}"),
            None => lang.description_footer(text.chars().count(), text.split_whitespace().count()),
        };
        div()
            .id("description-window")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .font_family("Segoe UI")
            .text_size(px(13.))
            .text_color(rgb(theme.description_text))
            .bg(rgb(theme.description_bg))
            .border_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id("description-content")
                            .flex_1()
                            .min_h_0()
                            .when_some(
                                self.image.as_ref().filter(|_| image),
                                |body, (image, width, height)| {
                                    if self.fit_image {
                                        body.child(
                                            img(image.clone())
                                                .size_full()
                                                .object_fit(ObjectFit::Contain),
                                        )
                                    } else {
                                        body.overflow_scroll().child(
                                            img(image.clone())
                                                .w(px(*width as f32))
                                                .h(px(*height as f32)),
                                        )
                                    }
                                },
                            )
                            .when_some(rich, |body, doc| {
                                body.when(self.wrap, |body| body.overflow_y_scroll())
                                    .when(!self.wrap, |body| body.overflow_scroll())
                                    .p_2()
                                    .child(rich_view(doc, self.wrap, theme.description_text))
                            })
                            .when(self.mode == ViewMode::Text, |body| {
                                body.child(
                                    Textarea::new(&self.text)
                                        .aria_label(lang.description_full_text_aria())
                                        .h(relative(1.))
                                        .w_full()
                                        .appearance(false)
                                        .readonly(true)
                                        .rounded_none()
                                        .bg(rgb(theme.description_bg))
                                        .text_color(rgb(theme.description_text)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .h(px(24.))
                            .flex_shrink_0()
                            .border_t_1()
                            .border_color(rgb(theme.border))
                            .child(
                                button(theme, "description-options", "⚙").on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.options = !view.options;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(div().text_size(px(11.)).child(footer)),
                    )
                    .when(self.options, |body| {
                        body.child(
                            div()
                                .absolute()
                                .bottom(px(24.))
                                .left_0()
                                .flex()
                                .flex_col()
                                .bg(rgb(theme.main_bg))
                                .border_1()
                                .border_color(rgb(theme.border))
                                .text_color(rgb(theme.odd_text))
                                .shadow_sm()
                                .children(
                                    [
                                        (
                                            ViewMode::Rtf,
                                            lang.description_view_rtf(),
                                            self.rtf.is_some(),
                                        ),
                                        (
                                            ViewMode::Html,
                                            lang.description_view_html(),
                                            self.html.is_some(),
                                        ),
                                        (
                                            ViewMode::Text,
                                            lang.description_view_text(),
                                            !self.text.read(cx).value().is_empty(),
                                        ),
                                        (
                                            ViewMode::Image,
                                            lang.description_view_image(),
                                            self.image.is_some(),
                                        ),
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    .filter(|(_, (mode, _, available))| {
                                        *available && *mode != self.mode
                                    })
                                    .map(
                                        |(index, (mode, label, _))| {
                                            button(theme, ("description-mode", index), label)
                                                .on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        view.set_mode(mode, window, cx)
                                                    },
                                                ))
                                        },
                                    ),
                                )
                                .when(image, |menu| {
                                    menu.child(
                                        button(
                                            theme,
                                            "description-fit-image",
                                            if self.fit_image {
                                                lang.description_actual_size()
                                            } else {
                                                lang.description_fit_image()
                                            },
                                        )
                                        .on_click(
                                            cx.listener(|view, _, _, cx| {
                                                view.fit_image = !view.fit_image;
                                                view.options = false;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                })
                                .when(!image, |menu| {
                                    menu.child(
                                        button(
                                            theme,
                                            "description-wrap",
                                            if self.wrap {
                                                lang.description_wrap_off()
                                            } else {
                                                lang.description_wrap_on()
                                            },
                                        )
                                        .on_click(
                                            cx.listener(|view, _, window, cx| {
                                                view.options = false;
                                                view.toggle_wrap(window, cx);
                                            }),
                                        ),
                                    )
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(25.))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(rgb(theme.caption_right), 0.),
                        linear_color_stop(rgb(theme.caption_left), 1.),
                    ))
                    .child(
                        button(theme, "close-description", "×")
                            .text_size(px(19.))
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.start_window_move()
                            }),
                    ),
            )
    }
}
