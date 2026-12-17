use std::borrow::Cow;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use ditto_core::{Clip, History};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use raw_window_handle::RawWindowHandle;
use windows::Win32::Foundation::HWND;

use crate::preview;
use crate::win32::{self, Event, Listener};

const MATCH_LIMIT: u32 = 50;
const CAPTION_ASSET: &str = "ditto-caption.svg";

struct PopupAssets;

impl AssetSource for PopupAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == CAPTION_ASSET {
            return Ok(Some(Cow::Borrowed(include_bytes!("ditto-caption.svg"))));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

pub fn run() {
    gpui_kit::application().with_assets(PopupAssets).run(|cx| {
        gpui_kit::init(cx);
        cx.set_quit_mode(QuitMode::Explicit);
        if let Err(error) = start(cx) {
            win32::report_startup_error(&error);
            cx.quit();
        }
    });
}

fn start(cx: &mut App) -> Result<()> {
    let directory =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?)
            .join("DittoRust");
    std::fs::create_dir_all(&directory).context("Could not create the Ditto history directory")?;
    let history = Rc::new(RefCell::new(
        History::open(directory.join("history.sqlite3")).context("Could not open Ditto history")?,
    ));
    let (sender, receiver) = async_channel::unbounded();
    let listener = Rc::new(Listener::new(sender)?);
    cx.spawn(async move |cx| {
        let mut active: Option<(AnyWindowHandle, WeakEntity<QuickPaste>)> = None;
        while let Ok(event) = receiver.recv().await {
            match event {
                Event::Clipboard(formats) => {
                    let description = preview::description(&formats);
                    let thumbnail = preview::thumbnail(&formats);
                    if let Err(error) = history.borrow_mut().capture_formats(
                        &formats,
                        &description,
                        thumbnail.as_deref(),
                    ) {
                        eprintln!("Could not save clipboard history: {error}");
                    }
                    if let Some((handle, view)) = &active {
                        let _ = handle.update(cx, |_, _, cx| {
                            let _ = view.update(cx, |view, cx| view.refresh(false, cx));
                        });
                    }
                }
                Event::Show(target) => {
                    if let Some((handle, view)) = &active
                        && let Ok(Some(hwnd)) = handle.update(cx, |_, window, cx| {
                            if !target.is_invalid() {
                                let _ = view.update(cx, |view, _| view.target = target);
                            }
                            native_window(window)
                        })
                    {
                        win32::focus_window(hwnd);
                        continue;
                    }

                    let history = history.clone();
                    let listener = listener.clone();
                    let task = cx.update(|cx| {
                        let bounds = Bounds::centered(None, size(px(300.), px(300.)), cx);
                        let options = WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            kind: WindowKind::PopUp,
                            titlebar: None,
                            is_resizable: false,
                            is_minimizable: false,
                            ..Default::default()
                        };
                        gpui_kit::open_window(options, cx, move |window, cx| {
                            window.set_window_title("Ditto Quick Paste");
                            cx.new(|cx| QuickPaste::new(history, listener, target, window, cx))
                        })
                    });
                    match task.await {
                        Ok((handle, view)) => {
                            if let Ok(Some(hwnd)) =
                                handle.update(cx, |_, window, _| native_window(window))
                            {
                                win32::focus_window(hwnd);
                            }
                            active = Some((handle, view.downgrade()));
                        }
                        Err(error) => {
                            active = None;
                            win32::report_startup_error(
                                &error.context("Could not open Quick Paste"),
                            );
                        }
                    }
                }
                Event::Quit => {
                    cx.update(|cx| cx.quit());
                    break;
                }
            }
        }
    })
    .detach();
    Ok(())
}

fn native_window(window: &Window) -> Option<HWND> {
    match raw_window_handle::HasWindowHandle::window_handle(window)
        .ok()?
        .as_raw()
    {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as _)),
        _ => None,
    }
}

struct QuickPaste {
    history: Rc<RefCell<History>>,
    listener: Rc<Listener>,
    target: HWND,
    input: Entity<InputState>,
    rows: Vec<HistoryRow>,
    selected: usize,
    scroll: ScrollHandle,
    error: Option<String>,
    _input_events: Subscription,
    _keys: Subscription,
}

struct HistoryRow {
    id: i64,
    preview: String,
    thumbnail: Option<Arc<Image>>,
}

impl From<Clip> for HistoryRow {
    fn from(clip: Clip) -> Self {
        Self {
            id: clip.id,
            preview: clip.preview,
            thumbnail: clip
                .thumbnail
                .map(|png| Arc::new(Image::from_bytes(ImageFormat::Png, png))),
        }
    }
}

impl QuickPaste {
    fn new(
        history: Rc<RefCell<History>>,
        listener: Rc<Listener>,
        target: HWND,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let subscription = cx.subscribe_in(&input, window, |view, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                view.refresh(true, cx);
            }
        });
        let window_id = window.window_handle().window_id();
        let view = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() == window_id {
                let _ = view.update(cx, |view, cx| view.key_down(&event.keystroke, window, cx));
            }
        });
        let mut view = Self {
            history,
            listener,
            target,
            input,
            rows: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            error: None,
            _input_events: subscription,
            _keys: keys,
        };
        view.refresh(true, cx);
        window.focus(&view.input.read(cx).focus_handle(cx), cx);
        view
    }

    fn refresh(&mut self, reset: bool, cx: &mut Context<Self>) {
        let selected_id = self.rows.get(self.selected).map(|row| row.id);
        let query = self.input.read(cx).value();
        match self.history.borrow().search(&query, MATCH_LIMIT) {
            Ok(rows) => {
                self.selected = if reset {
                    0
                } else {
                    rows.iter()
                        .position(|clip| Some(clip.id) == selected_id)
                        .unwrap_or(0)
                };
                self.rows = rows.into_iter().map(HistoryRow::from).collect();
                self.error = None;
            }
            Err(error) => {
                self.rows.clear();
                self.error = Some(format!("Could not read clipboard history: {error}"));
            }
        }
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn key_down(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if key.modifiers.control
            || key.modifiers.alt
            || key.modifiers.platform
            || key.modifiers.shift
        {
            return;
        }
        match key.key.as_str() {
            "escape" => window.remove_window(),
            "up" => self.select(self.selected.saturating_sub(1), cx),
            "down" => self.select(
                (self.selected + 1).min(self.rows.len().saturating_sub(1)),
                cx,
            ),
            "enter" => self.paste(window, cx),
            _ => return,
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.selected) else {
            return;
        };
        let result = self
            .history
            .borrow()
            .formats(row.id)
            .context("Could not read the selected clip")
            .and_then(|formats| {
                anyhow::ensure!(!formats.is_empty(), "The selected clip no longer exists.");
                self.listener.paste(self.target, &formats)
            });
        match result {
            Ok(()) => window.remove_window(),
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
            }
        }
    }
}

fn quick_paste_number(index: usize) -> Option<usize> {
    (index < 10).then(|| (index + 1) % 10)
}

impl Render for QuickPaste {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let history = div()
            .id("clipboard-history")
            .flex_1()
            .min_h_0()
            .bg(rgb(0xffffff))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .when(self.rows.is_empty(), |list| {
                list.child(
                    div()
                        .p_2()
                        .child(if self.input.read(cx).value().is_empty() {
                            "Copy something to start your clipboard history."
                        } else {
                            "No search results."
                        }),
                )
            })
            .children(self.rows.iter().enumerate().map(|(index, clip)| {
                div()
                    .id(("clip", clip.id as u64))
                    .flex()
                    .h(px(36.))
                    .bg(rgb(if index == self.selected {
                        0xcccccc
                    } else if index % 2 == 0 {
                        0xffffff
                    } else {
                        0xf3f3f3
                    }))
                    .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                        view.select(index, cx);
                        if event.click_count() == 2 {
                            view.paste(window, cx);
                        }
                    }))
                    .when_some(quick_paste_number(index), |row, number| {
                        row.child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_end()
                                .justify_center()
                                .w(px(9.))
                                .pb(px(2.))
                                .border_r_1()
                                .border_color(rgb(0xb4b4b4))
                                .text_size(px(8.))
                                .line_height(px(9.))
                                .text_color(rgb(0xb4b4b4))
                                .child(number.to_string()),
                        )
                    })
                    .when_some(clip.thumbnail.clone(), |row, thumbnail| {
                        row.child(
                            img(thumbnail)
                                .w(px(68.))
                                .h(px(34.))
                                .flex_shrink_0()
                                .object_fit(ObjectFit::Contain),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .pt(px(1.))
                            .px(px(5.))
                            .line_clamp(2)
                            .child(if clip.preview.trim().is_empty() {
                                "(whitespace)".into()
                            } else {
                                clip.preview.clone()
                            }),
                    )
            }));
        let body = div()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .child(history)
            .when_some(self.error.clone(), |body, message| {
                body.child(div().px_2().text_color(rgb(0xb91c1c)).child(message))
            })
            .child(
                div().h(px(33.)).flex().items_center().px(px(34.)).child(
                    Input::new(&self.input)
                        .w_full()
                        .h(px(25.))
                        .bg(rgb(0xffffff))
                        .rounded_none()
                        .appearance(false)
                        .cleanable(true),
                ),
            );
        div()
            .size_full()
            .flex()
            .font_family("Segoe UI")
            .text_size(px(13.))
            .line_height(px(16.))
            .text_color(rgb(0x000000))
            .bg(rgb(0xf0f0f0))
            .border_1()
            .border_color(rgb(0xcccccc))
            .child(body)
            .child(
                div()
                    .w(px(24.))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .bg(rgb(0xffffff))
                    .child(
                        div()
                            .id("close-quick-paste")
                            .w_full()
                            .h(px(25.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(rgb(0xcccccc))
                            .text_color(rgb(0x767676))
                            .text_size(px(17.))
                            .hover(|style| style.bg(rgb(0xb4b4b4)))
                            .on_click(|_, window, _| window.remove_window())
                            .child("×"),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex_1()
                            .flex()
                            .justify_center()
                            .pt(px(10.))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.start_window_move()
                            })
                            .child(
                                svg()
                                    .path(CAPTION_ASSET)
                                    .w(px(17.))
                                    .h(px(41.))
                                    .text_color(rgb(0xbfbfbf)),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::quick_paste_number;

    #[test]
    fn numbers_the_first_ten_rows_one_through_zero() {
        assert_eq!(
            (0..11).map(quick_paste_number).collect::<Vec<_>>(),
            [
                Some(1),
                Some(2),
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7),
                Some(8),
                Some(9),
                Some(0),
                None
            ]
        );
    }
}
