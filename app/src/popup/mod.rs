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
use ditto_core::share;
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
    DatabaseAction, GlobalHotkeyEntry, OptionsWindow, action_input_from_key, confirm_with_ok_only,
    database_path_row, dialog_button, open_global_hotkeys_dialog, shortcut_field,
    shortcut_from_key,
};
use crate::paste::{self, PasteMode};
use crate::selection::Selection;
use crate::theme::{Palette, QUICK_PASTE_INDEX, Themes};
use crate::win32::{
    self, ClipExport, DragClips, DragOutcome, Event, GroupCaptureTarget, Listener, ShortcutAction,
    TrayLabels,
};
use crate::{legacy_import, preview};

mod core;
mod delete_data;
mod description;
mod entries;
mod groups;
mod hotkeys;
mod keyboard;
mod menus;
mod properties;
mod recovery;
mod render;
mod search_worker;
mod selection_ops;
mod send;
mod startup;
#[cfg(test)]
mod tests;
mod widgets;

use hotkeys::*;
use recovery::*;
use search_worker::{SearchReply, SearchRequest, SearchWorker};
use send::SendTarget;
use startup::*;
use widgets::*;
pub(crate) use widgets::{button, search_ranges, tree_rows};

/// How many rows Quick Paste reads at a time. More are read as the list
/// scrolls toward its end.
const PAGE_SIZE: u32 = 100;
/// Start reading the next page when this many unread rows are left below
/// the visible ones.
const LOAD_AHEAD: usize = 40;
const CAPTION_ASSET: &str = "ditto-caption.svg";
const FOLDER_ASSET: &str = "icons/folder.svg";
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// The first update check waits this long after Ditto starts.
const FIRST_UPDATE_CHECK: Duration = Duration::from_secs(2 * 60);
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// How far the mouse moves with the button down before a row is dragged,
/// Windows' default drag rectangle.
const DRAG_THRESHOLD: Pixels = px(4.);
const DRAG_FILE_NAME_LIFETIME: Duration = Duration::from_secs(2 * 60);

struct PopupAssets;

impl AssetSource for PopupAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == CAPTION_ASSET {
            return Ok(Some(Cow::Borrowed(include_bytes!("../ditto-caption.svg"))));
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
    /// The last search typed in Quick Paste, for Apply Last Search.
    last_search: Rc<RefCell<String>>,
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
        if let Some(log) = crate::log::path() {
            crate::log::set_crash_message(language.crash_message(&log));
        }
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
    last_search: Rc<RefCell<String>>,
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
    /// Whether the search has rows past the ones read so far.
    has_more: bool,
    search: Option<SearchWorker>,
    search_generation: u64,
    /// The search still running on the background thread, if any.
    pending: Option<PendingSearch>,
    list_focus: FocusHandle,
    shortcut_focus: FocusHandle,
    settings: Rc<RefCell<Settings>>,
    settings_path: PathBuf,
    starred_only: bool,
    scroll: UniformListScrollHandle,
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
    _search_replies: Option<Task<()>>,
}

struct PendingSearch {
    request: SearchRequest,
    reset: bool,
    after: AfterLoad,
}

/// What to do once rows have been read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterLoad {
    Nothing,
    SelectAll,
    /// Shift+End: extend the selection to the last row.
    ExtendToLast,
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
    FilterOnSelected,
    Send(SendTarget),
    DeleteClipData,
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
