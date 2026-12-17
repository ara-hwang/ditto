use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context as _, Result};
use ditto_core::{Clip, History};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use raw_window_handle::RawWindowHandle;
use windows::Win32::Foundation::HWND;

use crate::win32::{self, Event, Listener};

const MATCH_LIMIT: u32 = 50;

pub fn run() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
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
                Event::Clipboard(text) => {
                    if let Err(error) = history.borrow_mut().capture(&text) {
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
                        let bounds = Bounds::centered(None, size(px(480.), px(390.)), cx);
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
    rows: Vec<Clip>,
    selected: usize,
    scroll: ScrollHandle,
    error: Option<String>,
    _input_events: Subscription,
    _keys: Subscription,
}

impl QuickPaste {
    fn new(
        history: Rc<RefCell<History>>,
        listener: Rc<Listener>,
        target: HWND,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search clipboard history…"));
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
        let selected_id = self.rows.get(self.selected).map(|clip| clip.id);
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
                self.rows = rows;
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
        let Some(clip) = self.rows.get(self.selected) else {
            return;
        };
        let result = self
            .history
            .borrow()
            .text(clip.id)
            .context("Could not read the selected clip")
            .and_then(|text| {
                let text = text.context("The selected clip no longer exists.")?;
                self.listener.paste(self.target, &text)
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

impl Render for QuickPaste {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .p_4()
            .gap_3()
            .bg(rgb(0xf8fafc))
            .text_color(rgb(0x0f172a))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Quick Paste"))
                    .child(div().text_sm().text_color(rgb(0x475569)).child("DITTO")),
            )
            .child(Input::new(&self.input).w_full())
            .child(
                div()
                    .id("clipboard-history")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .when(self.rows.is_empty(), |view| {
                        view.child(div().p_3().text_sm().text_color(rgb(0x475569)).child(
                            if self.input.read(cx).value().is_empty() {
                                "Copy some text to start your clipboard history."
                            } else {
                                "No matching clips."
                            },
                        ))
                    })
                    .children(self.rows.iter().enumerate().map(|(index, clip)| {
                        let preview = clip
                            .preview
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ");
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .text_sm()
                            .truncate()
                            .when(index == self.selected, |row| {
                                row.bg(rgb(0xdbeafe)).text_color(rgb(0x1e3a8a))
                            })
                            .child(if preview.is_empty() {
                                "(whitespace)".into()
                            } else {
                                preview
                            })
                    })),
            )
            .when_some(self.error.clone(), |view, message| {
                view.child(div().text_sm().text_color(rgb(0xb91c1c)).child(message))
            })
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(rgb(0xe2e8f0))
                    .text_sm()
                    .text_color(rgb(0x475569))
                    .child("↑ ↓  Select     Enter  Paste     Esc  Close"),
            )
    }
}
