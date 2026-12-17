use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result};
use async_channel::Sender;
use ditto_core::{History, ImportSummary};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;

use crate::language::Language;
use crate::preview;
use crate::win32::{self, Event};

pub fn offer_on_first_run(
    directory: &Path,
    source: Option<PathBuf>,
    history: &History,
    language: Rc<RefCell<Language>>,
    sender: Sender<Event>,
    cx: &mut App,
) -> Result<()> {
    let marker = directory.join("legacy-import-offered");
    if marker.try_exists()? || !history.is_empty()? {
        return Ok(());
    }
    if let Some(path) = source {
        cx.spawn(async move |cx| {
            let window = cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(420.), px(200.)), cx);
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        is_resizable: false,
                        is_minimizable: false,
                        ..Default::default()
                    },
                    cx,
                    move |window, cx| {
                        window.set_window_title(&language.borrow().import_legacy_title());
                        cx.new(|_| ImportPrompt {
                            path,
                            language,
                            sender,
                        })
                    },
                )
            });
            let result = match window.await {
                Ok(_) => std::fs::write(marker, b"").context("Could not record the import offer"),
                Err(error) => Err(error.context("Could not open the legacy import prompt")),
            };
            if let Err(error) = result {
                win32::report_startup_error(&error);
            }
        })
        .detach();
    }
    Ok(())
}

pub fn import(history_path: &Path, source: &Path) -> Result<ImportSummary> {
    History::open(history_path)
        .context("Could not open Ditto history")?
        .import_legacy(source, preview::decode_legacy_ansi, preview::thumbnail)
        .with_context(|| {
            format!(
                "Could not import {} as an original Ditto database",
                source.display()
            )
        })
}

struct ImportPrompt {
    path: PathBuf,
    language: Rc<RefCell<Language>>,
    sender: Sender<Event>,
}

impl Render for ImportPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.language.borrow();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(0xf5f5f5))
            .text_color(rgb(0x202020))
            .child(lang.import_legacy_prompt())
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0x555555))
                    .truncate()
                    .child(self.path.display().to_string()),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_end()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("skip")
                            .label(lang.skip())
                            .on_click(|_, window, _| {
                                window.remove_window();
                            }),
                    )
                    .child(
                        Button::new("import")
                            .label(lang.import())
                            .primary()
                            .on_click(cx.listener(|view, _, window, _| {
                                let _ = view
                                    .sender
                                    .try_send(Event::ImportLegacyDatabase(view.path.clone(), None));
                                window.remove_window();
                            })),
                    ),
            )
    }
}
