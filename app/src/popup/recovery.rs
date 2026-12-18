use super::*;

pub(super) struct DatabaseRecovery {
    pub(super) startup: Option<Startup>,
    pub(super) configured_path: Option<String>,
    pub(super) path: PathBuf,
    pub(super) error: String,
    pub(super) input: Entity<InputState>,
}

impl DatabaseRecovery {
    pub(super) fn open(startup: Startup, path: PathBuf, error: std::io::Error, cx: &mut App) {
        let bounds = Bounds::centered(None, size(px(550.), px(325.)), cx);
        let task = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                is_minimizable: false,
                ..Default::default()
            },
            cx,
            move |window, cx| {
                window.set_window_title(&startup.language.database_recovery());
                window.on_window_should_close(cx, |_, cx| {
                    cx.quit();
                    true
                });
                cx.new(|cx| {
                    let configured_path = startup.settings.database_path.clone();
                    let input = cx.new(|cx| {
                        InputState::new(window, cx)
                            .default_value(configured_path.clone().unwrap_or_default())
                    });
                    Self {
                        startup: Some(startup),
                        configured_path,
                        path,
                        error: error.to_string(),
                        input,
                    }
                })
            },
        );
        cx.spawn(async move |cx| match task.await {
            Ok((handle, _)) => {
                if let Ok(Some(owner)) = handle.update(cx, |_, window, _| native_window(window)) {
                    win32::focus_window(owner);
                }
            }
            Err(error) => {
                win32::report_startup_error(&error);
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    }

    pub(super) fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(startup) = &self.startup else { return };
        let value = self.input.read(cx).value();
        self.configured_path = match value.trim() {
            "" => None,
            path => Some(path.to_owned()),
        };
        self.path = crate::data_directory::database_path(
            &startup.directory,
            self.configured_path.as_deref(),
        );
        self.retry(window, cx);
    }

    pub(super) fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(startup) = &mut self.startup else {
            return;
        };
        let history = match History::open_working_database(&self.path) {
            Ok(history) => history,
            Err(error) => {
                self.error = error.to_string();
                cx.notify();
                return;
            }
        };
        if startup.settings.database_path != self.configured_path {
            let mut settings = startup.settings.clone();
            settings.database_path.clone_from(&self.configured_path);
            settings.last_toggled_group = None;
            if let Err(error) = settings.save(&startup.path) {
                self.error = format!("{}: {error}", startup.language.database_path_save_error());
                cx.notify();
                return;
            }
            startup.settings = settings;
        }
        let Some(startup) = self.startup.take() else {
            return;
        };
        window.remove_window();
        if let Err(error) = start_with_history(startup, self.path.clone(), history, cx) {
            win32::report_startup_error(&error);
            cx.quit();
        }
    }

    pub(super) fn confirm_restore(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(startup) = &self.startup else { return };
        let lang = startup.language.clone();
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .confirm()
                .centered()
                .title(lang.restore_backup())
                .description(lang.restore_database_prompt())
                .ok_text(lang.ok())
                .cancel_text(lang.cancel())
                .on_ok(move |_, window, cx| {
                    let view = view.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = view.update(cx, |view, cx| view.restore(window, cx));
                    });
                    true
                })
        });
    }

    pub(super) fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(startup), Some(owner)) = (&self.startup, native_window(window)) else {
            return;
        };
        let language = &startup.language;
        let result = pick_restore_backup(owner, &startup.directory, language).and_then(|backup| {
            let Some(backup) = backup else {
                return Ok(false);
            };
            restore_backup(&self.path, &backup, language)?;
            Ok(true)
        });
        match result {
            Ok(true) => self.retry(window, cx),
            Ok(false) => {}
            Err(error) => {
                self.error = format!("{error:#}");
                cx.notify();
            }
        }
    }
}

impl Render for DatabaseRecovery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div().id("database-recovery");
        let Some(startup) = &self.startup else {
            return root;
        };
        let lang = &startup.language;
        root.size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(0xf5f5f5))
            .text_color(rgb(0x202020))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(lang.database_open_error(&self.path)),
            )
            .child(div().text_sm().child(self.error.clone()))
            .child(lang.database_path())
            .child(database_path_row(&self.input, &startup.directory, lang, cx))
            .child(div().text_sm().child(lang.database_path_hint()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        dialog_button("retry-database", lang.database_retry(), cx)
                            .on_click(cx.listener(|view, _, window, cx| view.retry(window, cx))),
                    )
                    .child(
                        dialog_button("choose-database", lang.choose_working_database(), cx)
                            .on_click(cx.listener(|view, _, window, cx| view.choose(window, cx))),
                    )
                    .child(
                        dialog_button("restore-backup", lang.restore_backup(), cx).on_click(
                            cx.listener(|view, _, window, cx| view.confirm_restore(window, cx)),
                        ),
                    )
                    .child(
                        dialog_button("exit-recovery", lang.database_exit(), cx)
                            .on_click(|_, _, cx| cx.quit()),
                    ),
            )
    }
}
