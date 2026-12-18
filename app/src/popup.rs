use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result};
use ditto_core::keybindings::{
    ActionInput, ActionMatcher, MatchResult, MouseAction, QuickPasteAction,
};
use ditto_core::paste::TextTransform;
use ditto_core::search::SearchMode;
use ditto_core::transfer;
use ditto_core::{
    Clip, ClipOrder, ClipShortcut, Format, Group, History, Hotkey, HotkeyModifiers, ROOT_GROUP_ID,
    Settings, StickyOrder, default_legacy_database,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{Sizable as _, WindowExt as _, checkbox::Checkbox};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use raw_window_handle::RawWindowHandle;
use windows::Win32::Foundation::HWND;

use crate::clip_editor::{ClipEditor, Draft};
use crate::clip_transfer::{self, CompareError};
use crate::description_window::DescriptionWindow;
use crate::language::{Language, Languages};
use crate::options::{
    DatabaseAction, GlobalHotkeyEntry, OptionsWindow, action_input_from_key, database_path_row,
    dialog_button, open_global_hotkeys_dialog, shortcut_field, shortcut_from_key,
};
use crate::paste::{self, PasteMode};
use crate::selection::Selection;
use crate::theme::{Palette, QUICK_PASTE_INDEX, Themes};
use crate::win32::{
    self, ClipExport, DragClips, DragOutcome, Event, GroupCaptureTarget, Listener, ShortcutAction,
    TrayLabels,
};
use crate::{legacy_import, preview};

const MATCH_LIMIT: u32 = 50;
const CAPTION_ASSET: &str = "ditto-caption.svg";
const FOLDER_ASSET: &str = "icons/folder.svg";
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// How far the mouse moves with the button down before a row is dragged,
/// Windows' default drag rectangle.
const DRAG_THRESHOLD: Pixels = px(4.);
const DRAG_FILE_NAME_LIFETIME: Duration = Duration::from_secs(2 * 60);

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

struct OptionsState {
    settings: Rc<RefCell<Settings>>,
    themes: Themes,
    palette: Rc<Cell<Palette>>,
    languages: Languages,
    language: Rc<RefCell<Language>>,
    path: PathBuf,
    directory: PathBuf,
    backup_directory: PathBuf,
    history_path: RefCell<PathBuf>,
    history: Rc<RefCell<History>>,
    database_generation: Rc<Cell<u64>>,
    listener: Rc<Listener>,
    /// Clip chosen with Select Left Text, kept while the window is closed.
    compare_left: Rc<Cell<Option<i64>>>,
}

fn tray_labels(language: &Language) -> TrayLabels {
    TrayLabels {
        show_quick_paste: language.tray_show_quick_paste(),
        options: language.tray_options(),
        import_legacy: language.tray_import_legacy(),
        import_clips: language.tray_import_clips(),
        quit: language.tray_quit(),
        connect: language.clipboard_connection(false),
        disconnect: language.clipboard_connection(true),
        disconnected: language.clipboard_disconnected(),
        save_current: language.save_current_clipboard(),
    }
}

impl OptionsState {
    fn toggle_capture(&self) -> Result<()> {
        let mut settings = self.settings.borrow_mut();
        let mut next = settings.clone();
        next.capture.connected = !next.capture.connected;
        next.save(&self.path)?;
        self.listener.update_capture_settings(&next.capture);
        *settings = next;
        Ok(())
    }

    fn update_hotkeys(&self, settings: &Settings, lang: &Language) -> Result<()> {
        update_hotkeys(&self.listener, &self.history.borrow(), settings, lang)
    }

    fn prune(&self) -> Result<usize> {
        prune_history(&mut self.history.borrow_mut(), &self.settings.borrow())
    }

    fn database_changed(&self, history: History) {
        self.history.replace(history);
        self.settings.borrow_mut().last_toggled_group = None;
        self.database_generation
            .set(self.database_generation.get().wrapping_add(1));
    }

    fn apply(&self, mut settings: Settings) -> Result<()> {
        let previous = self.settings.borrow().clone();
        settings.search = previous.search;
        settings.capture.connected = previous.capture.connected;
        settings.quick_paste.bounds = previous.quick_paste.bounds;
        settings.last_toggled_group = previous.last_toggled_group;
        let (dark, accent) = win32::theme_preferences();
        let palette = self.themes.load(settings.theme.as_deref(), dark, accent)?;
        let language = self.languages.load(settings.language.as_deref())?;
        let path = if settings.database_path != previous.database_path {
            crate::data_directory::database_path(&self.directory, settings.database_path.as_deref())
        } else {
            self.history_path.borrow().clone()
        };
        let next_history = if path != *self.history_path.borrow() {
            settings.last_toggled_group = None;
            Some(
                History::open_working_database(&path)
                    .with_context(|| language.database_open_error(&path))?,
            )
        } else {
            None
        };
        let startup_changed = settings.start_with_windows != previous.start_with_windows;
        if let Some(history) = &next_history {
            update_hotkeys(&self.listener, history, &settings, &language)?;
        } else {
            self.update_hotkeys(&settings, &language)?;
        }
        if startup_changed
            && let Err(error) = win32::set_start_with_windows(settings.start_with_windows)
        {
            return self.restore_hotkey(previous, error);
        }
        if let Err(error) = settings
            .save(&self.path)
            .context("Could not save Ditto settings")
        {
            let error = if startup_changed {
                match win32::set_start_with_windows(previous.start_with_windows) {
                    Ok(()) => error,
                    Err(restore) => error.context(format!(
                        "Could not restore Windows startup setting: {restore:#}"
                    )),
                }
            } else {
                error
            };
            return self.restore_hotkey(previous, error);
        }
        let enable_backups = settings.automatic_backups && !previous.automatic_backups;
        if let Some(history) = next_history {
            self.history_path.replace(path);
            self.database_changed(history);
        }
        self.listener.update_capture_settings(&settings.capture);
        self.listener.update_paste_keys(&settings.paste_keys);
        let tray = (settings.quick_paste.show_tray_icon, settings.hotkey);
        self.settings.replace(settings);
        self.palette.set(palette);
        self.listener.update_tray_labels(tray_labels(&language));
        self.language.replace(language);
        self.listener
            .set_tray_visibility(tray.0, tray.1)
            .context("Settings saved, but could not update the Ditto system tray icon")?;
        if enable_backups {
            self.history
                .borrow()
                .backup_daily(&self.backup_directory, SystemTime::now())
                .context("Settings saved, but could not back up clipboard history")?;
        }
        self.prune()
            .map(|_| ())
            .context("Settings saved, but could not prune clipboard history")
    }

    fn restore_hotkey(&self, previous: Settings, error: anyhow::Error) -> Result<()> {
        Err(
            match self.update_hotkeys(&previous, &self.language.borrow()) {
                Ok(()) => error,
                Err(restore) => error.context(format!(
                    "Could not restore the previous shortcut: {restore:#}"
                )),
            },
        )
    }
}

fn update_hotkeys(
    listener: &Listener,
    history: &History,
    settings: &Settings,
    lang: &Language,
) -> Result<()> {
    let mut keys = configured_hotkeys(settings);
    for (key, _) in &keys {
        anyhow::ensure!(
            history.clip_for_local_shortcut(*key)?.is_none()
                && history.entry_for_local_shortcut(*key, true)?.is_none(),
            "{}",
            lang.shortcut_in_use(*key)
        );
    }
    add_entry_hotkeys(history, &mut keys)?;
    listener.update_hotkeys(&keys, lang)
}

fn add_entry_hotkeys(history: &History, keys: &mut Vec<(Hotkey, ShortcutAction)>) -> Result<()> {
    keys.extend(
        history
            .clip_shortcuts(true)?
            .into_iter()
            .map(|(id, key)| (key, ShortcutAction::Clip(id))),
    );
    keys.extend(
        history
            .entry_shortcuts(true, true)?
            .into_iter()
            .map(|(id, key)| (key, ShortcutAction::MoveToGroup(id))),
    );
    Ok(())
}

fn prune_history(history: &mut History, settings: &Settings) -> Result<usize> {
    Ok(history.prune(
        settings
            .max_saved_copies_enabled
            .then_some(settings.max_saved_copies),
        settings
            .expire_after_enabled
            .then_some(settings.expire_after_days),
    )?)
}

fn configured_hotkeys(settings: &Settings) -> Vec<(ditto_core::Hotkey, ShortcutAction)> {
    let mut keys = vec![(settings.hotkey, ShortcutAction::Show)];
    for key in settings.activate_hotkeys.into_iter().flatten() {
        keys.push((key, ShortcutAction::Show));
    }
    if let Some(key) = settings.text_only_paste_hotkey {
        keys.push((key, ShortcutAction::TextOnlyPaste));
    }
    keys.extend(
        [
            (settings.capture.save_current, ShortcutAction::SaveCurrent),
            (settings.capture.copy_and_save, ShortcutAction::CopyAndSave),
        ]
        .into_iter()
        .filter_map(|(key, action)| key.map(|key| (key, action))),
    );
    keys.extend(
        settings
            .position_hotkeys
            .iter()
            .enumerate()
            .filter_map(|(index, key)| key.map(|key| (key, ShortcutAction::Position(index)))),
    );
    for (slot, buffer) in settings.copy_buffers.iter().enumerate() {
        for (key, action) in [
            (buffer.copy, ShortcutAction::Copy(slot)),
            (buffer.paste, ShortcutAction::Paste(slot)),
            (buffer.cut, ShortcutAction::Cut(slot)),
        ] {
            if let Some(key) = key {
                keys.push((key, action));
            }
        }
    }
    keys
}

fn global_hotkey_inventory(
    settings: &Settings,
    history: &History,
    listener: &Listener,
    lang: &Language,
) -> Vec<GlobalHotkeyEntry> {
    let registered = listener.registered_hotkeys();
    let is_registered = |hotkey: Hotkey, action: ShortcutAction| {
        registered
            .iter()
            .any(|&(reg_key, reg_action)| reg_key == hotkey && reg_action == action)
    };
    let mut entries = Vec::new();
    entries.push(GlobalHotkeyEntry {
        description: lang.activate_ditto(),
        hotkey: settings.hotkey,
        registered: is_registered(settings.hotkey, ShortcutAction::Show),
    });
    for (index, key) in settings.activate_hotkeys.into_iter().enumerate() {
        if let Some(hotkey) = key {
            entries.push(GlobalHotkeyEntry {
                description: lang.activate_ditto_extra(index),
                hotkey,
                registered: is_registered(hotkey, ShortcutAction::Show),
            });
        }
    }
    if let Some(hotkey) = settings.text_only_paste_hotkey {
        entries.push(GlobalHotkeyEntry {
            description: lang.text_only_paste(),
            hotkey,
            registered: is_registered(hotkey, ShortcutAction::TextOnlyPaste),
        });
    }
    if let Some(hotkey) = settings.capture.save_current {
        entries.push(GlobalHotkeyEntry {
            description: lang.save_current_clipboard(),
            hotkey,
            registered: is_registered(hotkey, ShortcutAction::SaveCurrent),
        });
    }
    if let Some(hotkey) = settings.capture.copy_and_save {
        entries.push(GlobalHotkeyEntry {
            description: lang.copy_and_save_clipboard(),
            hotkey,
            registered: is_registered(hotkey, ShortcutAction::CopyAndSave),
        });
    }
    for (index, key) in settings.position_hotkeys.into_iter().enumerate() {
        if let Some(hotkey) = key {
            entries.push(GlobalHotkeyEntry {
                description: format!("{} {}", lang.paste_position(), index + 1),
                hotkey,
                registered: is_registered(hotkey, ShortcutAction::Position(index)),
            });
        }
    }
    for (slot, buffer) in settings.copy_buffers.iter().enumerate() {
        for (key, op_label, action) in [
            (
                buffer.copy,
                lang.copy_buffer_copy(),
                ShortcutAction::Copy(slot),
            ),
            (
                buffer.paste,
                lang.copy_buffer_paste(),
                ShortcutAction::Paste(slot),
            ),
            (
                buffer.cut,
                lang.copy_buffer_cut(),
                ShortcutAction::Cut(slot),
            ),
        ] {
            if let Some(hotkey) = key {
                entries.push(GlobalHotkeyEntry {
                    description: format!("{} - {op_label}", lang.copy_buffer_title(slot + 1)),
                    hotkey,
                    registered: is_registered(hotkey, action),
                });
            }
        }
    }
    if let Ok(clip_shortcuts) = history.clip_shortcuts(true) {
        let prefix = lang.global_hotkeys_clip_prefix();
        for (id, hotkey) in clip_shortcuts {
            let clip_name = history
                .formats(id)
                .ok()
                .filter(|formats| !formats.is_empty())
                .map(|formats| preview::description(&formats))
                .unwrap_or_else(|| format!("#{id}"));
            entries.push(GlobalHotkeyEntry {
                description: format!("{prefix}{clip_name}"),
                hotkey,
                registered: is_registered(hotkey, ShortcutAction::Clip(id)),
            });
        }
    }
    entries
}

fn paste_shortcut(
    history: &Rc<RefCell<History>>,
    listener: &Listener,
    target: HWND,
    id: i64,
    destination: PasteDestination,
    order_scope: Option<i64>,
    lang: &Language,
) -> Result<()> {
    let formats = history.borrow().formats(id)?;
    if !formats.is_empty() {
        match destination {
            PasteDestination::Buffer => listener.paste_buffer(target, &formats, lang)?,
            PasteDestination::Window => listener.paste(target, &formats, lang)?,
            PasteDestination::Clipboard => listener.copy_clip(&formats)?,
        }
        let updated = if let Some(group) = order_scope {
            history
                .borrow_mut()
                .bump_pasted_clips_in_group(&[id], group)
        } else {
            history.borrow_mut().record_paste(&[id])
        };
        crate::stats::record_paste();
        if let Err(error) = updated {
            eprintln!("Could not update pasted clip: {error}");
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasteDestination {
    Window,
    Clipboard,
    Buffer,
}

impl PasteDestination {
    fn for_send_paste(send_paste: bool) -> Self {
        if send_paste {
            Self::Window
        } else {
            Self::Clipboard
        }
    }
}

fn dispatch_shortcut(
    state: &OptionsState,
    target: HWND,
    group: i64,
    action: ShortcutAction,
) -> Result<()> {
    let lang = state.language.borrow();
    let settings = state.settings.borrow();
    let (clip, destination, order_scope) = match action {
        ShortcutAction::Show => return Ok(()),
        ShortcutAction::TextOnlyPaste => {
            if target.is_invalid() {
                return Ok(());
            }
            return state
                .listener
                .paste_current_clipboard_plain_text(target, &lang);
        }
        ShortcutAction::SaveCurrent => {
            state.listener.save_current();
            return Ok(());
        }
        ShortcutAction::CopyAndSave => {
            if target.is_invalid() {
                return Ok(());
            }
            return state.listener.copy_and_save(target, &lang);
        }
        ShortcutAction::MoveToGroup(id) => {
            if target.is_invalid() || state.history.borrow().group(id)?.is_none() {
                return Ok(());
            }
            return state.listener.copy_and_save_to_group(
                target,
                Some(GroupCaptureTarget {
                    id,
                    database_generation: state.database_generation.get(),
                }),
                &lang,
            );
        }
        ShortcutAction::Copy(slot) | ShortcutAction::Cut(slot) => {
            if target.is_invalid() {
                return Ok(());
            }
            return state.listener.capture_buffer(
                target,
                slot,
                action == ShortcutAction::Cut(slot),
                &lang,
            );
        }
        ShortcutAction::Position(index) => {
            let group = if settings.position_hotkeys_use_current_group {
                group
            } else {
                ROOT_GROUP_ID
            };
            (
                state.history.borrow().clip_at_position(group, index)?,
                PasteDestination::for_send_paste(settings.send_paste_on_position_hotkeys),
                (settings.move_position_clip_to_top && settings.update_order_on_paste)
                    .then_some(group),
            )
        }
        ShortcutAction::Clip(id) => (
            Some(id),
            PasteDestination::Window,
            settings.update_order_on_paste.then_some(ROOT_GROUP_ID),
        ),
        ShortcutAction::Paste(slot) => (
            state.history.borrow().buffer_clip(slot)?,
            PasteDestination::Buffer,
            None,
        ),
    };
    if let Some(id) = clip
        && (destination == PasteDestination::Clipboard || !target.is_invalid())
    {
        paste_shortcut(
            &state.history,
            &state.listener,
            target,
            id,
            destination,
            order_scope,
            &lang,
        )?;
    }
    Ok(())
}

struct Startup {
    directory: PathBuf,
    portable: bool,
    path: PathBuf,
    settings: Settings,
    themes: Themes,
    palette: Palette,
    languages: Languages,
    language: Language,
}

fn start(cx: &mut App) -> Result<()> {
    let (directory, portable) = crate::data_directory::resolve(&std::env::current_exe()?, || {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    })
    .context("Could not resolve the Ditto data folder")?;
    std::fs::create_dir_all(&directory).context("Could not create the Ditto history directory")?;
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
    match History::open_working_database(&history_path) {
        Ok(history) => start_with_history(startup, history_path, history, cx),
        Err(error) => {
            DatabaseRecovery::open(startup, history_path, error, cx);
            Ok(())
        }
    }
}

struct DatabaseRecovery {
    startup: Option<Startup>,
    configured_path: Option<String>,
    path: PathBuf,
    error: String,
    input: Entity<InputState>,
}

impl DatabaseRecovery {
    fn open(startup: Startup, path: PathBuf, error: std::io::Error, cx: &mut App) {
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

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn confirm_restore(&self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

fn start_with_history(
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
        eprintln!("Could not back up clipboard history: {error}");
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
    cx.spawn(async move |cx| {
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
                    Err(error) => eprintln!("Could not save clipboard history: {error}"),
                }
                if let Err(error) = state.prune() {
                    eprintln!("Could not prune clipboard history: {error}");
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
                            eprintln!("Could not back up clipboard history: {error:#}");
                        }
                    }
                    match state.prune() {
                        Ok(removed) if removed > 0 => {
                            let _ = sender.try_send(Event::HistoryChanged);
                        }
                        Ok(_) => {}
                        Err(error) => eprintln!("Could not prune clipboard history: {error:#}"),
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
                                eprintln!("Could not prune clipboard history: {error}");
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
                        eprintln!("Could not refresh hotkeys: {error:#}");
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

fn maintain_database(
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

fn pick_restore_backup(owner: HWND, directory: &Path, lang: &Language) -> Result<Option<PathBuf>> {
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

fn restore_backup(target: &Path, backup: &Path, lang: &Language) -> Result<()> {
    History::restore_with_legacy(target, backup, |source, destination| {
        legacy_import::import(destination, source)
            .map(drop)
            .map_err(std::io::Error::other)
    })
    .with_context(|| lang.database_restore_error())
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
    compare_left: Rc<Cell<Option<i64>>>,
    /// The row a left mouse press started on, until a drag starts or the
    /// button is released.
    drag_start: Option<(usize, i64, Point<Pixels>)>,
    /// The name set with Set Drag File Name and when it was set.
    drag_file_name: Option<(String, Instant)>,
    database_generation: Rc<Cell<u64>>,
    loaded_generation: u64,
    listener: Rc<Listener>,
    palette: Rc<Cell<Palette>>,
    language: Rc<RefCell<Language>>,
    target: HWND,
    events: async_channel::Sender<Event>,
    input: Entity<InputState>,
    rows: Vec<HistoryRow>,
    selection: Selection,
    all_loaded: bool,
    list_focus: FocusHandle,
    shortcut_focus: FocusHandle,
    settings: Rc<RefCell<Settings>>,
    settings_path: PathBuf,
    starred_only: bool,
    scroll: ScrollHandle,
    current_group: Option<Group>,
    panel: Panel,
    description: Option<(AnyWindowHandle, WeakEntity<DescriptionWindow>)>,
    opening_description: bool,
    action_matcher: ActionMatcher,
    chord_generation: u64,
    error: Option<String>,
    _input_events: Subscription,
    _keys: Subscription,
    _activation: Subscription,
    protected_icon: Arc<Image>,
}

enum Panel {
    Closed,
    Search,
    Context {
        id: Option<i64>,
        position: Point<Pixels>,
        menu: ContextMenu,
    },
    Groups {
        moving: Vec<i64>,
        groups: Vec<Group>,
        cursor: Option<i64>,
    },
    Name {
        edit: GroupEdit,
        input: Entity<InputState>,
    },
    Properties {
        id: i64,
        move_to_group: bool,
        hotkey: Option<Hotkey>,
        global: bool,
        recording: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContextMenu {
    Main,
    SpecialPaste,
    QuickProperties,
    ClipOrder,
    Compare,
    ImportExport,
}

#[derive(Clone, Copy)]
enum GroupEdit {
    Create,
    CreateWithSelection,
    Rename(i64),
    QuickPasteText(i64),
    DragFileName,
}

#[derive(Clone, Copy)]
enum SearchAction {
    Description,
    FullText,
    QuickPaste,
    Mode(SearchMode),
    Starred,
}

#[derive(Clone, Copy)]
enum MenuAction {
    Activate(i64),
    Paste(PasteMode),
    Context(ContextMenu),
    CopySelection,
    Order(ClipOrder),
    Sticky(StickyOrder),
    Star(i64),
    Move,
    ShowGroups,
    ToggleLastGroup,
    Edit(GroupEdit),
    Delete(i64),
    DeleteEntries,
    ChangeEntries(EntryChange),
    NewClip,
    EditClip,
    Properties(i64, bool),
    Description(i64),
    ToggleCapture,
    SaveCurrent,
    SelectLeftCompare,
    CompareAgainstLeft,
    CompareSelected,
    ImportClips,
    Export(ClipExport),
    SetDragFileName,
    Options,
    Quit,
}

#[derive(Clone, Copy)]
enum EntryChange {
    Delete,
    RetentionProtection(bool),
    RemoveHotKey,
    RemoveQuickPaste,
}

#[derive(Clone, Copy)]
enum SelectionAction {
    Paste(PasteMode),
    Copy,
}

impl SelectionAction {
    fn behavior(self, settings: &Settings) -> (PasteMode, PasteDestination, bool) {
        match self {
            Self::Copy => (
                PasteMode::Normal,
                PasteDestination::Clipboard,
                settings.update_order_on_ctrl_c,
            ),
            Self::Paste(mode) => (
                mode,
                PasteDestination::for_send_paste(settings.send_paste_after_selection),
                mode != PasteMode::KeepOrder && settings.update_order_on_paste,
            ),
        }
    }
}

struct HistoryRow {
    id: i64,
    preview: String,
    thumbnail: Option<Arc<Image>>,
    is_group: bool,
    parent_id: i64,
    is_sticky: bool,
    retention_protected: bool,
}

impl From<Clip> for HistoryRow {
    fn from(clip: Clip) -> Self {
        Self {
            id: clip.id,
            preview: clip.preview,
            thumbnail: clip
                .thumbnail
                .map(|png| Arc::new(Image::from_bytes(ImageFormat::Png, png))),
            is_group: clip.is_group,
            parent_id: clip.parent_id,
            is_sticky: clip.is_sticky,
            retention_protected: clip.retention_protected,
        }
    }
}

impl QuickPaste {
    #[allow(clippy::too_many_arguments)]
    fn new(
        state: &OptionsState,
        (target, events): (HWND, async_channel::Sender<Event>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = state.language.borrow().search_placeholder();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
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
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() && !win32::foreground_target().is_invalid() {
                view.save_window_bounds(window);
                view.close_description(cx);
                if view.settings.borrow().quick_paste.hides_on_deactivate() {
                    view.dismiss(window, cx, false);
                }
            }
            cx.notify();
        });
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |view, cx| view.dismiss(window, cx, true))
                .is_err()
        });
        cx.on_release(|view, cx| {
            if let Some((handle, _)) = view.description.take() {
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
        })
        .detach();
        let mut view = Self {
            history: state.history.clone(),
            compare_left: state.compare_left.clone(),
            drag_start: None,
            drag_file_name: None,
            database_generation: state.database_generation.clone(),
            loaded_generation: state.database_generation.get(),
            listener: state.listener.clone(),
            palette: state.palette.clone(),
            language: state.language.clone(),
            target,
            events,
            input,
            rows: Vec::new(),
            selection: Selection::default(),
            all_loaded: false,
            list_focus: cx.focus_handle(),
            shortcut_focus: cx.focus_handle().tab_stop(true),
            settings: state.settings.clone(),
            settings_path: state.path.clone(),
            starred_only: false,
            scroll: ScrollHandle::new(),
            current_group: None,
            panel: Panel::Closed,
            description: None,
            opening_description: false,
            action_matcher: ActionMatcher::default(),
            chord_generation: 0,
            error: None,
            _input_events: subscription,
            _keys: keys,
            _activation: activation,
            protected_icon: Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../../res/yellow_star_16_16.png").to_vec(),
            )),
        };
        view.refresh(true, cx);
        window.focus(&view.input.read(cx).focus_handle(cx), cx);
        view
    }

    fn save_window_bounds(&self, window: &Window) {
        let Some(bounds) = native_window(window).and_then(win32::quick_paste_bounds) else {
            return;
        };
        let mut settings = self.settings.borrow_mut();
        if settings.quick_paste.bounds != Some(bounds) {
            settings.quick_paste.bounds = Some(bounds);
            if let Err(error) = settings.save(&self.settings_path) {
                eprintln!("Could not save Quick Paste window bounds: {error}");
            }
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>, restore_target: bool) {
        self.save_window_bounds(window);
        self.close_description(cx);
        if restore_target && !self.target.is_invalid() {
            win32::focus_window(self.target);
        }
        if self.settings.borrow().quick_paste.minimizes_on_close() {
            window.minimize_window();
        } else {
            window.remove_window();
        }
    }

    fn sync_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (title, placeholder) = {
            let lang = self.language.borrow();
            (lang.quick_paste_title(), lang.search_placeholder())
        };
        window.set_window_title(&title);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
    }

    fn refresh(&mut self, reset: bool, cx: &mut Context<Self>) {
        let database_changed = self.database_generation.get() != self.loaded_generation;
        if database_changed {
            self.loaded_generation = self.database_generation.get();
            self.close_description(cx);
            self.current_group = None;
            self.panel = Panel::Closed;
        }
        let reset = reset || database_changed;
        if reset {
            self.all_loaded = false;
        }
        let limit = if self.all_loaded {
            u32::MAX
        } else {
            MATCH_LIMIT
        };
        let previous = self.row_ids();
        let query = self.input.read(cx).value();
        match self.matching_rows(&query, limit) {
            Ok(rows) => {
                self.rows = rows.into_iter().map(HistoryRow::from).collect();
                self.error = None;
            }
            Err(error) => {
                self.rows.clear();
                self.error = Some(self.language.borrow().err_read_history(&error));
            }
        }
        self.selection.refresh(&previous, &self.row_ids(), reset);
        if reset {
            self.scroll.set_offset(point(px(0.), px(0.)));
        } else {
            self.scroll.scroll_to_item(self.selection.cursor);
        }
        cx.notify();
    }

    fn matching_rows(&self, query: &str, limit: u32) -> Result<Vec<Clip>> {
        Ok(self.history.borrow().quick_paste_search(
            self.group_id(),
            query,
            self.settings.borrow().search,
            self.starred_only,
            limit,
        )?)
    }

    fn literal_search(&self, cx: &App, description_only: bool) -> String {
        let query = self.input.read(cx).value();
        let (targets, query) = self.settings.borrow().search.targets(&query);
        if targets.mode == SearchMode::Contains
            && (targets.description || (!description_only && targets.full_text))
        {
            query.to_lowercase()
        } else {
            String::new()
        }
    }

    fn change_search(&mut self, action: SearchAction, cx: &mut Context<Self>) {
        if matches!(action, SearchAction::Starred) {
            self.starred_only = !self.starred_only;
        } else {
            let mut settings = self.settings.borrow().clone();
            match action {
                SearchAction::Description => {
                    settings.search.description = !settings.search.description
                }
                SearchAction::FullText => settings.search.full_text = !settings.search.full_text,
                SearchAction::QuickPaste => {
                    settings.search.quick_paste = !settings.search.quick_paste
                }
                SearchAction::Mode(mode) => settings.search.mode = mode,
                SearchAction::Starred => unreachable!(),
            }
            if let Err(error) = settings.save(&self.settings_path) {
                let message = self.language.borrow().err_save_search_settings(&error);
                self.show_error(message, cx);
                return;
            }
            self.settings.replace(settings);
        }
        self.refresh(true, cx);
    }

    fn save_quick_paste_settings(&mut self, window: &Window, cx: &mut Context<Self>) {
        let settings = self.settings.borrow().clone();
        if let Err(error) = settings.save(&self.settings_path) {
            eprintln!("Could not save Quick Paste settings: {error}");
        }
        if let Some(handle) = native_window(window) {
            win32::style_quick_paste(handle, settings.quick_paste);
        }
        cx.notify();
    }

    fn paste_position_in_app(
        &mut self,
        index: usize,
        plain_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.rows.len() {
            return;
        }
        self.select(index, false, false, cx);
        let mode = if plain_text {
            PasteMode::Text(TextTransform::Plain)
        } else {
            PasteMode::Normal
        };
        self.transfer_selection(SelectionAction::Paste(mode), window, cx);
    }

    fn handle_action_input(
        &mut self,
        input: ActionInput,
        cursor_position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let bindings = self.settings.borrow().quick_paste_bindings.clone();
        let description_open = self.description.is_some();
        let list_focused = self.list_focus.is_focused(window);
        let allow_delete = list_focused || self.input.read(cx).value().is_empty();
        let allow_copy = list_focused || self.input.read(cx).selected_range().is_empty();
        let now = Instant::now();
        let result = self.action_matcher.handle(&bindings, input, now, |action| {
            if action.is_description_only() {
                return description_open;
            }
            match action {
                QuickPasteAction::DeleteSelected => allow_delete,
                QuickPasteAction::CopySelection => allow_copy,
                _ => true,
            }
        });
        match result {
            MatchResult::None => false,
            MatchResult::Matched(action) => {
                self.chord_generation = self.chord_generation.wrapping_add(1);
                self.dispatch_quick_paste_action(action, cursor_position, window, cx)
            }
            MatchResult::Pending {
                timeout_ms,
                fallback,
            } => {
                self.chord_generation = self.chord_generation.wrapping_add(1);
                let generation = self.chord_generation;
                if fallback.is_some() {
                    let wait = Duration::from_millis(u64::from(timeout_ms));
                    cx.spawn_in(window, async move |view, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = view.update_in(cx, |view, window, cx| {
                            if view.chord_generation != generation {
                                return;
                            }
                            let bindings = view.settings.borrow().quick_paste_bindings.clone();
                            if let Some(action) = view
                                .action_matcher
                                .take_expired_fallback(&bindings, Instant::now())
                            {
                                view.dispatch_quick_paste_action(
                                    action,
                                    cursor_position,
                                    window,
                                    cx,
                                );
                            }
                        });
                    })
                    .detach();
                }
                true
            }
        }
    }

    fn dispatch_quick_paste_action(
        &mut self,
        action: QuickPasteAction,
        cursor_position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some((index, plain_text)) = action.position_paste() {
            self.paste_position_in_app(index, plain_text, window, cx);
            return true;
        }
        if let Some(mode) = paste_mode_for_action(action) {
            self.transfer_selection(SelectionAction::Paste(mode), window, cx);
            return true;
        }
        match action {
            QuickPasteAction::ShowDescription => {
                let search = !self.input.read(cx).value().is_empty();
                if !(search
                    && self.with_description(cx, |view, window, cx| view.find(false, window, cx)))
                    && !self.close_description(cx)
                    && let Some(id) = self.selected_id()
                {
                    self.show_description(id, window, cx);
                }
            }
            QuickPasteAction::NextDescription => {
                if let Some(content) = self.next_description(false, cx) {
                    self.with_description(cx, |view, window, cx| view.replace(content, window, cx));
                }
            }
            QuickPasteAction::PrevDescription => {
                if let Some(content) = self.next_description(true, cx) {
                    self.with_description(cx, |view, window, cx| view.replace(content, window, cx));
                }
            }
            QuickPasteAction::ToggleDescriptionWordWrap => {
                self.with_description(cx, |view, window, cx| view.toggle_wrap(window, cx));
            }
            QuickPasteAction::ShowMenu => {
                let pos = cursor_position.unwrap_or_else(|| point(px(24.), px(30.)));
                self.open_context(self.selected_id(), pos, cx);
            }
            QuickPasteAction::NewGroup => self.edit_group(GroupEdit::Create, window, cx),
            QuickPasteAction::CloseWindow => {
                if let Some(group) = &self.current_group {
                    self.browse(group.parent_id, window, cx);
                } else {
                    self.dismiss(window, cx, true);
                }
            }
            QuickPasteAction::ForceCloseWindow => self.dismiss(window, cx, true),
            QuickPasteAction::ShowGroups => self.toggle_groups(cx),
            QuickPasteAction::NewClip => self.edit_clip(true, window, cx),
            QuickPasteAction::EditClip => self.edit_clip(false, window, cx),
            QuickPasteAction::CancelFilter => {
                self.starred_only = false;
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.refresh(true, cx);
            }
            QuickPasteAction::ToggleShowPersistent => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.always_on_top = !settings.quick_paste.always_on_top;
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::ShowInTaskbar => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.show_in_taskbar = !settings.quick_paste.show_in_taskbar;
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::DeleteSelected => self.request_delete_entries(window, cx),
            QuickPasteAction::ClipProperties => {
                if let Some(id) = self.selected_id() {
                    self.show_properties(id, false, cx);
                }
            }
            QuickPasteAction::MoveClipToGroup => {
                let ids = self.selected_clip_ids();
                if !ids.is_empty() {
                    self.show_groups(ids, cx);
                }
            }
            QuickPasteAction::SaveCurrentClipboard => {
                let _ = self.events.try_send(Event::SaveCurrent);
            }
            QuickPasteAction::CompareSelectedClips => self.compare_selected(cx),
            QuickPasteAction::SelectLeftSideCompare => self.select_left_compare(cx),
            QuickPasteAction::SelectRightSideAndDoCompare => self.compare_against_left(cx),
            QuickPasteAction::ExportToTextFile => self.export_selection(ClipExport::Text, window),
            QuickPasteAction::ExportToImageFile => self.export_selection(ClipExport::Image, window),
            QuickPasteAction::ImportClip => self.import_clips(window),
            QuickPasteAction::SetDragFileName => {
                self.edit_group(GroupEdit::DragFileName, window, cx)
            }
            QuickPasteAction::MoveClipUp => self.reorder_selection(ClipOrder::Up, cx),
            QuickPasteAction::MoveClipDown => self.reorder_selection(ClipOrder::Down, cx),
            QuickPasteAction::MoveClipTop => self.reorder_selection(ClipOrder::Top, cx),
            QuickPasteAction::MoveClipLast => self.reorder_selection(ClipOrder::Bottom, cx),
            QuickPasteAction::MakeTopSticky => self.change_selection_sticky(StickyOrder::Top, cx),
            QuickPasteAction::MakeLastSticky => {
                self.change_selection_sticky(StickyOrder::Bottom, cx)
            }
            QuickPasteAction::ReplaceTopStickyClip => {
                self.change_selection_sticky(StickyOrder::ReplaceTop, cx)
            }
            QuickPasteAction::RemoveSticky => self.change_selection_sticky(StickyOrder::Remove, cx),
            QuickPasteAction::GlobalHotKeys => {
                let entries = global_hotkey_inventory(
                    &self.settings.borrow(),
                    &self.history.borrow(),
                    &self.listener,
                    &self.language.borrow(),
                );
                let lang = self.language.borrow().clone();
                open_global_hotkeys_dialog(entries, lang, window, cx);
            }
            QuickPasteAction::ToggleClipboardConnection => {
                let _ = self.events.try_send(Event::ToggleCapture);
            }
            QuickPasteAction::MoveSelectionUp => {
                let cursor = self.selection.cursor;
                self.select(cursor.saturating_sub(1), false, false, cx);
            }
            QuickPasteAction::MoveSelectionDown => {
                let cursor = self.selection.cursor;
                self.select(
                    (cursor + 1).min(self.rows.len().saturating_sub(1)),
                    false,
                    false,
                    cx,
                );
            }
            QuickPasteAction::TransparencyToggle => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.transparency_enabled =
                        !settings.quick_paste.transparency_enabled;
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::TransparencyIncrease => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.transparency_enabled = true;
                    settings.quick_paste.transparency_percent = settings
                        .quick_paste
                        .transparency_percent
                        .saturating_add(5)
                        .min(ditto_core::QuickPasteSettings::MAX_TRANSPARENCY);
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::TransparencyDecrease => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.transparency_enabled = true;
                    settings.quick_paste.transparency_percent =
                        settings.quick_paste.transparency_percent.saturating_sub(5);
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::CopySelection => {
                self.transfer_selection(SelectionAction::Copy, window, cx);
            }
            QuickPasteAction::RefreshList => self.refresh(false, cx),
            QuickPasteAction::DeleteAllNonUsedClips => {
                if let Some(owner) = native_window(window) {
                    let _ = self.events.try_send(Event::DatabaseMaintenance(
                        DatabaseAction::DeleteUnusedClips,
                        owner,
                    ));
                }
            }
            QuickPasteAction::ShowStarredClips => {
                self.starred_only = !self.starred_only;
                self.refresh(true, cx);
            }
            _ => return false,
        }
        true
    }

    fn key_down(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        if matches!(self.panel, Panel::Properties { .. }) {
            self.properties_key_down(key, window, cx);
            return;
        }
        if !key.modifiers.modified()
            && matches!(&self.panel, Panel::Groups { .. })
            && matches!(key.key.as_str(), "up" | "down" | "enter")
        {
            match key.key.as_str() {
                "up" => self.select_group(-1, cx),
                "down" => self.select_group(1, cx),
                "enter" => {
                    if let Panel::Groups {
                        cursor: Some(id), ..
                    } = self.panel
                    {
                        self.choose_group(id, window, cx);
                    }
                }
                _ => unreachable!(),
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !self.editing()
            && let Some(hotkey) = shortcut_from_key(key)
        {
            let destination = self.history.borrow().entry_for_local_shortcut(hotkey, true);
            if let Ok(Some(id)) = destination {
                self.move_selection_to_group(id, window, cx);
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            let clip = self.history.borrow().clip_for_local_shortcut(hotkey);
            if let Ok(Some(id)) = clip {
                let group = self.history.borrow().group(id);
                if matches!(group, Ok(Some(_))) {
                    self.browse(id, window, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                let result = paste_shortcut(
                    &self.history,
                    &self.listener,
                    self.target,
                    id,
                    PasteDestination::Window,
                    self.settings
                        .borrow()
                        .update_order_on_paste
                        .then_some(ROOT_GROUP_ID),
                    &self.language.borrow(),
                );
                match result {
                    Ok(()) => {
                        if !self.settings.borrow().quick_paste.always_on_top {
                            self.dismiss(window, cx, false);
                        }
                    }
                    Err(error) => {
                        let message = self.language.borrow().shortcut_action_error(&error);
                        self.show_error(message, cx);
                    }
                }
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
        }
        let editing = self.editing();
        let cursor = self.selection.cursor;
        if editing {
            match (
                key.modifiers.control,
                key.modifiers.alt,
                key.modifiers.shift,
                key.key.as_str(),
            ) {
                (false, false, false, "escape") => self.close_panel(window, cx),
                (false, false, false, "enter") => self.submit_name(window, cx),
                _ => return,
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !key.modifiers.modified()
            && key.key.as_str() == "f7"
            && !self.selected_clip_ids().is_empty()
        {
            self.edit_group(GroupEdit::CreateWithSelection, window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !key.modifiers.modified()
            && key.key.as_str() == "backspace"
            && self.list_focus.is_focused(window)
            && let Some(group) = self.current_group.as_ref()
        {
            self.browse(group.parent_id, window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        // Original Ditto's fixed HOMELIST action: Home in the list returns to
        // the top of History. Like Back Group (Backspace) it is not configurable.
        if !key.modifiers.modified()
            && key.key.as_str() == "home"
            && self.list_focus.is_focused(window)
        {
            self.browse(ROOT_GROUP_ID, window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !key.modifiers.modified() && key.key.as_str() == "escape" {
            self.action_matcher.clear();
            if matches!(self.panel, Panel::Context { menu, .. } if menu != ContextMenu::Main) {
                if let Panel::Context { menu, .. } = &mut self.panel {
                    *menu = ContextMenu::Main;
                }
                cx.notify();
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            if !matches!(self.panel, Panel::Closed) {
                self.close_panel(window, cx);
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            if self.close_description(cx) {
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
        }
        if !key.modifiers.alt && !key.modifiers.platform {
            match (key.modifiers.control, key.modifiers.shift, key.key.as_str()) {
                (false, true, "f3") => {
                    let search = !self.input.read(cx).value().is_empty();
                    if search
                        && self.with_description(cx, |view, window, cx| view.find(true, window, cx))
                    {
                        cx.stop_propagation();
                        window.prevent_default();
                        return;
                    }
                }
                (true, false, "a")
                    if self.list_focus.is_focused(window)
                        || self.input.read(cx).value().is_empty() =>
                {
                    self.select_all(window, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, true, "up") => {
                    self.select(cursor.saturating_sub(1), false, true, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, true, "down") => {
                    self.select(
                        (cursor + 1).min(self.rows.len().saturating_sub(1)),
                        false,
                        true,
                        cx,
                    );
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, true, "home") => {
                    self.select(0, false, true, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, true, "end") => {
                    self.select(self.rows.len().saturating_sub(1), false, true, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, false, "menu") => {
                    self.open_context(self.selected_id(), point(px(24.), px(30.)), cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                _ => {}
            }
        }
        let typing_in_search = !self.list_focus.is_focused(window)
            && self.description.is_none()
            && !key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.platform
            && key.key.chars().count() == 1;
        if !typing_in_search
            && let Some(input) = action_input_from_key(key)
            && self.handle_action_input(input, None, window, cx)
        {
            cx.stop_propagation();
            window.prevent_default();
        }
    }

    fn editing(&self) -> bool {
        matches!(self.panel, Panel::Name { .. } | Panel::Properties { .. })
    }

    fn row_ids(&self) -> Vec<i64> {
        self.rows.iter().map(|row| row.id).collect()
    }

    fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value();
        let result = self.matching_rows(&query, u32::MAX);
        match result {
            Ok(rows) => {
                self.all_loaded = true;
                self.rows = rows.into_iter().map(HistoryRow::from).collect();
                self.selection.select_all(self.row_ids());
                window.focus(&self.list_focus, cx);
                cx.notify();
            }
            Err(error) => {
                let message = self.language.borrow().err_select_history(&error);
                self.show_error(message, cx);
            }
        }
    }

    fn select(&mut self, index: usize, control: bool, shift: bool, cx: &mut Context<Self>) {
        self.selection
            .update(&self.row_ids(), index, control, shift);
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn selected_id(&self) -> Option<i64> {
        self.rows
            .get(self.selection.cursor)
            .filter(|row| self.selection.contains(row.id))
            .map(|row| row.id)
    }

    fn selected_clip_ids(&self) -> Vec<i64> {
        self.rows
            .iter()
            .filter(|row| !row.is_group && self.selection.contains(row.id))
            .map(|row| row.id)
            .collect()
    }

    fn group_id(&self) -> i64 {
        self.current_group
            .as_ref()
            .map_or(ROOT_GROUP_ID, |group| group.id)
    }

    fn transfer_selection(
        &mut self,
        action: SelectionAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mode, destination, move_to_top) = action.behavior(&self.settings.borrow());
        let mut selected = self
            .rows
            .iter()
            .filter(|row| self.selection.contains(row.id));
        if let Some(row) = selected.next()
            && row.is_group
            && selected.next().is_none()
        {
            if matches!(action, SelectionAction::Paste(PasteMode::Normal)) {
                self.browse(row.id, window, cx);
            }
            return;
        }
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        let result = (|| -> Result<_> {
            let clips = {
                let history = self.history.borrow();
                ids.iter()
                    .map(|&id| history.formats(id))
                    .collect::<Result<Vec<_>, _>>()
                    .context("Could not read the selected clips")?
            };
            let formats = paste::prepare(clips, mode, &self.settings.borrow())?;
            anyhow::ensure!(
                !formats.is_empty(),
                "{}",
                self.language.borrow().err_no_data_for_paste_mode()
            );
            if destination == PasteDestination::Clipboard {
                self.listener.copy_clip(&formats)?;
                if !self.target.is_invalid() {
                    win32::focus_window(self.target);
                }
            } else {
                self.listener
                    .paste(self.target, &formats, &self.language.borrow())?;
            }
            Ok(formats)
        })();
        match result {
            Ok(formats) => {
                let mut history = self.history.borrow_mut();
                let updated = if move_to_top {
                    history.bump_pasted_clips_in_group(
                        &ids,
                        if self.starred_only {
                            ROOT_GROUP_ID
                        } else {
                            self.group_id()
                        },
                    )
                } else {
                    history.record_paste(&ids)
                };
                crate::stats::record_paste();
                if let Err(error) = updated {
                    eprintln!("Could not update pasted clips: {error}");
                }
                let settings = self.settings.borrow();
                if ids.len() > 1 && settings.save_multi_paste && settings.allows_clip(&formats) {
                    let description = preview::description(&formats);
                    let thumbnail = preview::thumbnail(&formats);
                    if let Err(error) =
                        history.save_combined_clip(&formats, &description, thumbnail.as_deref())
                    {
                        eprintln!("Could not save clipboard history: {error}");
                    }
                    if let Err(error) = prune_history(&mut history, &settings) {
                        eprintln!("Could not prune clipboard history: {error}");
                    }
                }
                let always_on_top = settings.quick_paste.always_on_top;
                drop(settings);
                drop(history);
                if always_on_top {
                    self.refresh(false, cx);
                } else {
                    self.dismiss(window, cx, false);
                }
            }
            Err(error) => self.show_error(format!("{error:#}"), cx),
        }
    }

    fn show_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.error = Some(message.into());
        cx.notify();
    }

    fn show_properties(&mut self, id: i64, move_to_group: bool, cx: &mut Context<Self>) {
        let result = self.history.borrow().entry_shortcut(id, move_to_group);
        match result {
            Ok(shortcut) => {
                self.panel = Panel::Properties {
                    id,
                    move_to_group,
                    hotkey: shortcut.map(|value| value.hotkey),
                    global: shortcut.is_some_and(|value| value.global),
                    recording: false,
                };
                self.error = None;
                cx.notify();
            }
            Err(error) => {
                let message = self.language.borrow().read_clip_shortcut_error(&error);
                self.show_error(message, cx);
            }
        }
    }

    fn record_clip_shortcut(
        &mut self,
        key: Hotkey,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Panel::Properties {
            hotkey, recording, ..
        } = &mut self.panel
            && *recording
            && self.shortcut_focus.is_focused(window)
        {
            *hotkey = Some(key);
            *recording = false;
            self.error = None;
            cx.notify();
            return true;
        }
        false
    }

    fn begin_clip_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Panel::Properties { recording, .. } = &mut self.panel {
            *recording = true;
            self.shortcut_focus.focus(window, cx);
            self.error = None;
            cx.notify();
        }
    }

    fn properties_key_down(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Panel::Properties {
            hotkey, recording, ..
        } = &mut self.panel
        else {
            return;
        };
        if *recording && self.shortcut_focus.is_focused(window) {
            match (key.key.as_str(), key.modifiers.modified()) {
                ("escape", false) => *recording = false,
                ("tab", false) => {
                    *recording = false;
                    cx.notify();
                    return;
                }
                ("backspace" | "delete", false) => {
                    *hotkey = None;
                    *recording = false;
                }
                _ => {
                    if let Some(hotkey) = shortcut_from_key(key) {
                        self.record_clip_shortcut(hotkey, window, cx);
                    }
                }
            }
            cx.notify();
        } else {
            match (key.key.as_str(), key.modifiers.modified()) {
                ("escape", false) => self.close_panel(window, cx),
                ("enter" | "space", false) if self.shortcut_focus.is_focused(window) => {
                    self.begin_clip_shortcut(window, cx)
                }
                _ => return,
            }
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn save_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Panel::Properties {
            id,
            move_to_group,
            hotkey,
            global,
            ..
        } = self.panel
        else {
            return;
        };
        let result = (|| {
            let lang = self.language.borrow();
            let mut history = self.history.borrow_mut();
            let mut previous = configured_hotkeys(&self.settings.borrow());
            add_entry_hotkeys(&history, &mut previous)?;
            let action = if move_to_group {
                ShortcutAction::MoveToGroup(id)
            } else {
                ShortcutAction::Clip(id)
            };
            let mut next = previous.clone();
            next.retain(|(_, previous)| *previous != action);
            if let Some(hotkey) = hotkey {
                anyhow::ensure!(
                    !next.iter().any(|&(key, _)| key == hotkey)
                        && history
                            .entry_for_local_shortcut(hotkey, move_to_group)?
                            .is_none_or(|other_id| other_id == id)
                        && history
                            .entry_for_local_shortcut(hotkey, !move_to_group)?
                            .is_none(),
                    "{}",
                    lang.shortcut_in_use(hotkey)
                );
                if global {
                    next.push((hotkey, action));
                }
            }
            self.listener.update_hotkeys(&next, &lang)?;
            let saved = history
                .set_entry_shortcut(
                    id,
                    hotkey.map(|hotkey| ClipShortcut { hotkey, global }),
                    move_to_group,
                )
                .map_err(anyhow::Error::from)
                .and_then(|saved| {
                    anyhow::ensure!(saved, "{}", lang.err_clip_not_found());
                    Ok(())
                });
            if saved.is_err() {
                self.listener.update_hotkeys(&previous, &lang)?;
            }
            saved
        })();
        match result {
            Ok(()) => self.close_panel(window, cx),
            Err(error) => self.show_error(format!("{error:#}"), cx),
        }
    }

    fn edit_clip(&mut self, new: bool, window: &Window, cx: &mut Context<Self>) {
        let drafts = if new {
            Vec::new()
        } else {
            let result = {
                let history = self.history.borrow();
                self.rows
                    .iter()
                    .filter(|row| !row.is_group && self.selection.contains(row.id))
                    .map(|row| {
                        let mut formats = history.formats(row.id)?;
                        let text = formats.remove(&Format::UnicodeText);
                        let rtf = formats.remove(&Format::Rtf);
                        let html = formats.remove(&Format::Html);
                        Ok(
                            (text.is_some() || rtf.is_some() || html.is_some()).then(|| Draft {
                                id: Some(row.id),
                                label: row.preview.chars().take(30).collect(),
                                text: text.map_or_else(String::new, |text| {
                                    String::from_utf8_lossy(&text).into_owned()
                                }),
                                rtf,
                                html,
                            }),
                        )
                    })
                    .collect::<Result<Vec<_>>>()
            };
            match result {
                Ok(drafts) => {
                    let drafts: Vec<_> = drafts.into_iter().flatten().collect();
                    if drafts.is_empty() {
                        let message = self.language.borrow().no_editable_text();
                        self.show_error(message, cx);
                        return;
                    }
                    drafts
                }
                Err(error) => {
                    let message = self.language.borrow().open_selected_clips_error(&error);
                    self.show_error(message, cx);
                    return;
                }
            }
        };
        self.close_description(cx);
        self.save_window_bounds(window);
        let parent = window.window_handle();
        let task = ClipEditor::open(
            self.history.clone(),
            (self.database_generation.clone(), self.loaded_generation),
            self.listener.clone(),
            self.events.clone(),
            self.group_id(),
            self.palette.get(),
            self.language.clone(),
            drafts,
            cx,
        );
        cx.spawn(async move |view, cx| match task.await {
            Ok((handle, _)) => {
                let _ = parent.update(cx, |_, window, _| window.remove_window());
                if let Ok(Some(hwnd)) = handle.update(cx, |_, window, _| native_window(window)) {
                    win32::focus_window(hwnd);
                }
            }
            Err(error) => {
                let _ = view.update(cx, |view, cx| {
                    let message = view.language.borrow().open_clip_editor_error(&error);
                    view.show_error(message, cx)
                });
            }
        })
        .detach();
    }

    fn description_content(
        &mut self,
        id: i64,
        cx: &mut Context<Self>,
    ) -> Option<preview::FullContent> {
        let row = self.rows.iter().find(|row| row.id == id && !row.is_group)?;
        let result = self
            .history
            .borrow()
            .formats(id)
            .map(|formats| preview::full_content(&formats, &row.preview));
        match result {
            Ok(content) => Some(content),
            Err(error) => {
                let message = self.language.borrow().read_clip_description_error(&error);
                self.show_error(message, cx);
                None
            }
        }
    }

    fn show_description(&mut self, id: i64, window: &Window, cx: &mut Context<Self>) {
        if self.opening_description {
            return;
        }
        let Some(content) = self.description_content(id, cx) else {
            return;
        };
        self.close_description(cx);
        let parent = window.window_handle();
        let view = cx.weak_entity();
        let navigate = Box::new(move |previous, cx: &mut App| {
            parent
                .update(cx, |_, _, cx| {
                    view.update(cx, |view, cx| view.next_description(previous, cx))
                        .ok()
                        .flatten()
                })
                .ok()
                .flatten()
        });
        let row_y = px(36. * (self.selection.cursor + 1) as f32)
            + self.scroll.offset().y
            + if self.current_group.is_some() {
                px(27.)
            } else {
                px(0.)
            };
        let anchor = window.bounds().origin
            + point(px(0.), row_y.clamp(px(0.), window.viewport_size().height));
        let query = self.literal_search(cx, false);
        self.opening_description = true;
        let task = DescriptionWindow::open(
            content,
            self.palette.get(),
            self.language.clone(),
            query,
            anchor,
            navigate,
            window,
            cx,
        );
        cx.spawn(async move |view, cx| match task.await {
            Ok((handle, description)) => {
                if view
                    .update(cx, |view, _| {
                        view.opening_description = false;
                        view.description = Some((handle, description.downgrade()));
                    })
                    .is_err()
                {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            }
            Err(error) => {
                let _ = view.update(cx, |view, cx| {
                    view.opening_description = false;
                    let message = view.language.borrow().open_description_window_error(&error);
                    view.show_error(message, cx);
                });
            }
        })
        .detach();
    }

    fn next_description(
        &mut self,
        previous: bool,
        cx: &mut Context<Self>,
    ) -> Option<preview::FullContent> {
        let selected: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.is_group && self.selection.contains(row.id))
            .map(|(index, _)| index)
            .collect();
        let cursor = self.selection.cursor;
        let index = if selected.len() > 1 {
            let offset = selected
                .iter()
                .position(|&index| index == cursor)
                .unwrap_or(0);
            let next = if previous {
                offset + selected.len() - 1
            } else {
                offset + 1
            };
            let index = selected[next % selected.len()];
            self.selection.cursor = index;
            self.scroll.scroll_to_item(index);
            cx.notify();
            index
        } else {
            let index = if previous {
                (0..cursor).rev().find(|&index| !self.rows[index].is_group)
            } else {
                (cursor + 1..self.rows.len()).find(|&index| !self.rows[index].is_group)
            }?;
            self.select(index, false, false, cx);
            index
        };
        self.description_content(self.rows[index].id, cx)
    }

    fn with_description(
        &mut self,
        cx: &mut App,
        f: impl FnOnce(&mut DescriptionWindow, &mut Window, &mut Context<DescriptionWindow>),
    ) -> bool {
        if let Some((handle, view)) = &self.description
            && handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| f(view, window, cx))
                })
                .is_ok_and(|result| result.is_ok())
        {
            true
        } else {
            self.description = None;
            false
        }
    }

    fn close_description(&mut self, cx: &mut App) -> bool {
        self.description.take().is_some_and(|(handle, _)| {
            handle
                .update(cx, |_, window, _| window.remove_window())
                .is_ok()
        })
    }

    fn browse(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.close_description(cx);
        let group = if id == ROOT_GROUP_ID {
            Ok(None)
        } else {
            self.history.borrow().group(id)
        };
        match group {
            Ok(None) if id != ROOT_GROUP_ID => {
                let message = self.language.borrow().err_group_not_found();
                self.show_error(message, cx);
            }
            Ok(group) => {
                self.current_group = group;
                self.starred_only = false;
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.close_panel(window, cx);
                self.refresh(true, cx);
            }
            Err(error) => {
                let message = self.language.borrow().err_open_group(&error);
                self.show_error(message, cx);
            }
        }
    }

    fn close_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.panel, Panel::Search) {
            self.error = None;
        }
        self.panel = Panel::Closed;
        window.focus(&self.input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    fn toggle_groups(&mut self, cx: &mut Context<Self>) {
        if matches!(&self.panel, Panel::Groups { moving, .. } if moving.is_empty()) {
            self.panel = Panel::Closed;
            cx.notify();
        } else {
            self.show_groups(Vec::new(), cx);
        }
    }

    fn show_groups(&mut self, moving: Vec<i64>, cx: &mut Context<Self>) {
        let result = self.history.borrow().list_groups();
        match result {
            Ok(groups) => {
                let current = self.group_id();
                let targets = group_targets(&groups, self.group_root_available(&moving));
                let cursor = targets
                    .iter()
                    .copied()
                    .find(|&id| id == current)
                    .or_else(|| targets.first().copied());
                self.panel = Panel::Groups {
                    moving,
                    groups,
                    cursor,
                };
                self.error = None;
                cx.notify();
            }
            Err(error) => {
                let message = self.language.borrow().err_list_groups(&error);
                self.show_error(message, cx);
            }
        }
    }

    fn group_root_available(&self, moving: &[i64]) -> bool {
        moving.is_empty()
            || self
                .rows
                .iter()
                .any(|row| moving.contains(&row.id) && row.parent_id != ROOT_GROUP_ID)
    }

    fn select_group(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Panel::Groups {
            moving,
            groups,
            cursor,
        } = &self.panel
        else {
            return;
        };
        let selected = next_group(
            &group_targets(groups, self.group_root_available(moving)),
            *cursor,
            delta,
        );
        if let Panel::Groups { cursor, .. } = &mut self.panel {
            *cursor = selected;
        }
        cx.notify();
    }

    fn order_scope(&self) -> i64 {
        if self.starred_only {
            ROOT_GROUP_ID
        } else {
            self.group_id()
        }
    }

    fn toggle_last_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.settings.borrow().last_toggled_group;
        if let Some(group) = &self.current_group {
            let mut settings = self.settings.borrow_mut();
            settings.last_toggled_group = Some(group.id);
            let result = settings.save(&self.settings_path);
            drop(settings);
            self.browse(ROOT_GROUP_ID, window, cx);
            if let Err(error) = result {
                let message = self.language.borrow().err_save_last_group(&error);
                self.show_error(message, cx);
            }
        } else if let Some(id) = last {
            self.browse(id, window, cx);
        }
    }

    fn choose_group(&mut self, target: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Panel::Groups { moving, .. } = &self.panel else {
            return;
        };
        if moving.is_empty() {
            self.browse(target, window, cx);
            return;
        }
        let ids = moving.clone();
        self.move_entries_to_group(&ids, target, window, cx);
    }

    fn move_selection_to_group(
        &mut self,
        target: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self.selected_clip_ids();
        if !ids.is_empty() {
            self.move_entries_to_group(&ids, target, window, cx);
        }
    }

    fn move_entries_to_group(
        &mut self,
        ids: &[i64],
        target: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self.history.borrow_mut().move_entries_to_group(ids, target);
        self.close_panel(window, cx);
        match result {
            Ok(true) => self.refresh(false, cx),
            Ok(false) => {
                let message = self.language.borrow().err_move_missing();
                self.show_error(message, cx);
            }
            Err(error) => {
                let message = self.language.borrow().err_move_clip(&error);
                self.show_error(message, cx);
            }
        }
    }

    fn edit_group(&mut self, edit: GroupEdit, window: &mut Window, cx: &mut Context<Self>) {
        let name = match edit {
            GroupEdit::Create | GroupEdit::CreateWithSelection => String::new(),
            GroupEdit::DragFileName => self.current_drag_file_name().unwrap_or_default(),
            GroupEdit::Rename(id) => {
                let result = self.history.borrow().group(id);
                match result {
                    Ok(Some(group)) => group.name,
                    Ok(None) => {
                        let message = self.language.borrow().err_group_not_found();
                        return self.show_error(message, cx);
                    }
                    Err(error) => {
                        let message = self.language.borrow().err_open_group(&error);
                        return self.show_error(message, cx);
                    }
                }
            }
            GroupEdit::QuickPasteText(id) => {
                let result = self.history.borrow().clip_search_metadata(id);
                match result {
                    Ok(Some((_, text))) => text.unwrap_or_default(),
                    Ok(None) => {
                        let message = self.language.borrow().err_clip_not_found();
                        return self.show_error(message, cx);
                    }
                    Err(error) => {
                        let message = self.language.borrow().err_read_quick_paste_text(&error);
                        return self.show_error(message, cx);
                    }
                }
            }
        };
        let placeholder = {
            let lang = self.language.borrow();
            match edit {
                GroupEdit::QuickPasteText(_) => lang.quick_paste_text(),
                GroupEdit::DragFileName => lang.drag_file_name_placeholder(),
                _ => lang.group_name_placeholder(),
            }
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(name)
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.panel = Panel::Name { edit, input };
        self.error = None;
        cx.notify();
    }

    fn submit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Panel::Name { edit, input } = &self.panel else {
            return;
        };
        let name = input.read(cx).value();
        let name = name.trim();
        if matches!(edit, GroupEdit::DragFileName) {
            let name = transfer::drag_file_name(name);
            self.drag_file_name = (!name.is_empty()).then(|| (name, Instant::now()));
            self.close_panel(window, cx);
            return;
        }
        if name.is_empty() && !matches!(edit, GroupEdit::QuickPasteText(_)) {
            let message = self.language.borrow().err_enter_group_name();
            self.show_error(message, cx);
            return;
        }
        let edit = *edit;
        if matches!(edit, GroupEdit::CreateWithSelection) {
            let result = self.history.borrow_mut().create_group_with_entries(
                name,
                self.group_id(),
                &self.selected_clip_ids(),
            );
            match result {
                Ok(id) => self.browse(id, window, cx),
                Err(error) => {
                    let message = self.language.borrow().err_save_group(&error);
                    self.show_error(message, cx);
                }
            }
            return;
        }
        let result = match edit {
            GroupEdit::Create => self
                .history
                .borrow_mut()
                .create_group(name, self.group_id())
                .map(|_| true),
            GroupEdit::CreateWithSelection | GroupEdit::DragFileName => unreachable!(),
            GroupEdit::Rename(id) => self.history.borrow_mut().rename_group(id, name),
            GroupEdit::QuickPasteText(id) => self
                .history
                .borrow()
                .set_quick_paste_text(id, name)
                .map(|_| true),
        };
        match result {
            Ok(true) => {
                if let GroupEdit::Rename(id) = edit
                    && let Some(group) = &mut self.current_group
                    && group.id == id
                {
                    group.name = name.into();
                }
                self.close_panel(window, cx);
                self.refresh(false, cx);
            }
            Ok(false) => {
                let message = self.language.borrow().err_group_not_found();
                self.show_error(message, cx);
            }
            Err(error) => {
                let message = {
                    let lang = self.language.borrow();
                    if matches!(edit, GroupEdit::QuickPasteText(_)) {
                        lang.err_save_quick_paste_text(&error)
                    } else {
                        lang.err_save_group(&error)
                    }
                };
                self.show_error(message, cx);
            }
        }
    }

    fn delete_group(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.history.borrow_mut().delete_group(id);
        self.close_panel(window, cx);
        match result {
            Ok(true) => {
                let forgotten = {
                    let mut settings = self.settings.borrow_mut();
                    if settings.last_toggled_group == Some(id) {
                        settings.last_toggled_group = None;
                        settings.save(&self.settings_path)
                    } else {
                        Ok(())
                    }
                };
                let shortcuts = update_hotkeys(
                    &self.listener,
                    &self.history.borrow(),
                    &self.settings.borrow(),
                    &self.language.borrow(),
                );
                let current = self.history.borrow().group(self.group_id());
                match current {
                    Ok(None) if self.current_group.is_some() => {
                        self.browse(ROOT_GROUP_ID, window, cx)
                    }
                    Ok(group) => {
                        self.current_group = group;
                        self.refresh(false, cx);
                    }
                    Err(error) => {
                        let message = self.language.borrow().err_read_current_group(&error);
                        self.show_error(message, cx);
                    }
                }
                if let Err(error) = shortcuts {
                    let message = self.language.borrow().shortcut_action_error(&error);
                    self.show_error(message, cx);
                } else if let Err(error) = forgotten {
                    let message = self.language.borrow().err_save_last_group(&error);
                    self.show_error(message, cx);
                }
            }
            Ok(false) => {
                let message = self.language.borrow().err_group_not_found();
                self.show_error(message, cx);
            }
            Err(error) => {
                let message = self.language.borrow().err_delete_group(&error);
                self.show_error(message, cx);
            }
        }
    }

    fn request_delete_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        self.close_panel(window, cx);
        window.focus(&self.list_focus, cx);
        if !self.settings.borrow().prompt_when_deleting_clips {
            self.change_entries(&ids, EntryChange::Delete, cx);
            return;
        }

        let lang = self.language.borrow().clone();
        let view = cx.weak_entity();
        let ids: Rc<[i64]> = ids.into();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let ids = ids.clone();
            alert
                .confirm()
                .centered()
                .width(px(268.))
                .title(lang.delete_selected_clips_prompt())
                .ok_text(lang.ok())
                .cancel_text(lang.cancel())
                .on_ok(move |_, _, cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.change_entries(&ids, EntryChange::Delete, cx);
                    });
                    true
                })
        });
    }

    fn change_entries(&mut self, ids: &[i64], action: EntryChange, cx: &mut Context<Self>) {
        let result = {
            let mut history = self.history.borrow_mut();
            match action {
                EntryChange::Delete => history.delete_clips(ids),
                EntryChange::RetentionProtection(protected) => {
                    history.set_retention_protection(ids, protected)
                }
                EntryChange::RemoveHotKey => history.remove_clip_shortcuts(ids),
                EntryChange::RemoveQuickPaste => history.remove_quick_paste_text(ids),
            }
        };
        match result {
            Ok(_) => {
                self.refresh(false, cx);
                if matches!(action, EntryChange::Delete | EntryChange::RemoveHotKey) {
                    let result = update_hotkeys(
                        &self.listener,
                        &self.history.borrow(),
                        &self.settings.borrow(),
                        &self.language.borrow(),
                    );
                    if let Err(error) = result {
                        let message = self.language.borrow().shortcut_action_error(&error);
                        self.show_error(message, cx);
                    }
                }
            }
            Err(error) => {
                let message = self.language.borrow().err_change_clip_entries(&error);
                self.show_error(message, cx);
            }
        }
    }

    fn menu_action(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        if let MenuAction::Context(next) = action {
            if let Panel::Context { menu, .. } = &mut self.panel {
                *menu = next;
                cx.notify();
            }
            return;
        }
        if !matches!(action, MenuAction::Delete(_) | MenuAction::DeleteEntries) {
            self.close_panel(window, cx);
        }
        match action {
            MenuAction::Activate(id) => self.browse(id, window, cx),
            MenuAction::Paste(mode) => {
                self.transfer_selection(SelectionAction::Paste(mode), window, cx)
            }
            MenuAction::CopySelection => self.transfer_selection(SelectionAction::Copy, window, cx),
            MenuAction::Context(_) => unreachable!(),
            MenuAction::Order(order) => self.reorder_selection(order, cx),
            MenuAction::Sticky(order) => self.change_selection_sticky(order, cx),
            MenuAction::Star(id) => {
                let result = self.history.borrow().toggle_starred(id);
                match result {
                    Ok(()) => self.refresh(false, cx),
                    Err(error) => {
                        let message = self.language.borrow().err_change_starred(&error);
                        self.show_error(message, cx)
                    }
                }
            }
            MenuAction::Move => {
                let ids = self.selected_clip_ids();
                if !ids.is_empty() {
                    self.show_groups(ids, cx);
                }
            }
            MenuAction::ShowGroups => self.toggle_groups(cx),
            MenuAction::ToggleLastGroup => self.toggle_last_group(window, cx),
            MenuAction::Edit(edit) => self.edit_group(edit, window, cx),
            MenuAction::Delete(id) => self.delete_group(id, window, cx),
            MenuAction::DeleteEntries => self.request_delete_entries(window, cx),
            MenuAction::ChangeEntries(action) => {
                self.change_entries(&self.selected_clip_ids(), action, cx);
            }
            MenuAction::NewClip => self.edit_clip(true, window, cx),
            MenuAction::EditClip => self.edit_clip(false, window, cx),
            MenuAction::Properties(id, move_to_group) => {
                self.show_properties(id, move_to_group, cx)
            }
            MenuAction::Description(id) => self.show_description(id, window, cx),
            MenuAction::ToggleCapture => {
                let _ = self.events.try_send(Event::ToggleCapture);
            }
            MenuAction::SaveCurrent => {
                let _ = self.events.try_send(Event::SaveCurrent);
            }
            MenuAction::SelectLeftCompare => self.select_left_compare(cx),
            MenuAction::CompareAgainstLeft => self.compare_against_left(cx),
            MenuAction::CompareSelected => self.compare_selected(cx),
            MenuAction::ImportClips => self.import_clips(window),
            MenuAction::Export(kind) => self.export_selection(kind, window),
            MenuAction::SetDragFileName => self.edit_group(GroupEdit::DragFileName, window, cx),
            MenuAction::Options => {
                let _ = self.events.try_send(Event::OpenOptions);
            }
            MenuAction::Quit => {
                let _ = self.events.try_send(Event::Quit);
            }
        }
    }

    fn select_left_compare(&mut self, cx: &mut Context<Self>) {
        if let Some(&id) = self.selected_clip_ids().first() {
            self.compare_left.set(Some(id));
        } else {
            let message = self.language.borrow().compare_needs_two_clips();
            self.show_error(message, cx);
        }
    }

    fn compare_against_left(&mut self, cx: &mut Context<Self>) {
        let right = self.selected_clip_ids().first().copied();
        match (self.compare_left.get(), right) {
            (Some(left), Some(right)) => self.compare(left, right, cx),
            (None, _) => {
                let message = self.language.borrow().compare_needs_left();
                self.show_error(message, cx);
            }
            (Some(_), None) => {
                let message = self.language.borrow().compare_needs_two_clips();
                self.show_error(message, cx);
            }
        }
    }

    fn compare_selected(&mut self, cx: &mut Context<Self>) {
        let ids = self.selected_clip_ids();
        if let [left, right, ..] = ids[..] {
            self.compare(left, right, cx);
        } else {
            let message = self.language.borrow().compare_needs_two_clips();
            self.show_error(message, cx);
        }
    }

    fn compare(&mut self, left: i64, right: i64, cx: &mut Context<Self>) {
        let diff_app = self.settings.borrow().diff_app.clone();
        let result = clip_transfer::compare_clips(&self.history.borrow(), left, right, &diff_app);
        let lang = self.language.borrow();
        let message = match result {
            Ok(()) => return,
            Err(CompareError::NoText) => lang.compare_needs_text(),
            Err(CompareError::NoApp) => lang.compare_no_app(),
            Err(CompareError::Failed(error)) => lang.err_compare(&format!("{error:#}")),
        };
        drop(lang);
        self.show_error(message, cx);
    }

    /// The name set with Set Drag File Name; original Ditto uses it for two
    /// minutes.
    fn current_drag_file_name(&self) -> Option<String> {
        self.drag_file_name
            .as_ref()
            .filter(|(_, set)| set.elapsed() < DRAG_FILE_NAME_LIFETIME)
            .map(|(name, _)| name.clone())
    }

    fn drag_moved(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((index, id, start)) = self.drag_start else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) || self.editing() {
            self.drag_start = None;
            return;
        }
        let distance = event.position - start;
        if distance.x.abs() < DRAG_THRESHOLD && distance.y.abs() < DRAG_THRESHOLD {
            return;
        }
        self.drag_start = None;
        if !self.selection.contains(id) {
            self.select(index, false, false, cx);
        }
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        if let Some(owner) = native_window(window) {
            let _ = self.events.try_send(Event::DragClips(DragClips {
                window: owner,
                ids,
                files_only: event.modifiers.control,
                file_name: self.current_drag_file_name(),
            }));
        }
    }

    /// Marks dropped clips as pasted, as original Ditto does, and brings the
    /// window back or closes it if the drag hid it.
    fn finish_drag(
        &mut self,
        ids: &[i64],
        outcome: DragOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if outcome.dropped {
            let move_to_top = self.settings.borrow().update_order_on_paste;
            let scope = if self.starred_only {
                ROOT_GROUP_ID
            } else {
                self.group_id()
            };
            let result = if move_to_top {
                self.history
                    .borrow_mut()
                    .bump_pasted_clips_in_group(ids, scope)
            } else {
                self.history.borrow_mut().record_paste(ids)
            };
            crate::stats::record_paste();
            if let Err(error) = result {
                eprintln!("Could not update dragged clips: {error}");
            }
        }
        if outcome.hidden && !self.settings.borrow().quick_paste.always_on_top {
            self.dismiss(window, cx, false);
            return;
        }
        if outcome.hidden
            && let Some(hwnd) = native_window(window)
        {
            win32::show_quick_paste(hwnd, None);
        }
        self.refresh(false, cx);
    }

    fn import_clips(&self, window: &Window) {
        if let Some(owner) = native_window(window) {
            let _ = self.events.try_send(Event::ImportClips(owner));
        }
    }

    fn export_selection(&self, kind: ClipExport, window: &Window) {
        let ids = self.selected_clip_ids();
        if !ids.is_empty()
            && let Some(owner) = native_window(window)
        {
            let _ = self.events.try_send(Event::ExportClips(owner, ids, kind));
        }
    }

    fn reorder_selection(&mut self, order: ClipOrder, cx: &mut Context<Self>) {
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        let result = self
            .history
            .borrow_mut()
            .reorder_clips(&ids, self.order_scope(), order);
        self.change_order(result, cx);
    }

    fn change_selection_sticky(&mut self, order: StickyOrder, cx: &mut Context<Self>) {
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        let result = self
            .history
            .borrow_mut()
            .change_sticky(&ids, self.order_scope(), order);
        match result {
            Ok(_) => self.refresh(false, cx),
            Err(error) => {
                let message = self.language.borrow().err_toggle_sticky(&error);
                self.show_error(message, cx);
            }
        }
    }

    fn change_order(&mut self, result: Result<(), impl std::fmt::Display>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => self.refresh(false, cx),
            Err(error) => {
                let message = self.language.borrow().err_change_clip_entries(&error);
                self.show_error(message, cx);
            }
        }
    }

    fn open_context(&mut self, id: Option<i64>, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.panel = Panel::Context {
            id,
            position,
            menu: ContextMenu::Main,
        };
        cx.notify();
    }

    fn search_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        let options = self.settings.borrow().search;
        let choices = [
            (
                lang.search_description(),
                options.description,
                SearchAction::Description,
            ),
            (
                lang.search_full_text(),
                options.full_text,
                SearchAction::FullText,
            ),
            (
                lang.search_quick_paste(),
                options.quick_paste,
                SearchAction::QuickPaste,
            ),
            (
                lang.search_contains(),
                options.mode == SearchMode::Contains,
                SearchAction::Mode(SearchMode::Contains),
            ),
            (
                lang.search_regex(),
                options.mode == SearchMode::Regex,
                SearchAction::Mode(SearchMode::Regex),
            ),
            (
                lang.search_wildcard(),
                options.mode == SearchMode::Wildcard,
                SearchAction::Mode(SearchMode::Wildcard),
            ),
            (
                lang.show_starred_clips(),
                self.starred_only,
                SearchAction::Starred,
            ),
        ];
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("dismiss-search-menu")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                    ),
            )
            .child(
                div()
                    .id("search-menu")
                    .absolute()
                    .right(px(32.))
                    .bottom(px(32.))
                    .w(px(218.))
                    .p_1()
                    .occlude()
                    .bg(rgb(theme.main_bg))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .shadow_md()
                    .children(choices.into_iter().enumerate().map(
                        |(index, (label, checked, action))| {
                            div()
                                .when(index == 3 || index == 6, |item| {
                                    item.mt_1()
                                        .pt_1()
                                        .border_t_1()
                                        .border_color(rgb(theme.border))
                                })
                                .child(
                                    button(theme, ("search-option", index), "")
                                        .w_full()
                                        .justify_start()
                                        .gap_1()
                                        .child(div().w(px(16.)).child(if checked {
                                            "✓"
                                        } else {
                                            ""
                                        }))
                                        .child(label)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.change_search(action, cx)
                                        })),
                                )
                        },
                    )),
            )
    }

    fn context_menu(
        &self,
        id: Option<i64>,
        position: Point<Pixels>,
        menu: ContextMenu,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        let row = id.and_then(|id| self.rows.iter().find(|row| row.id == id));
        let special = menu == ContextMenu::SpecialPaste;
        let mut actions = if special {
            std::iter::once((
                format!("‹ {}", lang.special_paste()),
                MenuAction::Context(ContextMenu::Main),
            ))
            .chain(
                PasteMode::SPECIAL
                    .iter()
                    .map(|&(_, mode)| (lang.special_paste_label(mode), MenuAction::Paste(mode))),
            )
            .collect()
        } else if menu == ContextMenu::QuickProperties {
            vec![
                (
                    format!("‹ {}", lang.quick_properties()),
                    MenuAction::Context(ContextMenu::Main),
                ),
                (
                    lang.never_auto_delete(),
                    MenuAction::ChangeEntries(EntryChange::RetentionProtection(true)),
                ),
                (
                    lang.auto_delete(),
                    MenuAction::ChangeEntries(EntryChange::RetentionProtection(false)),
                ),
                (
                    lang.remove_hot_key(),
                    MenuAction::ChangeEntries(EntryChange::RemoveHotKey),
                ),
                (
                    lang.remove_quick_paste(),
                    MenuAction::ChangeEntries(EntryChange::RemoveQuickPaste),
                ),
            ]
        } else if menu == ContextMenu::ClipOrder {
            let mut actions = vec![(
                format!("‹ {}", lang.clip_order()),
                MenuAction::Context(ContextMenu::Main),
            )];
            actions.extend(
                [
                    ClipOrder::Top,
                    ClipOrder::Up,
                    ClipOrder::Down,
                    ClipOrder::Bottom,
                ]
                .map(|order| (lang.move_clip_order(order), MenuAction::Order(order))),
            );
            actions.extend([
                (lang.make_top_sticky(), MenuAction::Sticky(StickyOrder::Top)),
                (
                    lang.make_bottom_sticky(),
                    MenuAction::Sticky(StickyOrder::Bottom),
                ),
                (
                    lang.replace_top_sticky(),
                    MenuAction::Sticky(StickyOrder::ReplaceTop),
                ),
                (
                    lang.remove_sticky(),
                    MenuAction::Sticky(StickyOrder::Remove),
                ),
            ]);
            actions
        } else if menu == ContextMenu::Compare {
            vec![
                (
                    format!("‹ {}", lang.compare_menu()),
                    MenuAction::Context(ContextMenu::Main),
                ),
                (lang.compare_select_left(), MenuAction::SelectLeftCompare),
                (lang.compare_against_left(), MenuAction::CompareAgainstLeft),
                (lang.compare_selected(), MenuAction::CompareSelected),
            ]
        } else if menu == ContextMenu::ImportExport {
            vec![
                (
                    format!("‹ {}", lang.import_export_menu()),
                    MenuAction::Context(ContextMenu::Main),
                ),
                (lang.import_clips(), MenuAction::ImportClips),
                (lang.export_clips(), MenuAction::Export(ClipExport::Clips)),
                (
                    lang.export_clips_to_text(),
                    MenuAction::Export(ClipExport::Text),
                ),
                (
                    lang.export_clips_to_image(),
                    MenuAction::Export(ClipExport::Image),
                ),
                (lang.set_drag_file_name(), MenuAction::SetDragFileName),
            ]
        } else if let Some(row) = row.filter(|row| row.is_group) {
            let id = row.id;
            let mut actions = vec![
                (lang.open_group(), MenuAction::Activate(id)),
                (lang.rename_group(), MenuAction::Edit(GroupEdit::Rename(id))),
                (lang.delete_group(), MenuAction::Delete(id)),
                (lang.group_shortcut(), MenuAction::Properties(id, false)),
                (
                    lang.move_to_group_shortcut(),
                    MenuAction::Properties(id, true),
                ),
                (lang.new_clip(), MenuAction::NewClip),
            ];
            if !self.selected_clip_ids().is_empty() {
                actions.push((lang.move_to_group(), MenuAction::Move));
            }
            actions
        } else if let Some(row) = row {
            let id = row.id;
            let starred = self
                .history
                .borrow()
                .clip_search_metadata(id)
                .ok()
                .flatten()
                .is_some_and(|(starred, _)| starred);
            vec![
                (lang.paste(), MenuAction::Paste(PasteMode::Normal)),
                (lang.copy_selection(), MenuAction::CopySelection),
                (lang.view_full_description(), MenuAction::Description(id)),
                (
                    format!("{}  ›", lang.special_paste()),
                    MenuAction::Context(ContextMenu::SpecialPaste),
                ),
                (
                    format!("{}  ›", lang.compare_menu()),
                    MenuAction::Context(ContextMenu::Compare),
                ),
                (lang.delete_entry(), MenuAction::DeleteEntries),
                (
                    format!("{}  ›", lang.clip_order()),
                    MenuAction::Context(ContextMenu::ClipOrder),
                ),
                (
                    if starred {
                        lang.unstar_clip()
                    } else {
                        lang.star_clip()
                    },
                    MenuAction::Star(id),
                ),
                (
                    lang.quick_paste_text_menu(),
                    MenuAction::Edit(GroupEdit::QuickPasteText(id)),
                ),
                (lang.move_to_group(), MenuAction::Move),
                (lang.new_group_menu(), MenuAction::Edit(GroupEdit::Create)),
                (
                    lang.new_group_selection(),
                    MenuAction::Edit(GroupEdit::CreateWithSelection),
                ),
                (lang.edit_clip(), MenuAction::EditClip),
                (
                    lang.clip_properties_menu(),
                    MenuAction::Properties(id, false),
                ),
                (
                    format!("{}  ›", lang.quick_properties()),
                    MenuAction::Context(ContextMenu::QuickProperties),
                ),
                (lang.new_clip(), MenuAction::NewClip),
                (
                    format!("{}  ›", lang.import_export_menu()),
                    MenuAction::Context(ContextMenu::ImportExport),
                ),
            ]
        } else {
            vec![
                (lang.new_clip(), MenuAction::NewClip),
                (lang.import_clips(), MenuAction::ImportClips),
            ]
        };
        if menu == ContextMenu::Main {
            actions.extend([
                (lang.groups(), MenuAction::ShowGroups),
                (lang.toggle_last_group(), MenuAction::ToggleLastGroup),
                (
                    lang.clipboard_connection(self.settings.borrow().capture.connected),
                    MenuAction::ToggleCapture,
                ),
                (lang.save_current_clipboard(), MenuAction::SaveCurrent),
                (lang.tray_options().replace('&', ""), MenuAction::Options),
                (lang.tray_quit().replace('&', ""), MenuAction::Quit),
            ]);
        }
        let width = px(if menu == ContextMenu::Main {
            205.
        } else {
            237.
        });
        let height = px(24. * actions.len() as f32 + 2.).min(viewport.height - px(6.));
        Some(
            div()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .id("dismiss-context")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                        ),
                )
                .child(
                    div()
                        .id(match menu {
                            ContextMenu::SpecialPaste => "special-paste-menu",
                            ContextMenu::QuickProperties => "quick-properties-menu",
                            ContextMenu::ClipOrder => "clip-order-menu",
                            ContextMenu::Compare => "compare-menu",
                            ContextMenu::ImportExport => "import-export-menu",
                            ContextMenu::Main => "context-menu",
                        })
                        .absolute()
                        .left(position.x.min(viewport.width - width - px(26.)).max(px(0.)))
                        .top(
                            position
                                .y
                                .min(viewport.height - height - px(2.))
                                .max(px(0.)),
                        )
                        .w(width)
                        .max_h(height)
                        .overflow_y_scroll()
                        .bg(rgb(theme.main_bg))
                        .border_1()
                        .border_color(rgb(theme.border))
                        .shadow_sm()
                        .occlude()
                        .children(actions.into_iter().enumerate().map(
                            |(index, (label, action))| {
                                button(theme, ("context-action", index), label)
                                    .w_full()
                                    .justify_start()
                                    .rounded_none()
                                    .when(
                                        special && matches!(index, 2 | 11 | 15 | 17 | 18 | 21),
                                        |button| {
                                            button.border_t_1().border_color(rgb(theme.border))
                                        },
                                    )
                                    .when_some(
                                        menu_action_shortcut(
                                            action,
                                            &self.settings.borrow().quick_paste_bindings,
                                        ),
                                        |button, shortcut| button.justify_between().child(shortcut),
                                    )
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.menu_action(action, window, cx)
                                    }))
                            },
                        )),
                ),
        )
    }

    fn group_tree(
        &self,
        moving: &[i64],
        groups: &[Group],
        cursor: Option<i64>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        let root_available = self.group_root_available(moving);
        div()
            .id("group-tree")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom(px(33.))
            .flex()
            .flex_col()
            .bg(rgb(theme.group_bg))
            .text_color(rgb(theme.group_text))
            .border_1()
            .border_color(rgb(theme.border))
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(px(30.))
                    .flex_shrink_0()
                    .bg(rgb(theme.group_bg))
                    .border_b_1()
                    .border_color(rgb(theme.border))
                    .child(div().flex_1().font_weight(FontWeight::BOLD).child(
                        if !moving.is_empty() {
                            lang.move_to_group()
                        } else {
                            lang.groups()
                        },
                    ))
                    .when(moving.is_empty(), |header| {
                        header.child(button(theme, "tree-new", lang.new_group_button()).on_click(
                            cx.listener(|view, _, window, cx| {
                                view.edit_group(GroupEdit::Create, window, cx);
                            }),
                        ))
                    })
                    .child(
                        button(theme, "tree-close", "×").on_click(
                            cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                        ),
                    ),
            )
            .child(
                div()
                    .id("group-tree-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_1()
                    .when(root_available, |list| {
                        list.child(
                            button(theme, "tree-root", lang.no_group_root())
                                .w_full()
                                .justify_start()
                                .when(cursor == Some(ROOT_GROUP_ID), |row| {
                                    row.bg(rgb(theme.selected_bg))
                                        .text_color(rgb(theme.selected_text))
                                })
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.choose_group(ROOT_GROUP_ID, window, cx)
                                })),
                        )
                    })
                    .when(!root_available && groups.is_empty(), |list| {
                        list.child(div().p_2().child(lang.no_groups_yet()))
                    })
                    .children(tree_rows(groups).into_iter().map(|(group, depth)| {
                        let id = group.id;
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl(px((depth.min(8) * 10) as f32))
                            .when(cursor == Some(id), |row| {
                                row.bg(rgb(theme.selected_bg))
                                    .text_color(rgb(theme.selected_text))
                            })
                            .child(
                                button(theme, ("tree-group", id as u64), "")
                                    .flex_1()
                                    .min_w_0()
                                    .justify_start()
                                    .gap_1()
                                    .child(folder_icon())
                                    .child(div().min_w_0().truncate().child(group.name.clone()))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.choose_group(id, window, cx)
                                    })),
                            )
                            .when(moving.is_empty(), |row| {
                                row.child(
                                    button(theme, ("tree-rename", id as u64), lang.rename())
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.edit_group(GroupEdit::Rename(id), window, cx)
                                        })),
                                )
                                .child(
                                    button(theme, ("tree-delete", id as u64), lang.delete())
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.delete_group(id, window, cx)
                                        })),
                                )
                            })
                    })),
            )
    }

    fn properties_bar(
        &self,
        group: bool,
        move_to_group: bool,
        hotkey: Option<Hotkey>,
        global: bool,
        recording: bool,
        cx: &Context<Self>,
    ) -> Div {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .bg(rgb(theme.main_bg))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(div().font_weight(FontWeight::BOLD).child(if group {
                lang.group_properties()
            } else {
                lang.clip_properties()
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .gap_y_1()
                    .child(if move_to_group {
                        lang.move_to_group_shortcut()
                    } else if group {
                        lang.group_shortcut()
                    } else {
                        lang.clip_shortcut()
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .max_w_full()
                            .child(
                                shortcut_field(
                                    "clip-shortcut",
                                    &self.shortcut_focus,
                                    hotkey,
                                    recording,
                                    &lang,
                                )
                                .w_auto()
                                .min_w(px(106.))
                                .on_click(cx.listener(
                                    |view, _, window, cx| view.begin_clip_shortcut(window, cx),
                                )),
                            )
                            .child(
                                Checkbox::new("clip-shortcut-global")
                                    .small()
                                    .label(lang.global_clip_shortcut())
                                    .checked(global)
                                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                                        if let Panel::Properties {
                                            global, recording, ..
                                        } = &mut view.panel
                                        {
                                            *global = *checked;
                                            *recording = false;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
            )
            .child(div().text_size(px(12.)).child(lang.shortcut_hint()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button(theme, "save-properties", lang.ok()).on_click(
                        cx.listener(|view, _, window, cx| view.save_properties(window, cx)),
                    ))
                    .child(
                        button(theme, "cancel-properties", lang.cancel()).on_click(
                            cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                        ),
                    ),
            )
    }

    fn name_bar(
        &self,
        input: &Entity<InputState>,
        edit: GroupEdit,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        div()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .bg(rgb(theme.main_bg))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(input)
                        .w_full()
                        .h(px(25.))
                        .bg(rgb(theme.search_bg))
                        .text_color(rgb(theme.search_text))
                        .rounded_none()
                        .appearance(false),
                ),
            )
            .child(
                button(
                    theme,
                    "submit-group-name",
                    match edit {
                        GroupEdit::Create | GroupEdit::CreateWithSelection => lang.create(),
                        GroupEdit::Rename(_) => lang.rename(),
                        GroupEdit::QuickPasteText(_) => lang.editor_save(),
                        GroupEdit::DragFileName => lang.ok(),
                    },
                )
                .on_click(cx.listener(|view, _, window, cx| view.submit_name(window, cx))),
            )
            .child(
                button(theme, "cancel-group-name", lang.cancel())
                    .on_click(cx.listener(|view, _, window, cx| view.close_panel(window, cx))),
            )
    }
}

pub(crate) fn button(
    theme: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .h(px(24.))
        .px_2()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .rounded_sm()
        .hover(move |style| {
            style
                .bg(rgb(theme.selected_bg))
                .text_color(rgb(theme.selected_text))
        })
        .child(label.into())
}

fn folder_icon() -> Svg {
    svg()
        .path(FOLDER_ASSET)
        .size(px(15.))
        .flex_shrink_0()
        .text_color(rgb(0x826322))
}

pub(crate) fn tree_rows(groups: &[Group]) -> Vec<(&Group, usize)> {
    let mut children: BTreeMap<i64, Vec<&Group>> = BTreeMap::new();
    for group in groups {
        children.entry(group.parent_id).or_default().push(group);
    }
    let mut stack = Vec::new();
    let mut rows = Vec::with_capacity(groups.len());
    if let Some(roots) = children.remove(&ROOT_GROUP_ID) {
        stack.extend(roots.into_iter().rev().map(|root| (root, 1)));
    }
    while let Some((group, depth)) = stack.pop() {
        rows.push((group, depth));
        if let Some(nested) = children.remove(&group.id) {
            stack.extend(nested.into_iter().rev().map(|child| (child, depth + 1)));
        }
    }
    rows
}

fn group_targets(groups: &[Group], root_available: bool) -> Vec<i64> {
    root_available
        .then_some(ROOT_GROUP_ID)
        .into_iter()
        .chain(tree_rows(groups).into_iter().map(|(group, _)| group.id))
        .collect()
}

fn next_group(targets: &[i64], current: Option<i64>, delta: isize) -> Option<i64> {
    let index = current
        .and_then(|id| targets.iter().position(|&target| target == id))
        .unwrap_or(0);
    targets
        .get(
            index
                .saturating_add_signed(delta)
                .min(targets.len().saturating_sub(1)),
        )
        .copied()
}

fn quick_paste_number(index: usize) -> Option<usize> {
    (index < 10).then(|| (index + 1) % 10)
}

pub(crate) fn search_ranges(text: &str, lowercase_query: &str) -> Vec<std::ops::Range<usize>> {
    if lowercase_query.is_empty() {
        return Vec::new();
    }
    let mut offsets = Vec::new();
    for (i, ch) in text.char_indices() {
        offsets.extend(std::iter::repeat_n(
            i..i + ch.len_utf8(),
            ch.to_lowercase().map(char::len_utf8).sum(),
        ));
    }
    let lower = text.to_lowercase();
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for (start, _) in lower.match_indices(lowercase_query) {
        let range = offsets[start].start..offsets[start + lowercase_query.len() - 1].end;
        if let Some(previous) = ranges.last_mut()
            && range.start < previous.end
        {
            previous.end = range.end.max(previous.end);
        } else {
            ranges.push(range);
        }
    }
    ranges
}

impl Render for QuickPaste {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.palette.get();
        let lang = self.language.borrow().clone();
        let raw_query = self.input.read(cx).value();
        let has_query = !raw_query.trim().is_empty();
        let query = self.literal_search(cx, true);
        let search_focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let active = window.is_window_active()
            && !matches!(self.panel, Panel::Groups { .. } | Panel::Name { .. });
        let caption_width = px(theme.caption_size.clamp(10, 80) as f32);
        let caption_font = theme.caption_font_size.clamp(8, 64) as f32;
        let connected = self.settings.borrow().capture.connected;
        let (caption_left, caption_right) = if connected {
            (theme.caption_left, theme.caption_right)
        } else {
            (
                theme.caption_left_disconnected,
                theme.caption_right_disconnected,
            )
        };
        let caption_top = rgb(caption_right);
        let close_color =
            if 0.299 * caption_top.r + 0.587 * caption_top.g + 0.114 * caption_top.b > 0.5 {
                rgb(0x333333)
            } else {
                rgb(0xf0f0f0)
            };
        let history = div()
            .id("clipboard-history")
            .track_focus(&self.list_focus)
            .flex_1()
            .min_h_0()
            .bg(rgb(theme.odd_bg))
            .text_color(rgb(theme.odd_text))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    if !view.editing() {
                        view.open_context(None, event.position, cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, window, cx| {
                view.drag_moved(event, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _: &MouseUpEvent, _, _| view.drag_start = None),
            )
            .when(self.rows.is_empty(), |list| {
                list.child(div().p_2().child(if has_query {
                    lang.no_search_results(&raw_query)
                } else if self.starred_only {
                    lang.no_starred_clips()
                } else if self.current_group.is_some() {
                    lang.empty_group()
                } else {
                    lang.empty_history()
                }))
            })
            .children(self.rows.iter().enumerate().map(|(index, clip)| {
                let id = clip.id;
                let (background, foreground) =
                    theme.row(index, self.selection.contains(id), active);
                let whitespace_label = lang.whitespace_label();
                let preview = if clip.preview.trim().is_empty() {
                    whitespace_label.as_str()
                } else {
                    &clip.preview
                };
                div()
                    .id(("clip", id as u64))
                    .flex()
                    .h(px(36.))
                    .bg(rgb(background))
                    .text_color(rgb(foreground))
                    .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                        if !view.editing() {
                            window.focus(&view.list_focus, cx);
                            let mods = event.modifiers();
                            let mouse_mods = HotkeyModifiers {
                                ctrl: mods.control,
                                alt: mods.alt,
                                shift: mods.shift,
                                win: false,
                            };
                            if event.click_count() == 2 {
                                if !view.selection.contains(id) {
                                    view.select(index, false, false, cx);
                                }
                                let input = ActionInput::Mouse {
                                    modifiers: mouse_mods,
                                    button: MouseAction::DoubleClick,
                                };
                                view.handle_action_input(input, Some(event.position()), window, cx);
                            } else {
                                view.select(index, mods.control, mods.shift, cx);
                                let input = ActionInput::Mouse {
                                    modifiers: mouse_mods,
                                    button: MouseAction::Click,
                                };
                                view.handle_action_input(input, Some(event.position()), window, cx);
                            }
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &MouseDownEvent, _, _| {
                            view.drag_start =
                                (!view.editing()).then_some((index, id, event.position));
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                            if !view.editing() {
                                window.focus(&view.list_focus, cx);
                                if !view.selection.contains(id) {
                                    view.select(index, false, false, cx);
                                }
                                let input = ActionInput::Mouse {
                                    modifiers: HotkeyModifiers {
                                        ctrl: event.modifiers.control,
                                        alt: event.modifiers.alt,
                                        shift: event.modifiers.shift,
                                        win: false,
                                    },
                                    button: MouseAction::RightClick,
                                };
                                view.handle_action_input(input, Some(event.position), window, cx);
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                            if !view.editing() {
                                window.focus(&view.list_focus, cx);
                                if !view.selection.contains(id) {
                                    view.select(index, false, false, cx);
                                }
                                let input = ActionInput::Mouse {
                                    modifiers: HotkeyModifiers {
                                        ctrl: event.modifiers.control,
                                        alt: event.modifiers.alt,
                                        shift: event.modifiers.shift,
                                        win: false,
                                    },
                                    button: MouseAction::MiddleClick,
                                };
                                view.handle_action_input(input, Some(event.position), window, cx);
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .when(clip.is_sticky, |row| {
                        row.border_l_2().border_color(rgb(0x2563eb))
                    })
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
                                .border_color(rgb(QUICK_PASTE_INDEX))
                                .text_size(px(8.))
                                .line_height(px(9.))
                                .text_color(rgb(QUICK_PASTE_INDEX))
                                .child(number.to_string()),
                        )
                    })
                    .when(clip.retention_protected, |row| {
                        row.child(
                            img(self.protected_icon.clone())
                                .ml(px(2.))
                                .size(px(16.))
                                .self_center()
                                .flex_shrink_0(),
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
                    .when(clip.is_group, |row| {
                        row.items_center().child(div().pl_1().child(folder_icon()))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .pt(px(1.))
                            .px(px(5.))
                            .when(clip.is_group, |name| name.font_weight(FontWeight::BOLD))
                            .line_clamp(2)
                            .child(StyledText::new(preview.to_owned()).with_highlights(
                                search_ranges(preview, &query).into_iter().map(|range| {
                                    (
                                        range,
                                        HighlightStyle {
                                            color: Some(rgb(theme.search_highlight).into()),
                                            ..Default::default()
                                        },
                                    )
                                }),
                            )),
                    )
                    .when(clip.is_sticky, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .self_center()
                                .px_1()
                                .text_size(px(10.))
                                .text_color(rgb(0x2563eb))
                                .child(lang.pin_badge()),
                        )
                    })
            }));
        let body = div()
            .relative()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .when_some(self.current_group.as_ref(), |body, group| {
                let parent = group.parent_id;
                body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .h(px(27.))
                        .flex_shrink_0()
                        .bg(rgb(theme.group_bg))
                        .text_color(rgb(theme.group_text))
                        .border_b_1()
                        .border_color(rgb(theme.border))
                        .child(button(theme, "group-back", lang.back_button()).on_click(
                            cx.listener(move |view, _, window, cx| view.browse(parent, window, cx)),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::BOLD)
                                .child(group.name.clone()),
                        ),
                )
            })
            .children(match &self.panel {
                Panel::Name { edit, input } => {
                    Some(self.name_bar(input, *edit, cx).into_any_element())
                }
                Panel::Properties {
                    id,
                    move_to_group,
                    hotkey,
                    global,
                    recording,
                    ..
                } => Some(
                    self.properties_bar(self.rows.iter().any(|row| row.id == *id && row.is_group), *move_to_group, *hotkey, *global, *recording, cx)
                        .into_any_element(),
                ),
                _ => None,
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(history)
                    .child(Scrollbar::vertical(&self.scroll).styles(|styles| {
                        styles
                            .track(|style| style.bg(rgb(theme.scrollbar_track).into()))
                            .thumb(|style| style.bg(rgb(theme.scrollbar_thumb)))
                            .thumb_hover(|style| style.bg(rgb(theme.scrollbar_hover)))
                            .thumb_active(|style| style.bg(rgb(theme.scrollbar_hover)))
                    })),
            )
            .when_some(self.error.clone(), |body, message| {
                body.child(div().px_2().text_color(rgb(0xb91c1c)).child(message))
            })
            .child(
                div()
                    .h(px(33.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_2()
                    .pr(px(34.))
                    .child(
                        button(theme, "toggle-groups", lang.groups())
                            .border_1()
                            .border_color(rgb(theme.border))
                            .when(
                                matches!(&self.panel, Panel::Groups { moving, .. } if moving.is_empty()),
                                |button| {
                                    button
                                        .bg(rgb(theme.selected_bg))
                                        .text_color(rgb(theme.selected_text))
                                },
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                if !view.editing() {
                                    view.toggle_groups(cx);
                                }
                            })),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.input)
                                .w_full()
                                .h(px(25.))
                                .bg(rgb(theme.search_bg))
                                .text_color(rgb(theme.search_text))
                                .when(search_focused, |input| {
                                    input.border_1().border_color(rgb(theme.search_border))
                                })
                                .rounded_none()
                                .appearance(false)
                                .cleanable(true),
                        ),
                    )
                    .child(
                        button(theme, "search-options", "▾")
                            .aria_label(lang.search_options())
                            .border_1()
                            .border_color(rgb(theme.border))
                            .when(
                                matches!(self.panel, Panel::Search) || self.starred_only,
                                |button| {
                                    button
                                        .bg(rgb(theme.selected_bg))
                                        .text_color(rgb(theme.selected_text))
                                },
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                if matches!(view.panel, Panel::Search) {
                                    view.close_panel(window, cx);
                                } else if !view.editing() {
                                    view.panel = Panel::Search;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .when(matches!(self.panel, Panel::Search), |body| {
                body.child(self.search_menu(cx))
            })
            .children(match &self.panel {
                Panel::Context { id, position, menu } => {
                    self.context_menu(*id, *position, *menu, window.viewport_size(), cx)
                }
                _ => None,
            })
            .children(match &self.panel {
                Panel::Groups { moving, groups, cursor } => Some(self.group_tree(moving, groups, *cursor, cx)),
                _ => None,
            });
        div()
            .size_full()
            .flex()
            .font_family("Segoe UI")
            .text_size(px(13.))
            .line_height(px(16.))
            .text_color(rgb(theme.odd_text))
            .bg(rgb(theme.main_bg))
            .border_1()
            .border_color(rgb(if connected {
                theme.border
            } else {
                theme.border_disconnected
            }))
            .child(body)
            .child(
                div()
                    .w(caption_width)
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(rgb(caption_right), 0.),
                        linear_color_stop(rgb(caption_left), 1.),
                    ))
                    .child(
                        div()
                            .id("close-quick-paste")
                            .w_full()
                            .h(caption_width)
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(caption_top)
                            .text_color(close_color)
                            .text_size(px(caption_font))
                            .hover(move |style| {
                                style
                                    .bg(rgb(theme.selected_bg))
                                    .text_color(rgb(theme.selected_text))
                            })
                            .on_click(
                                cx.listener(|view, _, window, cx| view.dismiss(window, cx, true)),
                            )
                            .child("×"),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex_1()
                            .flex()
                            .justify_center()
                            .pt(px(10.))
                            .window_control_area(WindowControlArea::Drag)
                            .child(
                                svg()
                                    .path(CAPTION_ASSET)
                                    .w(px(caption_font * 17. / 19.))
                                    .h(px(caption_font * 41. / 19.))
                                    .text_color(rgb(theme.caption_text)),
                            ),
                    ),
            )
    }
}

fn paste_mode_for_action(action: QuickPasteAction) -> Option<PasteMode> {
    use TextTransform::*;
    Some(match action {
        QuickPasteAction::PasteSelected => PasteMode::Normal,
        QuickPasteAction::PasteSelectedPlainText => PasteMode::Text(Plain),
        QuickPasteAction::PasteDontMoveClip => PasteMode::KeepOrder,
        QuickPasteAction::PasteUpperCase => PasteMode::Text(Upper),
        QuickPasteAction::PasteLowerCase => PasteMode::Text(Lower),
        QuickPasteAction::PasteCapitalize => PasteMode::Text(Capitalize),
        QuickPasteAction::PasteSentenceCase => PasteMode::Text(Sentence),
        QuickPasteAction::PasteRemoveLineFeeds => PasteMode::Text(RemoveLineFeeds),
        QuickPasteAction::PasteAddOneLineFeed => PasteMode::Text(AddLineFeeds(1)),
        QuickPasteAction::PasteAddTwoLineFeeds => PasteMode::Text(AddLineFeeds(2)),
        QuickPasteAction::PasteTypoglycemia => PasteMode::Text(Typoglycemia),
        QuickPasteAction::PasteAddCurrentTime => PasteMode::Text(CurrentTime),
        QuickPasteAction::PasteTrimWhiteSpace => PasteMode::Text(Trim),
        QuickPasteAction::Slugify => PasteMode::Text(Slugify),
        QuickPasteAction::InvertCase => PasteMode::Text(Invert),
        QuickPasteAction::PasteCamelCase => PasteMode::Text(Camel),
        QuickPasteAction::PasteMultiImageHorizontal => PasteMode::Images { horizontal: true },
        QuickPasteAction::PasteMultiImageVertical => PasteMode::Images { horizontal: false },
        QuickPasteAction::AsciiTextOnly => PasteMode::Text(Ascii),
        QuickPasteAction::GenerateGuid => PasteMode::Guid,
        QuickPasteAction::PastePosixifyPaths => PasteMode::Text(Posixify),
        QuickPasteAction::PasteAsImage => PasteMode::AsImage,
        _ => return None,
    })
}

fn quick_paste_action_for_menu(action: MenuAction) -> Option<QuickPasteAction> {
    use TextTransform::*;
    Some(match action {
        MenuAction::Paste(PasteMode::Normal) => QuickPasteAction::PasteSelected,
        MenuAction::Paste(PasteMode::Text(Plain)) => QuickPasteAction::PasteSelectedPlainText,
        MenuAction::Paste(PasteMode::KeepOrder) => QuickPasteAction::PasteDontMoveClip,
        MenuAction::Paste(PasteMode::Text(Upper)) => QuickPasteAction::PasteUpperCase,
        MenuAction::Paste(PasteMode::Text(Lower)) => QuickPasteAction::PasteLowerCase,
        MenuAction::Paste(PasteMode::Text(Capitalize)) => QuickPasteAction::PasteCapitalize,
        MenuAction::Paste(PasteMode::Text(Sentence)) => QuickPasteAction::PasteSentenceCase,
        MenuAction::Paste(PasteMode::Text(RemoveLineFeeds)) => {
            QuickPasteAction::PasteRemoveLineFeeds
        }
        MenuAction::Paste(PasteMode::Text(AddLineFeeds(1))) => {
            QuickPasteAction::PasteAddOneLineFeed
        }
        MenuAction::Paste(PasteMode::Text(AddLineFeeds(2))) => {
            QuickPasteAction::PasteAddTwoLineFeeds
        }
        MenuAction::Paste(PasteMode::Text(Typoglycemia)) => QuickPasteAction::PasteTypoglycemia,
        MenuAction::Paste(PasteMode::Text(CurrentTime)) => QuickPasteAction::PasteAddCurrentTime,
        MenuAction::Paste(PasteMode::Text(Trim)) => QuickPasteAction::PasteTrimWhiteSpace,
        MenuAction::Paste(PasteMode::Text(Slugify)) => QuickPasteAction::Slugify,
        MenuAction::Paste(PasteMode::Text(Invert)) => QuickPasteAction::InvertCase,
        MenuAction::Paste(PasteMode::Text(Camel)) => QuickPasteAction::PasteCamelCase,
        MenuAction::Paste(PasteMode::Images { horizontal: true }) => {
            QuickPasteAction::PasteMultiImageHorizontal
        }
        MenuAction::Paste(PasteMode::Images { horizontal: false }) => {
            QuickPasteAction::PasteMultiImageVertical
        }
        MenuAction::Paste(PasteMode::Text(Ascii)) => QuickPasteAction::AsciiTextOnly,
        MenuAction::Paste(PasteMode::Guid) => QuickPasteAction::GenerateGuid,
        MenuAction::Paste(PasteMode::Text(Posixify)) => QuickPasteAction::PastePosixifyPaths,
        MenuAction::Paste(PasteMode::AsImage) => QuickPasteAction::PasteAsImage,
        MenuAction::CopySelection => QuickPasteAction::CopySelection,
        MenuAction::Description(_) => QuickPasteAction::ShowDescription,
        MenuAction::DeleteEntries => QuickPasteAction::DeleteSelected,
        MenuAction::Order(ClipOrder::Top) => QuickPasteAction::MoveClipTop,
        MenuAction::Order(ClipOrder::Up) => QuickPasteAction::MoveClipUp,
        MenuAction::Order(ClipOrder::Down) => QuickPasteAction::MoveClipDown,
        MenuAction::Order(ClipOrder::Bottom) => QuickPasteAction::MoveClipLast,
        MenuAction::Sticky(StickyOrder::Top) => QuickPasteAction::MakeTopSticky,
        MenuAction::Sticky(StickyOrder::Bottom) => QuickPasteAction::MakeLastSticky,
        MenuAction::Sticky(StickyOrder::ReplaceTop) => QuickPasteAction::ReplaceTopStickyClip,
        MenuAction::Sticky(StickyOrder::Remove) => QuickPasteAction::RemoveSticky,
        MenuAction::Move => QuickPasteAction::MoveClipToGroup,
        MenuAction::ShowGroups => QuickPasteAction::ShowGroups,
        MenuAction::Edit(GroupEdit::Create) => QuickPasteAction::NewGroup,
        MenuAction::EditClip => QuickPasteAction::EditClip,
        MenuAction::Properties(_, _) => QuickPasteAction::ClipProperties,
        MenuAction::NewClip => QuickPasteAction::NewClip,
        MenuAction::ToggleCapture => QuickPasteAction::ToggleClipboardConnection,
        MenuAction::SaveCurrent => QuickPasteAction::SaveCurrentClipboard,
        MenuAction::SelectLeftCompare => QuickPasteAction::SelectLeftSideCompare,
        MenuAction::CompareAgainstLeft => QuickPasteAction::SelectRightSideAndDoCompare,
        MenuAction::CompareSelected => QuickPasteAction::CompareSelectedClips,
        MenuAction::ImportClips => QuickPasteAction::ImportClip,
        MenuAction::Export(ClipExport::Text) => QuickPasteAction::ExportToTextFile,
        MenuAction::Export(ClipExport::Image) => QuickPasteAction::ExportToImageFile,
        MenuAction::SetDragFileName => QuickPasteAction::SetDragFileName,
        _ => return None,
    })
}

fn menu_action_shortcut(
    action: MenuAction,
    bindings: &ditto_core::keybindings::QuickPasteBindings,
) -> Option<String> {
    if matches!(action, MenuAction::Edit(GroupEdit::CreateWithSelection)) {
        return Some("F7".into());
    }
    bindings.shortcut_hint(quick_paste_action_for_menu(action)?)
}

#[cfg(test)]
mod tests {
    use super::{
        ClipOrder, Group, Hotkey, HotkeyModifiers, MenuAction, PasteDestination, PasteMode,
        QuickPasteAction, ROOT_GROUP_ID, SelectionAction, Settings, ShortcutAction, StickyOrder,
        TextTransform, configured_hotkeys, menu_action_shortcut, next_group, quick_paste_number,
        search_ranges, tree_rows,
    };
    use ditto_core::keybindings::{ActionBinding, ActionInput, QuickPasteBindings};

    #[test]
    fn copy_selection_and_quick_paste_use_independent_order_settings() {
        let mut settings = Settings::default();
        let (_, destination, reorder) = SelectionAction::Copy.behavior(&settings);
        assert_eq!(destination, PasteDestination::Clipboard);
        assert!(!reorder);

        let (_, destination, reorder) =
            SelectionAction::Paste(PasteMode::Normal).behavior(&settings);
        assert_eq!(destination, PasteDestination::Window);
        assert!(reorder);
        assert!(
            !SelectionAction::Paste(PasteMode::KeepOrder)
                .behavior(&settings)
                .2
        );

        settings.send_paste_after_selection = false;
        settings.update_order_on_paste = false;
        settings.update_order_on_ctrl_c = true;
        let (_, destination, reorder) =
            SelectionAction::Paste(PasteMode::Normal).behavior(&settings);
        assert_eq!(destination, PasteDestination::Clipboard);
        assert!(!reorder);
        assert!(SelectionAction::Copy.behavior(&settings).2);
    }

    #[test]
    fn finds_case_insensitive_highlights_on_original_utf8_boundaries() {
        assert_eq!(search_ranges("İD idé ID", "id"), vec![4..6, 9..11]);
        let expanded = search_ranges("İD", "i\u{307}");
        assert_eq!(expanded.len(), 1);
        assert_eq!(expanded[0], 0..2);
        assert!(search_ranges("text", "").is_empty());
    }

    #[test]
    fn group_tree_preserves_sibling_order_and_indents_descendants() {
        let group = |id, name: &str, parent_id| Group {
            id,
            name: name.into(),
            parent_id,
        };
        let groups = [
            group(3, "Alpha", ROOT_GROUP_ID),
            group(1, "Beta", ROOT_GROUP_ID),
            group(4, "Nested in Beta", 1),
            group(5, "Nested in Alpha", 3),
            group(6, "Deeper", 5),
        ];
        assert_eq!(
            tree_rows(&groups)
                .into_iter()
                .map(|(group, depth)| (group.id, depth))
                .collect::<Vec<_>>(),
            [(3, 1), (5, 2), (6, 3), (1, 1), (4, 2)],
        );
        assert!(tree_rows(&[]).is_empty());
    }

    #[test]
    fn group_tree_keyboard_selection_follows_tree_order() {
        let targets = [ROOT_GROUP_ID, 8, 3, 7];
        assert_eq!(next_group(&targets, Some(8), 1), Some(3));
        assert_eq!(next_group(&targets, Some(3), -1), Some(8));
        assert_eq!(
            next_group(&targets, Some(ROOT_GROUP_ID), -1),
            Some(ROOT_GROUP_ID)
        );
        assert_eq!(next_group(&targets, Some(7), 1), Some(7));
        assert_eq!(next_group(&[], None, 1), None);
    }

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

    #[test]
    fn configured_hotkeys_include_extra_activation_and_text_only_paste() {
        let mut settings = Settings::default();
        let alt_show_1 = Hotkey {
            modifiers: HotkeyModifiers {
                ctrl: true,
                alt: true,
                shift: false,
                win: false,
            },
            vk: b'V' as u16,
        };
        let alt_show_2 = Hotkey {
            modifiers: HotkeyModifiers {
                ctrl: true,
                alt: false,
                shift: true,
                win: false,
            },
            vk: b'V' as u16,
        };
        let plain = Hotkey {
            modifiers: HotkeyModifiers {
                ctrl: true,
                alt: true,
                shift: true,
                win: false,
            },
            vk: b'V' as u16,
        };
        settings.activate_hotkeys = [Some(alt_show_1), Some(alt_show_2)];
        settings.text_only_paste_hotkey = Some(plain);
        let keys = configured_hotkeys(&settings);
        assert!(keys.contains(&(settings.hotkey, ShortcutAction::Show)));
        assert!(keys.contains(&(alt_show_1, ShortcutAction::Show)));
        assert!(keys.contains(&(alt_show_2, ShortcutAction::Show)));
        assert!(keys.contains(&(plain, ShortcutAction::TextOnlyPaste)));
    }

    #[test]
    fn menu_shortcut_hints_reflect_configured_quick_paste_bindings() {
        let mut bindings = QuickPasteBindings::default();
        assert_eq!(
            menu_action_shortcut(MenuAction::Description(1), &bindings).as_deref(),
            Some("F3")
        );
        assert_eq!(
            menu_action_shortcut(
                MenuAction::Paste(PasteMode::Text(TextTransform::Plain)),
                &bindings
            )
            .as_deref(),
            Some("Shift+Enter")
        );
        bindings.set_bindings(
            QuickPasteAction::ShowDescription,
            vec![ActionBinding::chord(
                ActionInput::ctrl_key(b'K' as u16),
                ActionInput::key(b'D' as u16),
            )],
        );
        assert_eq!(
            menu_action_shortcut(MenuAction::Description(1), &bindings).as_deref(),
            Some("Ctrl+K - D")
        );
    }

    #[test]
    fn clip_order_menu_hints_follow_their_own_quick_paste_actions() {
        let mut bindings = QuickPasteBindings::default();
        // Only Make Top Sticky has a default (Ctrl+P); the other order and
        // sticky entries must not borrow it.
        assert_eq!(
            menu_action_shortcut(MenuAction::Sticky(StickyOrder::Top), &bindings).as_deref(),
            Some("Ctrl+P")
        );
        for action in [
            MenuAction::Sticky(StickyOrder::Bottom),
            MenuAction::Sticky(StickyOrder::ReplaceTop),
            MenuAction::Sticky(StickyOrder::Remove),
            MenuAction::Order(ClipOrder::Top),
            MenuAction::Order(ClipOrder::Up),
            MenuAction::Order(ClipOrder::Down),
            MenuAction::Order(ClipOrder::Bottom),
        ] {
            assert_eq!(menu_action_shortcut(action, &bindings), None);
        }

        let cases = [
            (
                MenuAction::Order(ClipOrder::Top),
                QuickPasteAction::MoveClipTop,
                0x24,
            ),
            (
                MenuAction::Order(ClipOrder::Up),
                QuickPasteAction::MoveClipUp,
                0x26,
            ),
            (
                MenuAction::Order(ClipOrder::Down),
                QuickPasteAction::MoveClipDown,
                0x28,
            ),
            (
                MenuAction::Order(ClipOrder::Bottom),
                QuickPasteAction::MoveClipLast,
                0x23,
            ),
            (
                MenuAction::Sticky(StickyOrder::Bottom),
                QuickPasteAction::MakeLastSticky,
                b'L' as u16,
            ),
            (
                MenuAction::Sticky(StickyOrder::ReplaceTop),
                QuickPasteAction::ReplaceTopStickyClip,
                b'R' as u16,
            ),
            (
                MenuAction::Sticky(StickyOrder::Remove),
                QuickPasteAction::RemoveSticky,
                b'U' as u16,
            ),
        ];
        for (_, action, vk) in cases {
            bindings.set_bindings(
                action,
                vec![ActionBinding::single(ActionInput::alt_key(vk))],
            );
        }
        for (menu, action, _) in cases {
            assert_eq!(
                menu_action_shortcut(menu, &bindings),
                bindings.shortcut_hint(action),
            );
            assert!(
                menu_action_shortcut(menu, &bindings).is_some_and(|hint| hint.starts_with("Alt+"))
            );
        }
    }
}
