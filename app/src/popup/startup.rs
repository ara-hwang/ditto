use super::*;

pub(super) struct Startup {
    pub(super) directory: PathBuf,
    pub(super) portable: bool,
    pub(super) path: PathBuf,
    pub(super) settings: Settings,
    pub(super) themes: Themes,
    pub(super) palette: Palette,
    pub(super) languages: Languages,
    pub(super) language: Language,
}

pub(super) fn start(cx: &mut App) -> Result<()> {
    let (directory, portable) = crate::data_directory::resolve(&std::env::current_exe()?, || {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    })
    .context("Could not resolve the Ditto data folder")?;
    std::fs::create_dir_all(&directory).context("Could not create the Ditto history directory")?;
    crate::log::init(&directory);
    let path = directory.join("settings.json");
    let settings = Settings::load(&path).context("Could not load Ditto settings")?;
    crate::stats::init(&directory);
    if portable && !path.try_exists()? {
        settings
            .save(&path)
            .context("Could not create portable Ditto settings")?;
    }
    let themes = Themes::new(directory.join("Themes"));
    let (dark, accent) = win32::theme_preferences();
    let palette = themes
        .load(settings.theme.as_deref(), dark, accent)
        .unwrap_or_default();
    let languages = Languages::new(directory.join("Language"));
    let language = languages.load_or_default(settings.language.as_deref());
    if let Some(log) = crate::log::path() {
        crate::log::set_crash_message(language.crash_message(&log));
    }
    let history_path =
        crate::data_directory::database_path(&directory, settings.database_path.as_deref());
    let startup = Startup {
        directory,
        portable,
        path,
        settings,
        themes,
        palette,
        languages,
        language,
    };
    crate::history_key::prepare(
        &startup.directory,
        &history_path,
        startup.settings.encrypt_history,
    );
    match History::open_working_database(&history_path) {
        Ok(history) => start_with_history(startup, history_path, history, cx),
        Err(error) => {
            DatabaseRecovery::open(startup, history_path, error, cx);
            Ok(())
        }
    }
}

pub(super) fn start_with_history(
    startup: Startup,
    history_path: PathBuf,
    history: History,
    cx: &mut App,
) -> Result<()> {
    let Startup {
        directory,
        portable,
        path,
        settings,
        themes,
        palette,
        languages,
        language,
    } = startup;
    let (sender, receiver) = async_channel::unbounded();
    let listener = Rc::new(Listener::new(
        sender.clone(),
        settings.hotkey,
        (tray_labels(&language), settings.quick_paste.show_tray_icon),
        &settings.capture,
        &language,
    )?);
    listener.update_paste_keys(&settings.paste_keys);
    let automatic_backups = settings.automatic_backups;
    let state = Rc::new(OptionsState {
        settings: Rc::new(RefCell::new(settings)),
        themes,
        palette: Rc::new(Cell::new(palette)),
        languages,
        language: Rc::new(RefCell::new(language)),
        path,
        directory: directory.clone(),
        backup_directory: directory.join("Backups"),
        history_path: RefCell::new(history_path),
        history: Rc::new(RefCell::new(history)),
        database_generation: Rc::new(Cell::new(0)),
        listener,
        compare_left: Rc::new(Cell::new(None)),
        last_search: Rc::new(RefCell::new(String::new())),
    });
    if let Err(error) = state.update_hotkeys(&state.settings.borrow(), &state.language.borrow()) {
        win32::report_message(None, &format!("{error:#}"), true);
    }
    if automatic_backups
        && let Err(error) = state
            .history
            .borrow()
            .backup_daily(&state.backup_directory, SystemTime::now())
    {
        crate::log_error!("Could not back up clipboard history: {error}");
    }
    state.prune().context("Could not prune clipboard history")?;
    let legacy_database = if portable {
        let path = directory.join("Ditto.db");
        path.is_file().then_some(path)
    } else {
        default_legacy_database()
    };
    if let Err(error) = legacy_import::offer_on_first_run(
        &directory,
        legacy_database,
        &state.history.borrow(),
        state.language.clone(),
        sender.clone(),
        cx,
    ) {
        win32::report_startup_error(&error.context("Could not check for a legacy Ditto database"));
    }
    let background = cx.background_executor().clone();
    let timer = background.clone();
    let timer_sender = sender.clone();
    cx.spawn(async move |_| {
        loop {
            timer.timer(MAINTENANCE_INTERVAL).await;
            if timer_sender
                .send(Event::AutomaticMaintenance)
                .await
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
    let update_timer = background.clone();
    let update_sender = sender.clone();
    cx.spawn(async move |_| {
        update_timer.timer(FIRST_UPDATE_CHECK).await;
        while update_sender.send(Event::CheckForUpdates).await.is_ok() {
            update_timer.timer(UPDATE_CHECK_INTERVAL).await;
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        let mut notified_update: Option<String> = None;
        let mut active: Option<(AnyWindowHandle, WeakEntity<QuickPaste>)> = None;
        let mut options: Option<(AnyWindowHandle, WeakEntity<OptionsWindow>)> = None;
        while let Ok(event) = receiver.recv().await {
            if matches!(&event, Event::GroupCapture(group, _) if group.database_generation != state.database_generation.get()) {
                continue;
            }
            if let Event::Clipboard(formats) | Event::BufferCapture(_, formats) | Event::GroupCapture(_, formats) = &event
                && state.settings.borrow().allows_clip(formats)
            {
                let description = preview::description(formats);
                let thumbnail = preview::thumbnail(formats);
                let result = if let Event::BufferCapture(slot, _) = &event {
                    let result = state.history.borrow_mut().capture_to_buffer(
                        *slot,
                        formats,
                        &description,
                        thumbnail.as_deref(),
                    );
                    if result.is_ok() && state.settings.borrow().copy_buffers[*slot].play_sound {
                        win32::play_copy_sound();
                    }
                    result
                } else if let Event::GroupCapture(group, _) = &event {
                    state.history.borrow_mut().capture_into_group(group.id, formats, &description, thumbnail.as_deref())
                } else {
                    state.history.borrow_mut().capture_with_policy(
                        formats,
                        &description,
                        thumbnail.as_deref(),
                        state.settings.borrow().capture.duplicates,
                    )
                };
                match result {
                    Ok(_) => crate::stats::record_copy(),
                    Err(error) => crate::log_error!("Could not save clipboard history: {error}"),
                }
                if let Err(error) = state.prune() {
                    crate::log_error!("Could not prune clipboard history: {error}");
                }
            }
            if let Event::Hotkey(_, hotkey, _) = event
                && let Some((handle, view)) = &options
                && handle
                    .update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| {
                            view.capture_registered_shortcut(hotkey, window, cx)
                        })
                        .unwrap_or(false)
                    })
                    .unwrap_or(false)
            {
                continue;
            }
            if let Event::Hotkey(_, hotkey, _) = event
                && let Some((handle, view)) = &active
                && handle
                    .update(cx, |_, window, cx| {
                        window.is_window_active()
                            && view
                                .update(cx, |view, cx| {
                                    view.record_clip_shortcut(hotkey, window, cx)
                                })
                                .unwrap_or(false)
                    })
                    .unwrap_or(false)
            {
                continue;
            }
            if let Event::Hotkey(_, hotkey, action) = event {
                let entry = match action {
                    ShortcutAction::Clip(id) => Some((id, false)),
                    ShortcutAction::MoveToGroup(id) => Some((id, true)),
                    _ => None,
                };
                if let Some((id, move_to_group)) = entry {
                    match state.history.borrow().entry_shortcut(id, move_to_group) {
                        Ok(Some(shortcut)) if shortcut == (ClipShortcut { hotkey, global: true }) => {}
                        Ok(_) => continue,
                        Err(error) => {
                            let message = state.language.borrow().shortcut_action_error(&error);
                            win32::report_message(None, &message, true);
                            continue;
                        }
                    }
                }
            }
            match event {
                Event::AutomaticMaintenance => {
                    if state.settings.borrow().automatic_backups {
                        let path = state.history_path.borrow().clone();
                        let directory = state.backup_directory.clone();
                        let result = background
                            .spawn(async move {
                                History::open(path)?
                                    .backup_daily(&directory, SystemTime::now())
                                    .map_err(anyhow::Error::from)
                            })
                            .await;
                        if let Err(error) = result {
                            crate::log_error!("Could not back up clipboard history: {error:#}");
                        }
                    }
                    match state.prune() {
                        Ok(removed) if removed > 0 => {
                            let _ = sender.try_send(Event::HistoryChanged);
                        }
                        Ok(_) => {}
                        Err(error) => crate::log_error!("Could not prune clipboard history: {error:#}"),
                    }
                }
                Event::CheckForUpdates => {
                    if state.settings.borrow().check_for_updates {
                        let update_sender = sender.clone();
                        let check = background.spawn(async { crate::update_check::check() });
                        cx.spawn(async move |_| match check.await {
                            Ok(Some(release)) => {
                                let _ = update_sender.send(Event::UpdateAvailable(release)).await;
                            }
                            Ok(None) => {}
                            Err(error) => {
                                crate::log_error!("Could not check for a Ditto update: {error}");
                            }
                        })
                        .detach();
                    }
                }
                Event::UpdateAvailable(release) => {
                    if state.settings.borrow().check_for_updates
                        && notified_update.as_deref() != Some(release.version.as_str())
                    {
                        let language = state.language.borrow();
                        let shown = state.listener.show_update_notice(
                            &language.update_available_title(),
                            &language.update_available_text(&release.version),
                            release.url.clone(),
                        );
                        if shown {
                            notified_update = Some(release.version);
                        }
                    }
                }
                Event::DatabaseMaintenance(action, owner) => {
                    if matches!(action, DatabaseAction::Restore) {
                        let lang = state.language.borrow().clone();
                        let backup = match pick_restore_backup(owner, &state.directory, &lang) {
                            Ok(Some(path)) => path,
                            Ok(None) => continue,
                            Err(error) => {
                                win32::report_message(Some(owner), &format!("{error:#}"), true);
                                continue;
                            }
                        };
                        let placeholder = match History::open(":memory:") {
                            Ok(history) => history,
                            Err(error) => {
                                win32::report_message(
                                    Some(owner),
                                    &format!("{}: {error}", lang.database_restore_error()),
                                    true,
                                );
                                continue;
                            }
                        };
                        let path = state.history_path.borrow().clone();
                        drop(state.history.replace(placeholder));
                        let result = restore_backup(&path, &backup, &lang);
                        let reopened = std::fs::metadata(&path)
                            .and_then(|_| History::open_working_database(&path));
                        match reopened {
                            Ok(history) if result.is_ok() => {
                                let forget_group = state.settings.borrow().last_toggled_group.is_some();
                                state.database_changed(history);
                                if forget_group && let Err(error) = state.settings.borrow().save(&state.path) {
                                    win32::report_message(Some(owner), &lang.err_save_last_group(&error), true);
                                }
                                let _ = sender.try_send(Event::HistoryChanged);
                                if let Err(error) =
                                    state.update_hotkeys(&state.settings.borrow(), &lang)
                                {
                                    let fallback = state.listener.update_hotkeys(
                                        &configured_hotkeys(&state.settings.borrow()),
                                        &lang,
                                    );
                                    let message = match fallback {
                                        Ok(()) => lang.shortcut_action_error(&error),
                                        Err(fallback) => format!(
                                            "{}\n{fallback:#}",
                                            lang.shortcut_action_error(&error)
                                        ),
                                    };
                                    win32::report_message(Some(owner), &message, true);
                                }
                                win32::report_message(
                                    Some(owner),
                                    &lang.database_restored(),
                                    false,
                                );
                            }
                            Ok(history) => {
                                state.history.replace(history);
                                let _ = sender.try_send(Event::HistoryChanged);
                                if let Err(error) = result {
                                    win32::report_message(Some(owner), &format!("{error:#}"), true);
                                }
                            }
                            Err(error) => {
                                let message = lang.database_open_error(&path);
                                let message = match result {
                                    Ok(()) => format!("{message}\n{error}"),
                                    Err(restore) => format!("{restore:#}\n\n{message}\n{error}"),
                                };
                                win32::report_message(Some(owner), &message, true);
                                cx.update(|cx| cx.quit());
                                break;
                            }
                        }
                        continue;
                    }
                    let destination = if matches!(action, DatabaseAction::Backup) {
                        let (title, filter) = {
                            let lang = state.language.borrow();
                            (lang.backup_picker_title(), lang.file_filter_sqlite_backup())
                        };
                        match win32::choose_backup_destination(owner, &title, &filter) {
                            Ok(Some(path)) => Some(path),
                            Ok(None) => continue,
                            Err(error) => {
                                win32::report_message(Some(owner), &format!("{error:#}"), true);
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    let path = state.history_path.borrow().clone();
                    let lang = state.language.borrow().clone();
                    let result = background
                        .spawn(async move { maintain_database(&path, action, destination, &lang) })
                        .await;
                    match result {
                        Ok(message) => {
                            if matches!(
                                action,
                                DatabaseAction::DeleteUnusedClips
                                    | DatabaseAction::RemoveAll
                                    | DatabaseAction::ResetClipOrder(_)
                            ) {
                                let _ = sender.try_send(Event::HistoryChanged);
                            }
                            if matches!(action, DatabaseAction::RemoveAll) {
                                // Groups are gone too, so views reset their group as after a
                                // database change.
                                state.database_generation.set(
                                    state.database_generation.get().wrapping_add(1),
                                );
                                let forget_group =
                                    state.settings.borrow().last_toggled_group.is_some();
                                if forget_group {
                                    state.settings.borrow_mut().last_toggled_group = None;
                                    if let Err(error) = state.settings.borrow().save(&state.path) {
                                        win32::report_message(
                                            Some(owner),
                                            &state.language.borrow().err_save_last_group(&error),
                                            true,
                                        );
                                    }
                                }
                            }
                            if let Some((handle, view)) = &options {
                                let _ = handle.update(cx, |_, _, cx| {
                                    view.update(cx, |view, cx| view.refresh_stats(cx))
                                });
                            }
                            win32::report_message(Some(owner), &message, false);
                        }
                        Err(error) => {
                            win32::report_message(Some(owner), &format!("{error:#}"), true)
                        }
                    }
                }
                Event::ChooseLegacyDatabase(owner) => {
                    let default = (!portable).then(default_legacy_database).flatten();
                    let folder = if portable {
                        Some(directory.as_path())
                    } else {
                        default.as_deref().and_then(Path::parent)
                    };
                    let (title, filter_ditto, filter_all) = {
                        let lang = state.language.borrow();
                        (
                            lang.import_legacy_title(),
                            lang.file_filter_ditto_db(),
                            lang.file_filter_all(),
                        )
                    };
                    match win32::choose_legacy_database(
                        owner,
                        folder,
                        &title,
                        &filter_ditto,
                        &filter_all,
                    ) {
                        Ok(Some(path)) => {
                            let _ = sender.try_send(Event::ImportLegacyDatabase(path, Some(owner)));
                        }
                        Ok(None) => {}
                        Err(error) => {
                            win32::report_message(Some(owner), &format!("{error:#}"), true)
                        }
                    }
                }
                Event::ImportLegacyDatabase(source, owner) => {
                    let destination = state.history_path.borrow().clone();
                    let result = background
                        .spawn(async move { legacy_import::import(&destination, &source) })
                        .await;
                    match result {
                        Ok(summary) => {
                            if let Some((handle, view)) = &active {
                                let _ = handle.update(cx, |_, _, cx| {
                                    let _ = view.update(cx, |view, cx| view.refresh(false, cx));
                                });
                            }
                            let message = state.language.borrow().import_complete(
                                summary.clips,
                                summary.groups,
                                summary.duplicates,
                            );
                            win32::report_message(owner, &message, false);
                        }
                        Err(error) => win32::report_message(owner, &format!("{error:#}"), true),
                    }
                }
                Event::ImportClips(owner) => {
                    let (title, filter, filter_all) = {
                        let lang = state.language.borrow();
                        (
                            lang.import_clips_title(),
                            lang.file_filter_exported_clips(),
                            lang.file_filter_all(),
                        )
                    };
                    let path = match win32::choose_database_file(
                        owner,
                        None,
                        &title,
                        (&filter, "*.dto"),
                        &filter_all,
                    ) {
                        Ok(Some(path)) => path,
                        Ok(None) => continue,
                        Err(error) => {
                            win32::report_message(Some(owner), &format!("{error:#}"), true);
                            continue;
                        }
                    };
                    let result = clip_transfer::import_clips(&mut state.history.borrow_mut(), &path);
                    let lang = state.language.borrow().clone();
                    match result {
                        Ok(count) => {
                            if let Err(error) = state.prune() {
                                crate::log_error!("Could not prune clipboard history: {error}");
                            }
                            if let Some((handle, view)) = &active {
                                let _ = handle.update(cx, |_, _, cx| {
                                    let _ = view.update(cx, |view, cx| view.refresh(false, cx));
                                });
                            }
                            win32::report_message(Some(owner), &lang.import_clips_done(count), false);
                        }
                        Err(error) => win32::report_message(
                            Some(owner),
                            &lang.err_import_clips(&format!("{error:#}")),
                            true,
                        ),
                    }
                }
                Event::ExportClips(owner, ids, kind) => {
                    let (title, (filters, extension)) = {
                        let lang = state.language.borrow();
                        let title = if kind == ClipExport::Clips {
                            lang.export_clips_title()
                        } else if kind == ClipExport::Text {
                            lang.export_clips_to_text()
                        } else {
                            lang.export_clips_to_image()
                        };
                        (title, clip_transfer::save_filters(kind, &lang))
                    };
                    let path = match win32::choose_save_file(owner, &title, &filters, extension) {
                        Ok(Some(path)) => path,
                        Ok(None) => continue,
                        Err(error) => {
                            win32::report_message(Some(owner), &format!("{error:#}"), true);
                            continue;
                        }
                    };
                    let result =
                        clip_transfer::export_clips(&state.history.borrow(), &ids, kind, &path);
                    let lang = state.language.borrow().clone();
                    match result {
                        Ok(0) => win32::report_message(
                            Some(owner),
                            &lang.export_nothing_to_write(kind == ClipExport::Image),
                            true,
                        ),
                        Ok(_) => {}
                        Err(error) => win32::report_message(
                            Some(owner),
                            &lang.err_export_clips(&format!("{error:#}")),
                            true,
                        ),
                    }
                }
                Event::DragClips(drag) => {
                    let data = clip_transfer::drag_data(
                        &state.history.borrow(),
                        &drag.ids,
                        &state.settings.borrow(),
                        drag.files_only,
                        drag.file_name.as_deref(),
                        &clip_transfer::drag_folder(),
                    );
                    if data
                        .as_ref()
                        .is_ok_and(|data| data.formats.is_empty() && data.file_drop.is_none())
                    {
                        continue;
                    }
                    let outcome = data.and_then(|data| {
                        win32::drag_out(drag.window, &data.formats, data.file_drop.as_deref())
                    });
                    match outcome {
                        Ok(outcome) => {
                            if let Some((handle, view)) = &active {
                                let _ = handle.update(cx, |_, window, cx| {
                                    view.update(cx, |view, cx| {
                                        view.finish_drag(&drag.ids, outcome, window, cx)
                                    })
                                });
                            }
                        }
                        Err(error) => {
                            let message =
                                state.language.borrow().err_drag_clips(&format!("{error:#}"));
                            win32::report_message(Some(drag.window), &message, true);
                        }
                    }
                }
                Event::ToggleCapture => {
                    if let Err(error) = state.toggle_capture() {
                        let message = state.language.borrow().capture_toggle_error(&error);
                        win32::report_message(None, &message, true);
                    } else if let Some((handle, view)) = &active {
                        let _ = handle.update(cx, |_, _, cx| {
                            let _ = view.update(cx, |_, cx| cx.notify());
                        });
                    }
                }
                Event::SaveCurrent => {
                    state.listener.save_current();
                }
                Event::ManualSaveFailed => {
                    let lang = state.language.borrow();
                    win32::report_message(
                        None,
                        &lang.shortcut_action_error(&lang.shortcut_clipboard_busy()),
                        true,
                    );
                }
                Event::Clipboard(_) | Event::BufferCapture(_, _) | Event::GroupCapture(_, _) | Event::HistoryChanged => {
                    if matches!(event, Event::HistoryChanged)
                        && let Err(error) =
                            state.update_hotkeys(&state.settings.borrow(), &state.language.borrow())
                    {
                        crate::log_error!("Could not refresh hotkeys: {error:#}");
                    }
                    if let Some((handle, view)) = &active {
                        if matches!(event, Event::HistoryChanged)
                            && let Ok(Some(hwnd)) =
                                handle.update(cx, |_, window, _| native_window(window))
                        {
                            win32::style_quick_paste(hwnd, state.settings.borrow().quick_paste);
                        }
                        let _ = handle.update(cx, |_, window, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.sync_language(window, cx);
                                view.refresh(false, cx);
                            });
                        });
                    }
                }
                Event::Hotkey(target, _, action)
                    if action != ShortcutAction::Show
                        && !matches!(action, ShortcutAction::Clip(id) if state.history.borrow().group(id).ok().flatten().is_some()) =>
                {
                    let mut target = target;
                    let mut group = ROOT_GROUP_ID;
                    if let Some((handle, view)) = &active
                        && handle
                            .update(cx, |_, window, cx| {
                                if window.is_window_active() && window.has_active_dialog(cx) {
                                    return true;
                                }
                                if window.is_window_active() && let ShortcutAction::MoveToGroup(id) = action {
                                    let _ = view.update(cx, |view, cx| {
                                        if view.database_generation.get() == view.loaded_generation {
                                            view.move_selection_to_group(id, window, cx);
                                        }
                                    });
                                    return true;
                                }
                                let _ = view.update(cx, |view, _| {
                                    if view.database_generation.get() == view.loaded_generation {
                                        group = view.group_id();
                                    }
                                    if target.is_invalid() && window.is_window_active() {
                                        target = view.target;
                                    }
                                });
                                false
                            })
                            .unwrap_or(false)
                    {
                        continue;
                    }
                    if let Err(error) = dispatch_shortcut(&state, target, group, action) {
                        let message = state.language.borrow().shortcut_action_error(&error);
                        win32::report_message(None, &message, true);
                    }
                }
                Event::Show(target) | Event::Hotkey(target, _, _) => {
                    let open_group = match event {
                        Event::Hotkey(_, _, ShortcutAction::Clip(id)) => Some(id),
                        _ => None,
                    };
                    if let Some((handle, view)) = &active
                        && let Ok(Some((hwnd, placement))) = handle.update(cx, |_, window, cx| {
                            let hwnd = native_window(window)?;
                            view.update(cx, |view, cx| {
                                if !target.is_invalid() {
                                    view.target = target;
                                }
                                let settings = view.settings.borrow().quick_paste;
                                let placement = (!target.is_invalid() && !settings.always_on_top)
                                    .then_some((target, settings));
                                if let Some(id) = open_group {
                                    view.browse(id, window, cx);
                                }
                                (hwnd, placement)
                            })
                            .ok()
                        })
                    {
                        win32::show_quick_paste(hwnd, placement);
                        continue;
                    }

                    let popup_state = state.clone();
                    let events = sender.clone();
                    let language = state.language.clone();
                    let task = cx.update(|cx| {
                        let bounds = Bounds::centered(None, size(px(300.), px(300.)), cx);
                        let options = WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            kind: WindowKind::Normal,
                            titlebar: None,
                            show: false,
                            window_min_size: Some(size(px(200.), px(160.))),
                            ..Default::default()
                        };
                        gpui_kit::open_window(options, cx, move |window, cx| {
                            window.set_window_title(&language.borrow().quick_paste_title());
                            cx.new(|cx| {
                                let mut view = QuickPaste::new(&popup_state, (target, events), window, cx);
                                if let Some(id) = open_group {
                                    view.browse(id, window, cx);
                                }
                                view
                            })
                        })
                    });
                    match task.await {
                        Ok((handle, view)) => {
                            if let Ok(Some(hwnd)) =
                                handle.update(cx, |_, window, _| native_window(window))
                            {
                                let settings = state.settings.borrow().quick_paste;
                                win32::style_quick_paste(hwnd, settings);
                                win32::show_quick_paste(hwnd, Some((target, settings)));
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
                Event::OpenOptions => {
                    if let Some((handle, _)) = &options
                        && let Ok(Some(hwnd)) =
                            handle.update(cx, |_, window, _| native_window(window))
                    {
                        win32::focus_window(hwnd);
                        continue;
                    }

                    let state = state.clone();
                    let settings = state.settings.borrow().clone();
                    let sender = sender.clone();
                    let import_sender = sender.clone();
                    let maintenance_sender = sender.clone();
                    let task = cx.update(|cx| {
                        let bounds = Bounds::centered(None, size(px(740.), px(600.)), cx);
                        let window_options = WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            kind: WindowKind::Normal,
                            is_resizable: false,
                            is_minimizable: false,
                            ..Default::default()
                        };
                        gpui_kit::open_window(window_options, cx, move |window, cx| {
                            window.set_window_title(&state.language.borrow().options_title());
                            let inventory_state = state.clone();
                            cx.new(|cx| {
                                OptionsWindow::new(
                                    settings,
                                    state.themes.clone(),
                                    state.languages.clone(),
                                    state.language.clone(),
                                    state.history.clone(),
                                    state.directory.clone(),
                                    move |settings| {
                                        let result = state.apply(settings);
                                        let _ = sender.try_send(Event::HistoryChanged);
                                        result
                                    },
                                    move |window| {
                                        if let Some(owner) = native_window(window) {
                                            let _ = import_sender
                                                .try_send(Event::ChooseLegacyDatabase(owner));
                                        }
                                    },
                                    move |action, window| {
                                        if let Some(owner) = native_window(window) {
                                            let _ = maintenance_sender.try_send(
                                                Event::DatabaseMaintenance(action, owner),
                                            );
                                        }
                                    },
                                    move || {
                                        global_hotkey_inventory(
                                            &inventory_state.settings.borrow(),
                                            &inventory_state.history.borrow(),
                                            &inventory_state.listener,
                                            &inventory_state.language.borrow(),
                                        )
                                    },
                                    window,
                                    cx,
                                )
                            })
                        })
                    });
                    match task.await {
                        Ok((handle, view)) => {
                            if let Ok(Some(hwnd)) =
                                handle.update(cx, |_, window, _| native_window(window))
                            {
                                win32::focus_window(hwnd);
                            }
                            options = Some((handle, view.downgrade()));
                        }
                        Err(error) => {
                            options = None;
                            win32::report_startup_error(
                                &error.context("Could not open Ditto Options"),
                            );
                        }
                    }
                }
                Event::Quit => {
                    if let Some((handle, view)) = &active {
                        let _ = handle.update(cx, |_, window, cx| {
                            let _ = view.update(cx, |view, _| view.save_window_bounds(window));
                        });
                    }
                    cx.update(|cx| cx.quit());
                    break;
                }
            }
        }
    })
    .detach();
    Ok(())
}

pub(super) fn maintain_database(
    path: &Path,
    action: DatabaseAction,
    destination: Option<PathBuf>,
    language: &Language,
) -> Result<String> {
    let mut history = History::open(path).context("Could not open Ditto history")?;
    match action {
        DatabaseAction::Restore => unreachable!(),
        DatabaseAction::Backup => {
            let destination = destination.context("No backup destination selected")?;
            history
                .backup_to(&destination)
                .context("Could not back up the database. Choose a new file name if the file already exists.")?;
            Ok(language.database_backup_created(&destination))
        }
        DatabaseAction::Compact => {
            history
                .compact()
                .context("Could not compact the database")?;
            Ok(language.database_compacted())
        }
        DatabaseAction::Repair => {
            history.repair().context("Could not repair the database")?;
            Ok(language.database_repaired())
        }
        DatabaseAction::DeleteUnusedClips => {
            let deleted = history
                .delete_unused_clips()
                .map_err(|error| anyhow::anyhow!(language.err_delete_unused_clips(&error)))?;
            Ok(language.unused_clips_deleted(deleted))
        }
        DatabaseAction::RemoveAll => {
            let removed = history
                .delete_everything()
                .map_err(|error| anyhow::anyhow!(language.err_remove_all(&error)))?;
            Ok(language.all_clips_removed(removed))
        }
        DatabaseAction::ResetClipOrder(group) => {
            history
                .reset_clip_order(group)
                .map_err(|error| anyhow::anyhow!(language.err_reset_clip_order(&error)))?;
            Ok(language.clip_order_reset())
        }
    }
}

pub(super) fn pick_restore_backup(
    owner: HWND,
    directory: &Path,
    lang: &Language,
) -> Result<Option<PathBuf>> {
    let backups = directory.join("Backups");
    let folder = if backups.is_dir() {
        &backups
    } else {
        directory
    };
    win32::choose_database_file(
        owner,
        Some(folder),
        &lang.restore_backup(),
        (&lang.restore_database_filter(), "*.sqlite3;*.zdb;*.gz;*.z"),
        &lang.file_filter_all(),
    )
    .with_context(|| lang.database_picker_error())
}

pub(super) fn restore_backup(target: &Path, backup: &Path, lang: &Language) -> Result<()> {
    History::restore_with_legacy(target, backup, |source, destination| {
        legacy_import::import(destination, source)
            .map(drop)
            .map_err(std::io::Error::other)
    })
    .with_context(|| lang.database_restore_error())
}
