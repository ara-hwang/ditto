use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::slice;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use async_channel::Sender;
use ditto_core::capture::{CaptureFilters, CaptureSettings, can_save_type, standard_type_name};
use ditto_core::paste_keys::{PasteAction, PasteKeySettings};
use ditto_core::{
    Format, Formats, Hotkey, QuickPasteBounds, QuickPastePosition, QuickPasteSettings,
};
use windows::Win32::Foundation::{
    COLORREF, CloseHandle, ERROR_FILE_NOT_FOUND, GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND,
    LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    PtInRect,
};
use windows::Win32::System::{
    Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL},
    DataExchange::*,
    Diagnostics::Debug::MessageBeep,
    LibraryLoader::GetModuleHandleW,
    Memory::*,
    Ole::{DROPEFFECT_COPY, DROPEFFECT_NONE, IDropSource},
    Registry::*,
    Threading::{
        AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    Variant::VARIANT,
};
use windows::Win32::UI::{
    Accessibility::{AccessibleObjectFromWindow, IAccessible},
    Controls::Dialogs::*,
    HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
    Input::KeyboardAndMouse::*,
    Shell::*,
    WindowsAndMessaging::*,
};
use windows::core::{Error, Interface as _, PCWSTR, PWSTR, w};

use crate::language::Language;
use crate::options::DatabaseAction;
use crate::paste_input;

const CLASS: PCWSTR = w!("DittoRustClipboardListener");
const UNICODE_TEXT: u32 = 13; // CF_UNICODETEXT
const DIB: u32 = 8; // CF_DIB
const FILE_DROP: u32 = 15; // CF_HDROP
const TRAY_ID: u32 = 1;
const TRAY_CALLBACK: u32 = WM_APP + 1;
const CAPTURE_TIMER: usize = 1;
const CAPTURE_ATTEMPTS: u8 = 10;
const BUFFER_TIMER: usize = 2;
const BUFFER_CAPTURE_TIMEOUT: u32 = 1500;
// Long enough for a busy app to take activation without freezing the popup.
const FOREGROUND_SETTLE_TIMEOUT: Duration = Duration::from_millis(500);
const COPY_SAVE_TIMER: usize = 3;
const MANUAL_SAVE_TIMER: usize = 4;
const SHOW: u32 = 1;
const QUIT: u32 = 2;
const OPTIONS: u32 = 3;
const IMPORT_LEGACY: u32 = 4;
const TOGGLE_CAPTURE: u32 = 5;
const SAVE_CURRENT: u32 = 6;
const IMPORT_CLIPS: u32 = 7;

#[derive(Clone, Copy)]
pub struct GroupCaptureTarget {
    pub id: i64,
    pub database_generation: u64,
}

pub enum Event {
    Clipboard(Formats),
    GroupCapture(GroupCaptureTarget, Formats),
    BufferCapture(usize, Formats),
    Show(HWND),
    Hotkey(HWND, Hotkey, ShortcutAction),
    OpenOptions,
    ToggleCapture,
    SaveCurrent,
    ManualSaveFailed,
    HistoryChanged,
    ChooseLegacyDatabase(HWND),
    ImportLegacyDatabase(PathBuf, Option<HWND>),
    ImportClips(HWND),
    ExportClips(HWND, Vec<i64>, ClipExport),
    DragClips(DragClips),
    DatabaseMaintenance(DatabaseAction, HWND),
    AutomaticMaintenance,
    CheckForUpdates,
    UpdateAvailable(ditto_core::update::Release),
    Quit,
}

/// Clips dragged out of the Quick Paste window.
pub struct DragClips {
    pub window: HWND,
    pub ids: Vec<i64>,
    /// Ctrl was held when the drag started: offer the clips only as files.
    pub files_only: bool,
    /// The name set with Set Drag File Name, if it is still current.
    pub file_name: Option<String>,
}

/// How a drag of clips out of the Quick Paste window ended.
#[derive(Clone, Copy, Debug, Default)]
pub struct DragOutcome {
    pub dropped: bool,
    /// The window was hidden once the cursor left it, as original Ditto does.
    pub hidden: bool,
}

/// What the Quick Paste window's Import/Export menu writes for the selected clips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipExport {
    /// Original Ditto's `.dto` clip export file.
    Clips,
    Text,
    Image,
}

#[derive(Clone, Debug)]
pub struct TrayLabels {
    pub show_quick_paste: String,
    pub options: String,
    pub import_legacy: String,
    pub import_clips: String,
    pub quit: String,
    pub connect: String,
    pub disconnect: String,
    pub disconnected: String,
    pub save_current: String,
}

impl Default for TrayLabels {
    fn default() -> Self {
        Self {
            show_quick_paste: "Show Quick Paste".into(),
            options: "Options...".into(),
            import_legacy: "Import Legacy Database...".into(),
            import_clips: "Import Clip(s)...".into(),
            quit: "Quit Ditto".into(),
            connect: "Connect to Clipboard".into(),
            disconnect: "Disconnect from Clipboard".into(),
            disconnected: "[Disconnected]".into(),
            save_current: "Save Current Clipboard".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutAction {
    Show,
    TextOnlyPaste,
    Position(usize),
    Clip(i64),
    MoveToGroup(i64),
    Copy(usize),
    Paste(usize),
    Cut(usize),
    SaveCurrent,
    CopyAndSave,
}

#[derive(Default)]
struct CaptureQueue {
    automatic: Option<(u32, String, Instant)>,
    connected: bool,
}

impl CaptureQueue {
    fn set_connected(&mut self, connected: bool) {
        if !connected {
            self.automatic = None;
        }
        self.connected = connected;
    }

    fn schedule(&mut self, sequence: u32, source: String, now: Instant, delay_ms: u32) {
        if self.connected {
            self.automatic = Some((
                sequence,
                source,
                now + Duration::from_millis(delay_ms.into()),
            ));
        }
    }

    fn take_ready(&mut self, now: Instant) -> Option<(u32, String)> {
        if self
            .automatic
            .as_ref()
            .is_some_and(|(_, _, due)| now >= *due)
        {
            self.automatic
                .take()
                .map(|(sequence, source, _)| (sequence, source))
        } else {
            None
        }
    }
}

type Snapshot = Vec<(u32, Vec<u8>)>;

#[derive(Clone, Copy)]
struct CopySave {
    sequence: u32,
    due: Option<Instant>,
    group: Option<GroupCaptureTarget>,
}

enum BufferAction {
    Capture {
        slot: usize,
        sequence: u32,
        snapshot: Snapshot,
    },
    Restore {
        snapshot: Snapshot,
        attempts: u8,
    },
}

thread_local! {
    static EVENTS: RefCell<Option<Sender<Event>>> = const { RefCell::new(None) };
    static FORMATS: Cell<Option<ClipboardFormats>> = const { Cell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static SHOW_TRAY_ICON: Cell<bool> = const { Cell::new(false) };
    static LAST_CAPTURE: Cell<Option<u32>> = const { Cell::new(None) };
    static RETRIES: Cell<u8> = const { Cell::new(0) };
    static BUFFER_RETRIES: Cell<u8> = const { Cell::new(0) };
    static CAPTURE_QUEUE: RefCell<CaptureQueue> = RefCell::new(CaptureQueue::default());
    static CAPTURE_OPTIONS: RefCell<CaptureSettings> = RefCell::new(CaptureSettings::default());
    static CAPTURE_FILTERS: RefCell<CaptureFilters> = RefCell::new(CaptureFilters::new(&CaptureSettings::default()));
    static COPY_SAVE: Cell<Option<CopySave>> = const { Cell::new(None) };
    static MANUAL_SAVE: Cell<Option<(u32, u8, Option<GroupCaptureTarget>)>> = const { Cell::new(None) };
    static DRAG_WINDOW: Cell<Option<HWND>> = const { Cell::new(None) };
    static DRAG_HIDDEN: Cell<bool> = const { Cell::new(false) };
    static TRAY_TARGET: Cell<HWND> = Cell::new(HWND::default());
    static TRAY_LABELS: RefCell<TrayLabels> = RefCell::new(TrayLabels::default());
    /// The release page a click on the update balloon opens.
    static UPDATE_URL: RefCell<Option<String>> = const { RefCell::new(None) };
    static REGISTERED_HOTKEYS: RefCell<Vec<(i32, Hotkey, ShortcutAction)>> = const { RefCell::new(Vec::new()) };
    static BUFFER_ACTION: RefCell<Option<BufferAction>> = const { RefCell::new(None) };
}

pub struct Listener {
    window: HWND,
    instance: HINSTANCE,
    paste_keys: RefCell<PasteKeySettings>,
}

impl Listener {
    pub fn new(
        sender: Sender<Event>,
        hotkey: Hotkey,
        tray: (TrayLabels, bool),
        capture_settings: &CaptureSettings,
        lang: &Language,
    ) -> Result<Self> {
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: CLASS,
                lpfnWndProc: Some(window_proc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(Error::from_thread().into());
            }
            let window = match CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS,
                w!("Ditto clipboard listener"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            ) {
                Ok(window) => window,
                Err(error) => {
                    let _ = UnregisterClassW(CLASS, Some(instance));
                    return Err(error.into());
                }
            };
            let listener = Self {
                window,
                instance,
                paste_keys: RefCell::default(),
            };
            EVENTS.replace(Some(sender));
            TRAY_LABELS.replace(tray.0);
            SHOW_TRAY_ICON.set(false);
            FORMATS.set(Some(ClipboardFormats::register()?));
            LAST_CAPTURE.set(Some(GetClipboardSequenceNumber()));
            listener.update_capture_settings(capture_settings);
            TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            listener.update_hotkeys(&[(hotkey, ShortcutAction::Show)], lang)?;
            AddClipboardFormatListener(window).context("Could not monitor the clipboard")?;
            listener.set_tray_visibility(tray.1, hotkey)?;
            Ok(listener)
        }
    }

    pub fn update_tray_labels(&self, labels: TrayLabels) {
        TRAY_LABELS.replace(labels);
        self.update_tray_state();
    }

    pub fn update_capture_settings(&self, settings: &CaptureSettings) {
        CAPTURE_OPTIONS.replace(settings.clone());
        CAPTURE_FILTERS.replace(CaptureFilters::new(settings));
        let changed = CAPTURE_QUEUE.with_borrow_mut(|queue| {
            let changed = queue.connected != settings.connected;
            queue.set_connected(settings.connected);
            changed
        });
        if changed {
            let _ = unsafe { KillTimer(Some(self.window), CAPTURE_TIMER) };
            LAST_CAPTURE.set(Some(unsafe { GetClipboardSequenceNumber() }));
        }
        self.update_tray_state();
    }

    fn update_tray_state(&self) {
        if let Some(hotkey) = REGISTERED_HOTKEYS.with_borrow(|keys| {
            keys.iter().find_map(|(_, hotkey, action)| {
                (*action == ShortcutAction::Show).then_some(*hotkey)
            })
        }) {
            let mut data = tray_data(self.window);
            set_tray_appearance(&mut data, hotkey);
            let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        }
    }

    /// Shows a balloon from the tray icon; a click on it opens `url`.
    /// Returns false when the tray icon is hidden.
    pub fn show_update_notice(&self, title: &str, text: &str, url: String) -> bool {
        if !SHOW_TRAY_ICON.get() {
            return false;
        }
        let mut data = tray_data(self.window);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        for (slot, unit) in data
            .szInfoTitle
            .iter_mut()
            .take(63)
            .zip(title.encode_utf16())
        {
            *slot = unit;
        }
        for (slot, unit) in data.szInfo.iter_mut().take(255).zip(text.encode_utf16()) {
            *slot = unit;
        }
        UPDATE_URL.replace(Some(url));
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool()
    }

    pub fn set_tray_visibility(&self, show: bool, hotkey: Hotkey) -> Result<()> {
        if show != SHOW_TRAY_ICON.get() {
            if show {
                add_tray(self.window, hotkey)
                    .context("Could not add the Ditto system tray icon")?;
            } else {
                let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &tray_data(self.window)) };
            }
            SHOW_TRAY_ICON.set(show);
        }
        Ok(())
    }

    pub fn registered_hotkeys(&self) -> Vec<(Hotkey, ShortcutAction)> {
        REGISTERED_HOTKEYS.with_borrow(|keys| {
            keys.iter()
                .map(|&(_, hotkey, action)| (hotkey, action))
                .collect()
        })
    }

    pub fn update_hotkeys(
        &self,
        shortcuts: &[(Hotkey, ShortcutAction)],
        lang: &Language,
    ) -> Result<()> {
        for (index, (hotkey, _)) in shortcuts.iter().enumerate() {
            ensure!(
                !shortcuts[..index].iter().any(|(other, _)| other == hotkey),
                "{}",
                lang.shortcut_in_use(*hotkey)
            );
        }
        REGISTERED_HOTKEYS.with_borrow_mut(|previous| {
            let mut added = Vec::new();
            let mut next = Vec::new();
            for &(hotkey, action) in shortcuts {
                let id =
                    if let Some(&(id, _, _)) = previous.iter().find(|(_, key, _)| *key == hotkey) {
                        id
                    } else {
                        let result = (|| {
                            let id = (1..=0xBFFF)
                                .find(|id| {
                                    !previous.iter().any(|(other, _, _)| other == id)
                                        && !added.contains(id)
                                })
                                .with_context(|| lang.too_many_global_shortcuts())?;
                            register_hotkey(self.window, id, hotkey, lang)?;
                            Ok::<_, anyhow::Error>(id)
                        })();
                        match result {
                            Ok(id) => {
                                added.push(id);
                                id
                            }
                            Err(error) => {
                                for id in added {
                                    let _ = unsafe { UnregisterHotKey(Some(self.window), id) };
                                }
                                return Err(error);
                            }
                        }
                    };
                next.push((id, hotkey, action));
            }
            for &(id, _, _) in previous.iter() {
                if !next.iter().any(|&(next_id, _, _)| next_id == id) {
                    let _ = unsafe { UnregisterHotKey(Some(self.window), id) };
                }
            }
            *previous = next;
            Ok(())
        })?;
        self.update_tray_state();
        Ok(())
    }

    pub fn save_current(&self) {
        request_manual_save(self.window, None);
    }

    pub fn update_paste_keys(&self, settings: &PasteKeySettings) {
        self.paste_keys.borrow_mut().clone_from(settings);
    }

    pub fn copy_and_save(&self, target: HWND, lang: &Language) -> Result<()> {
        self.copy_and_save_to_group(target, None, lang)
    }

    pub fn copy_and_save_to_group(
        &self,
        target: HWND,
        group: Option<GroupCaptureTarget>,
        lang: &Language,
    ) -> Result<()> {
        validate_paste_target(target, lang)?;
        let sequence = unsafe { GetClipboardSequenceNumber() };
        let delay = CAPTURE_OPTIONS.with_borrow(|options| options.copy_and_save_delay_ms);
        let _ = unsafe { KillTimer(Some(self.window), COPY_SAVE_TIMER) };
        let pending = CopySave {
            sequence,
            due: None,
            group,
        };
        COPY_SAVE.set(Some(pending));
        if let Err(error) = self.send_clipboard_keys(target, PasteAction::Copy, lang) {
            COPY_SAVE.set(None);
            return Err(error);
        }
        let due = Instant::now() + Duration::from_millis(delay.into());
        COPY_SAVE.set(Some(CopySave {
            due: Some(due),
            ..pending
        }));
        unsafe { SetTimer(Some(self.window), COPY_SAVE_TIMER, delay, None) };
        cancel_automatic(self.window);
        Ok(())
    }

    pub fn capture_buffer(
        &self,
        target: HWND,
        slot: usize,
        cut: bool,
        lang: &Language,
    ) -> Result<()> {
        validate_paste_target(target, lang)?;
        finish_buffer_action(self.window, false);
        let (snapshot, sequence) = {
            let clipboard =
                Clipboard::open(self.window).with_context(|| lang.shortcut_clipboard_busy())?;
            (clipboard.snapshot(), unsafe {
                GetClipboardSequenceNumber()
            })
        };
        BUFFER_ACTION.replace(Some(BufferAction::Capture {
            slot,
            sequence,
            snapshot,
        }));
        let action = if cut {
            PasteAction::Cut
        } else {
            PasteAction::Copy
        };
        if let Err(error) = self.send_clipboard_keys(target, action, lang) {
            finish_buffer_action(self.window, false);
            return Err(error);
        }
        if BUFFER_ACTION.with_borrow(|action| matches!(action, Some(BufferAction::Capture { .. })))
        {
            unsafe {
                SetTimer(
                    Some(self.window),
                    BUFFER_TIMER,
                    BUFFER_CAPTURE_TIMEOUT,
                    None,
                )
            };
        }
        Ok(())
    }

    pub fn paste_buffer(&self, target: HWND, clip: &Formats, lang: &Language) -> Result<()> {
        validate_paste_target(target, lang)?;
        finish_buffer_action(self.window, false);
        let (snapshot, result) = {
            let formats = FORMATS
                .get()
                .with_context(|| lang.shortcut_clipboard_formats_unavailable())?;
            let clipboard =
                Clipboard::open(self.window).with_context(|| lang.shortcut_clipboard_busy())?;
            let snapshot = clipboard.snapshot();
            let result = clipboard.write(clip, formats);
            (snapshot, result)
        };
        BUFFER_ACTION.replace(Some(BufferAction::Restore {
            snapshot,
            attempts: CAPTURE_ATTEMPTS,
        }));
        if let Err(error) = result
            .map_err(anyhow::Error::from)
            .and_then(|()| self.send_clipboard_keys(target, PasteAction::Paste, lang))
        {
            finish_buffer_action(self.window, true);
            return Err(error);
        }
        let delay = self.paste_keys.borrow().clipboard_restore_delay_ms;
        if delay == 0 {
            finish_buffer_action(self.window, true);
        } else {
            unsafe { SetTimer(Some(self.window), BUFFER_TIMER, delay, None) };
        }
        Ok(())
    }

    pub fn paste_current_clipboard_plain_text(&self, target: HWND, lang: &Language) -> Result<()> {
        validate_paste_target(target, lang)?;
        finish_buffer_action(self.window, false);
        let (snapshot, result) = {
            let formats = FORMATS
                .get()
                .with_context(|| lang.shortcut_clipboard_formats_unavailable())?;
            let clipboard =
                Clipboard::open(self.window).with_context(|| lang.shortcut_clipboard_busy())?;
            let snapshot = clipboard.snapshot();
            let Some(plain) = plain_text_from_snapshot(&snapshot) else {
                return Ok(());
            };
            let result = clipboard.write(&plain, formats);
            (snapshot, result)
        };
        BUFFER_ACTION.replace(Some(BufferAction::Restore {
            snapshot,
            attempts: CAPTURE_ATTEMPTS,
        }));
        if let Err(error) = result
            .map_err(anyhow::Error::from)
            .and_then(|()| self.send_clipboard_keys(target, PasteAction::Paste, lang))
        {
            finish_buffer_action(self.window, true);
            return Err(error);
        }
        let delay = self.paste_keys.borrow().clipboard_restore_delay_ms;
        if delay == 0 {
            finish_buffer_action(self.window, true);
        } else {
            unsafe { SetTimer(Some(self.window), BUFFER_TIMER, delay, None) };
        }
        Ok(())
    }

    pub fn copy_clip(&self, clip: &Formats) -> Result<()> {
        finish_buffer_action(self.window, false);
        let formats = FORMATS
            .get()
            .context("Clipboard formats are not registered.")?;
        let clipboard = Clipboard::open(self.window).context("The clipboard is busy.")?;
        Ok(clipboard.write(clip, formats)?)
    }

    pub fn paste(&self, target: HWND, clip: &Formats, lang: &Language) -> Result<()> {
        validate_paste_target(target, lang)?;
        self.copy_clip(clip)?;
        self.send_clipboard_keys(target, PasteAction::Paste, lang)
            .with_context(|| lang.paste_clip_available())
    }

    fn send_clipboard_keys(
        &self,
        target: HWND,
        action: PasteAction,
        lang: &Language,
    ) -> Result<()> {
        let settings = self.paste_keys.borrow().clone();
        paste_input::send(target, action, &settings, lang)
    }
}

fn validate_paste_target(target: HWND, lang: &Language) -> Result<()> {
    ensure!(
        !target.is_invalid() && unsafe { IsWindow(Some(target)).as_bool() },
        "{}",
        lang.shortcut_target_unavailable()
    );
    Ok(())
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            EVENTS.replace(None);
            let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(self.window));
            let _ = KillTimer(Some(self.window), CAPTURE_TIMER);
            let _ = KillTimer(Some(self.window), COPY_SAVE_TIMER);
            let _ = KillTimer(Some(self.window), MANUAL_SAVE_TIMER);
            COPY_SAVE.set(None);
            MANUAL_SAVE.set(None);
            CAPTURE_QUEUE.with_borrow_mut(|queue| *queue = CaptureQueue::default());
            finish_buffer_action(self.window, false);
            let _ = RemoveClipboardFormatListener(self.window);
            for (id, _, _) in REGISTERED_HOTKEYS.take() {
                let _ = UnregisterHotKey(Some(self.window), id);
            }
            let _ = DestroyWindow(self.window);
            let _ = UnregisterClassW(CLASS, Some(self.instance));
        }
    }
}

fn register_hotkey(window: HWND, id: i32, hotkey: Hotkey, lang: &Language) -> Result<()> {
    ensure!(hotkey.is_valid(), "{}", lang.invalid_hotkey_error());
    let mods = hotkey.modifiers;
    let mut flags = MOD_NOREPEAT;
    for (enabled, flag) in [
        (mods.ctrl, MOD_CONTROL),
        (mods.alt, MOD_ALT),
        (mods.shift, MOD_SHIFT),
        (mods.win, MOD_WIN),
    ] {
        if enabled {
            flags |= flag;
        }
    }
    unsafe { RegisterHotKey(Some(window), id, flags, hotkey.vk.into()) }
        .with_context(|| lang.register_shortcut_error(hotkey))
}

pub fn set_start_with_windows(enabled: bool) -> Result<()> {
    let run = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = w!("DittoRust");
    let mut key = HKEY::default();
    let command = if enabled {
        let exe = std::env::current_exe().context("Could not locate Ditto's executable")?;
        Some(
            ['"' as u16]
                .into_iter()
                .chain(exe.as_os_str().encode_wide())
                .chain(['"' as u16, 0])
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    unsafe {
        let status = if enabled {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                run,
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        } else {
            RegOpenKeyExW(HKEY_CURRENT_USER, run, None, KEY_SET_VALUE, &mut key)
        };
        if !enabled && status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        status
            .ok()
            .context("Could not open Windows startup settings")?;
        let status = if let Some(command) = &command {
            RegSetValueExW(key, name, None, REG_SZ, Some(command))
        } else {
            RegDeleteValueW(key, name)
        };
        let _ = RegCloseKey(key);
        if !enabled && status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        status
            .ok()
            .context("Could not update Windows startup settings")
    }
}

pub fn theme_preferences() -> (bool, Option<u32>) {
    fn dword(key: PCWSTR, name: PCWSTR) -> Option<u32> {
        let mut value = 0u32;
        let mut size = size_of::<u32>() as u32;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key,
                name,
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut value).cast()),
                Some(&mut size),
            )
            .ok()
            .ok()
            .map(|()| value)
        }
    }
    let dark = dword(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("AppsUseLightTheme"),
    ) == Some(0);
    let accent = dword(
        w!("Software\\Microsoft\\Windows\\DWM"),
        w!("ColorizationColor"),
    )
    .filter(|value| *value != u32::MAX)
    .map(|value| value & 0xffffff);
    (dark, accent)
}

pub fn foreground_target() -> HWND {
    let mut process_id = 0;
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return window;
        }
        GetWindowThreadProcessId(window, Some(&mut process_id));
        if process_id == std::process::id() {
            HWND::default()
        } else {
            window
        }
    }
}

pub fn focus_window(target: HWND) -> bool {
    unsafe {
        if GetForegroundWindow() == target {
            return true;
        }
        let _ = SetForegroundWindow(target);
        let foreground = settled_foreground_window();
        if foreground == target {
            return true;
        }

        let foreground = GetWindowThreadProcessId(foreground, None);
        let current = GetCurrentThreadId();
        if foreground != 0
            && foreground != current
            && AttachThreadInput(current, foreground, true).as_bool()
        {
            let _ = BringWindowToTop(target);
            let _ = SetForegroundWindow(target);
            let _ = AttachThreadInput(current, foreground, false);
        }
        settled_foreground_window() == target
    }
}

/// There is no foreground window while activation moves between threads, so
/// wait briefly for the new one instead of treating that as a failed switch.
fn settled_foreground_window() -> HWND {
    let deadline = Instant::now() + FOREGROUND_SETTLE_TIMEOUT;
    loop {
        let foreground = unsafe { GetForegroundWindow() };
        if !foreground.is_invalid() || Instant::now() >= deadline {
            return foreground;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn caret_position(target: HWND) -> Option<POINT> {
    if target.is_invalid() {
        return None;
    }
    let native_caret = || unsafe {
        let thread = GetWindowThreadProcessId(target, None);
        if thread == 0 {
            return None;
        }
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(thread, &mut info).ok()?;
        if info.hwndCaret.is_invalid() || info.rcCaret.bottom <= info.rcCaret.top {
            return None;
        }
        let mut caret = POINT {
            x: info.rcCaret.right,
            y: info.rcCaret.bottom,
        };
        ClientToScreen(info.hwndCaret, &mut caret)
            .as_bool()
            .then_some(caret)
    };
    native_caret().or_else(|| unsafe {
        let mut accessible = std::ptr::null_mut();
        AccessibleObjectFromWindow(
            target,
            OBJID_CARET.0 as u32,
            &IAccessible::IID,
            &mut accessible,
        )
        .ok()?;
        if accessible.is_null() {
            return None;
        }
        let accessible = IAccessible::from_raw(accessible);
        let (mut x, mut y, mut width, mut height) = (0, 0, 0, 0);
        accessible
            .accLocation(
                &mut x,
                &mut y,
                &mut width,
                &mut height,
                &VARIANT::from(0i32),
            )
            .ok()?;
        (height > 0).then(|| POINT {
            x: x.saturating_add(width),
            y: y.saturating_add(height),
        })
    })
}

pub fn quick_paste_bounds(hwnd: HWND) -> Option<QuickPasteBounds> {
    unsafe {
        if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let dpi = GetDpiForWindow(hwnd).max(1);
        let unscale = |pixels: i32| (f64::from(pixels) * 96. / f64::from(dpi)).round() as u32;
        let width = unscale(rect.right - rect.left);
        let height = unscale(rect.bottom - rect.top);
        (width > 0 && height > 0).then_some(QuickPasteBounds {
            x: rect.left,
            y: rect.top,
            width,
            height,
        })
    }
}

fn fit_popup(anchor: POINT, width: i32, height: i32, area: RECT, center: bool) -> RECT {
    let width = width.clamp(1, (area.right - area.left).max(1));
    let height = height.clamp(1, (area.bottom - area.top).max(1));
    let (x, y) = if center {
        (anchor.x - width / 2, anchor.y - height / 2)
    } else {
        (anchor.x, anchor.y)
    };
    let left = x.clamp(area.left, (area.right - width).max(area.left));
    let top = y.clamp(area.top, (area.bottom - height).max(area.top));
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

pub fn place_quick_paste(hwnd: HWND, target: HWND, settings: QuickPasteSettings) {
    unsafe {
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let mut target_rect = RECT::default();
        let anchor = match settings.position {
            QuickPastePosition::Caret => caret_position(target),
            QuickPastePosition::Cursor => Some(POINT {
                x: cursor.x + 2,
                y: cursor.y + 2,
            }),
            QuickPastePosition::Previous => Some(settings.bounds.map_or(
                POINT { x: 300, y: 300 },
                |bounds| POINT {
                    x: bounds.x,
                    y: bounds.y,
                },
            )),
        };
        let anchor_for_monitor = anchor.or_else(|| {
            (!target.is_invalid()
                && GetWindowRect(target, &mut target_rect).is_ok()
                && target_rect.right > target_rect.left
                && target_rect.bottom > target_rect.top)
                .then(|| rect_center(target_rect))
        });
        let monitor = MonitorFromPoint(
            anchor_for_monitor.unwrap_or(cursor),
            MONITOR_DEFAULTTONEAREST,
        );
        let mut monitor_info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut monitor_info).as_bool() {
            return;
        }
        let (mut dpi, mut dpi_y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let scale =
            |pixels: u32, dpi: u32| (f64::from(pixels) * f64::from(dpi) / 96.).round() as i32;
        let width = scale(
            settings.bounds.map_or(300, |bounds| bounds.width.max(200)),
            dpi,
        );
        let height = scale(
            settings.bounds.map_or(300, |bounds| bounds.height.max(160)),
            dpi_y,
        );
        let rect = fit_popup(
            anchor_for_monitor.unwrap_or_else(|| rect_center(monitor_info.rcWork)),
            width,
            height,
            monitor_info.rcWork,
            anchor.is_none(),
        );
        let _ = SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

fn rect_center(rect: RECT) -> POINT {
    POINT {
        x: rect.left + (rect.right - rect.left) / 2,
        y: rect.top + (rect.bottom - rect.top) / 2,
    }
}

pub fn style_quick_paste(hwnd: HWND, settings: QuickPasteSettings) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let taskbar = if settings.show_in_taskbar {
            WS_EX_APPWINDOW
        } else {
            WS_EX_TOOLWINDOW
        };
        let opacity = settings.opacity();
        let layered = if opacity < u8::MAX {
            WS_EX_LAYERED.0 as isize
        } else {
            0
        };
        let taskbar_mask = (WS_EX_APPWINDOW | WS_EX_TOOLWINDOW).0 as isize;
        let next =
            (style & !(taskbar_mask | WS_EX_LAYERED.0 as isize)) | taskbar.0 as isize | layered;
        if next != style {
            let refresh_taskbar =
                (style & taskbar_mask) != taskbar.0 as isize && IsWindowVisible(hwnd).as_bool();
            let minimized = IsIconic(hwnd).as_bool();
            if refresh_taskbar {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
            if refresh_taskbar {
                let _ = ShowWindow(
                    hwnd,
                    if minimized {
                        SW_SHOWMINNOACTIVE
                    } else {
                        SW_SHOWNA
                    },
                );
            }
        }
        if layered != 0 {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), opacity, LWA_ALPHA);
        }
        if (style & WS_EX_TOPMOST.0 as isize != 0) != settings.always_on_top {
            let z_order = if settings.always_on_top {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            let _ = SetWindowPos(
                hwnd,
                Some(z_order),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }
}

pub fn show_quick_paste(hwnd: HWND, placement: Option<(HWND, QuickPasteSettings)>) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        if let Some((target, settings)) = placement {
            place_quick_paste(hwnd, target, settings);
        }
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
    }
    focus_window(hwnd);
}

/// Drags `clip` out of `window` with the shell's drag image, offering its
/// formats the way they are put on the clipboard, plus `file_drop` as
/// `CF_HDROP` when given. Half a second into the drag, once the cursor has
/// left the window, the window is hidden so the drop target behind it can be
/// reached, as in original Ditto.
pub fn drag_out(window: HWND, clip: &Formats, file_drop: Option<&[u8]>) -> Result<DragOutcome> {
    const DRAG_TIMER_MS: u32 = 500;
    let formats = FORMATS
        .get()
        .context("Clipboard formats are not registered.")?;
    unsafe {
        let object: IDataObject = SHCreateDataObject(None, None, None::<&IDataObject>)?;
        let set = |id: u32, data: &[u8]| -> windows::core::Result<()> {
            if id == formats.upload_to_cloud || id == formats.include_in_history {
                return Ok(());
            }
            set_drag_data(&object, id, data)
        };
        formats.publish(clip, set)?;
        if let Some(data) = file_drop {
            set_drag_data(&object, FILE_DROP, data)?;
        }
        DRAG_WINDOW.set(Some(window));
        DRAG_HIDDEN.set(false);
        let timer = SetTimer(None, 0, DRAG_TIMER_MS, Some(hide_dragging_window));
        let result = SHDoDragDrop(Some(window), &object, None::<&IDropSource>, DROPEFFECT_COPY);
        if timer != 0 {
            let _ = KillTimer(None, timer);
        }
        DRAG_WINDOW.set(None);
        let hidden = DRAG_HIDDEN.replace(false);
        let effect = result?;
        Ok(DragOutcome {
            dropped: effect != DROPEFFECT_NONE,
            hidden,
        })
    }
}

fn set_drag_data(object: &IDataObject, format: u32, data: &[u8]) -> windows::core::Result<()> {
    let Ok(format) = u16::try_from(format) else {
        return Ok(());
    };
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1))?;
        let destination = GlobalLock(memory).cast::<u8>();
        if destination.is_null() {
            let error = Error::from_thread();
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
        destination.copy_from_nonoverlapping(data.as_ptr(), data.len());
        let _ = GlobalUnlock(memory);
        let format = FORMATETC {
            cfFormat: format,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: memory },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        // With `fRelease` the data object owns the memory once this succeeds.
        let result = object.SetData(&format, &medium, true);
        if result.is_err() {
            let _ = GlobalFree(Some(memory));
        }
        result
    }
}

unsafe extern "system" fn hide_dragging_window(_: HWND, _: u32, timer: usize, _: u32) {
    let Some(window) = DRAG_WINDOW.get() else {
        return;
    };
    unsafe {
        let mut cursor = POINT::default();
        let mut bounds = RECT::default();
        if GetCursorPos(&mut cursor).is_ok()
            && GetWindowRect(window, &mut bounds).is_ok()
            && !PtInRect(&bounds, cursor).as_bool()
        {
            let _ = ShowWindow(window, SW_HIDE);
            DRAG_WINDOW.set(None);
            DRAG_HIDDEN.set(true);
            let _ = KillTimer(None, timer);
        }
    }
}

/// The names of the formats on the clipboard now that can be saved, sorted,
/// for the Add Supported Type list.
pub fn current_clipboard_types() -> Vec<String> {
    let mut names = Vec::new();
    unsafe {
        if OpenClipboard(None).is_err() {
            return names;
        }
        let mut id = EnumClipboardFormats(0);
        while id != 0 {
            let name = match standard_type_name(id) {
                Some(name) => Some(name.to_owned()),
                None => {
                    let mut buffer = [0u16; 256];
                    let length = GetClipboardFormatNameW(id, &mut buffer);
                    usize::try_from(length)
                        .ok()
                        .filter(|&length| length > 0)
                        .map(|length| String::from_utf16_lossy(&buffer[..length]))
                }
            };
            if let Some(name) = name.filter(|name| can_save_type(name))
                && !names.contains(&name)
            {
                names.push(name);
            }
            id = EnumClipboardFormats(id);
        }
        let _ = CloseClipboard();
    }
    names.sort();
    names
}

pub fn report_startup_error(error: &anyhow::Error) {
    crate::log_error!("Ditto could not start: {error:#}");
    report_message(None, &format!("{error:#}"), true);
}

pub fn report_message(owner: Option<HWND>, message: &str, error: bool) {
    let message: Vec<u16> = message.encode_utf16().chain([0]).collect();
    let icon = if error {
        MB_ICONERROR
    } else {
        MB_ICONINFORMATION
    };
    unsafe {
        let owner = owner.filter(|window| IsWindow(Some(*window)).as_bool());
        MessageBoxW(
            owner,
            PCWSTR(message.as_ptr()),
            w!("Ditto"),
            icon | MB_SETFOREGROUND,
        );
    }
}

pub fn choose_legacy_database(
    owner: HWND,
    initial_folder: Option<&Path>,
    title: &str,
    filter_ditto: &str,
    filter_all: &str,
) -> Result<Option<PathBuf>> {
    choose_database_file(
        owner,
        initial_folder,
        title,
        (filter_ditto, "*.db"),
        filter_all,
    )
}

pub fn choose_database_file(
    owner: HWND,
    initial_folder: Option<&Path>,
    title: &str,
    (filter_name, pattern): (&str, &str),
    filter_all: &str,
) -> Result<Option<PathBuf>> {
    let initial_folder: Option<Vec<u16>> =
        initial_folder.map(|path| path.as_os_str().encode_wide().chain([0]).collect());
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let filter: Vec<u16> = format!("{filter_name}\0{pattern}\0{filter_all}\0*.*\0\0")
        .encode_utf16()
        .collect();
    let mut file = vec![0u16; 32_768];
    let mut picker = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrInitialDir: initial_folder
            .as_ref()
            .map_or(PCWSTR::null(), |folder| PCWSTR(folder.as_ptr())),
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut picker) }.as_bool() {
        let end = file
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(file.len());
        return Ok(Some(OsString::from_wide(&file[..end]).into()));
    }
    let error = unsafe { CommDlgExtendedError() };
    ensure!(
        error.0 == 0,
        "Could not open the database picker (error {:#x})",
        error.0
    );
    Ok(None)
}

pub fn choose_backup_destination(
    owner: HWND,
    title: &str,
    filter_sqlite: &str,
) -> Result<Option<PathBuf>> {
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let filter: Vec<u16> = format!("{filter_sqlite}\0*.sqlite3\0\0")
        .encode_utf16()
        .collect();
    let mut file = vec![0u16; 32_768];
    let mut picker = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrDefExt: w!("sqlite3"),
        Flags: OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut picker) }.as_bool() {
        let end = file
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(file.len());
        return Ok(Some(OsString::from_wide(&file[..end]).into()));
    }
    let error = unsafe { CommDlgExtendedError() };
    ensure!(
        error.0 == 0,
        "Could not choose the backup destination (error {:#x})",
        error.0
    );
    Ok(None)
}

/// Asks where to save a file, offering one filter per `(name, pattern)` and
/// appending `default_extension` when the name has none.
pub fn choose_save_file(
    owner: HWND,
    title: &str,
    filters: &[(String, &str)],
    default_extension: &str,
) -> Result<Option<PathBuf>> {
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let mut filter = String::new();
    for (name, pattern) in filters {
        filter.push_str(name);
        filter.push('\0');
        filter.push_str(pattern);
        filter.push('\0');
    }
    filter.push('\0');
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let extension: Vec<u16> = default_extension.encode_utf16().chain([0]).collect();
    let mut file = vec![0u16; 32_768];
    let mut picker = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrDefExt: PCWSTR(extension.as_ptr()),
        Flags: OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut picker) }.as_bool() {
        let end = file
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(file.len());
        return Ok(Some(OsString::from_wide(&file[..end]).into()));
    }
    let error = unsafe { CommDlgExtendedError() };
    ensure!(
        error.0 == 0,
        "Could not open the save dialog (error {:#x})",
        error.0
    );
    Ok(None)
}

fn send(event: Event) {
    EVENTS.with_borrow(|sender| {
        if let Some(sender) = sender {
            let _ = sender.try_send(event);
        }
    });
}

fn clipboard_source() -> String {
    unsafe {
        GetClipboardOwner()
            .ok()
            .and_then(window_executable)
            .or_else(|| window_executable(GetForegroundWindow()))
            .unwrap_or_default()
    }
}

pub(crate) fn window_executable(window: HWND) -> Option<String> {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut path = vec![0; 32768];
        let mut len = path.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        result.ok()?;
        let name = path[..len as usize]
            .rsplit(|unit| *unit == u16::from(b'\\'))
            .next()?;
        Some(String::from_utf16_lossy(name))
    }
}

extern "system" fn window_proc(window: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match message {
        WM_CLIPBOARDUPDATE => {
            clipboard_changed(window);
        }
        WM_TIMER if wp.0 == CAPTURE_TIMER => capture(window),
        WM_TIMER if wp.0 == BUFFER_TIMER => finish_buffer_action(window, true),
        WM_TIMER if wp.0 == COPY_SAVE_TIMER => finish_copy_and_save(window),
        WM_TIMER if wp.0 == MANUAL_SAVE_TIMER => finish_manual_save(window),
        WM_HOTKEY => {
            if let Some((_, hotkey, action)) = REGISTERED_HOTKEYS
                .with_borrow(|keys| keys.iter().find(|(id, _, _)| wp.0 == *id as usize).copied())
            {
                send(Event::Hotkey(foreground_target(), hotkey, action));
            }
        }
        TRAY_CALLBACK if wp.0 == TRAY_ID as usize => match lp.0 as u32 {
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => TRAY_TARGET.set(foreground_target()),
            WM_LBUTTONUP => send(Event::Show(TRAY_TARGET.get())),
            WM_RBUTTONUP => tray_menu(window, TRAY_TARGET.get()),
            NIN_BALLOONUSERCLICK => {
                if let Some(url) = UPDATE_URL.take() {
                    open_web_page(&url);
                }
            }
            NIN_BALLOONTIMEOUT => {
                UPDATE_URL.take();
            }
            _ => {}
        },
        message if message == TASKBAR_CREATED.get() && message != 0 && SHOW_TRAY_ICON.get() => {
            if let Some((_, hotkey, _)) = REGISTERED_HOTKEYS.with_borrow(|keys| {
                keys.iter()
                    .find(|(_, _, action)| *action == ShortcutAction::Show)
                    .copied()
            }) {
                let _ = add_tray(window, hotkey);
            }
        }
        _ => return unsafe { DefWindowProcW(window, message, wp, lp) },
    }
    LRESULT(0)
}

fn cancel_automatic(window: HWND) {
    CAPTURE_QUEUE.with_borrow_mut(|queue| queue.automatic = None);
    let _ = unsafe { KillTimer(Some(window), CAPTURE_TIMER) };
}

fn clipboard_changed(window: HWND) {
    let sequence = unsafe { GetClipboardSequenceNumber() };
    if LAST_CAPTURE.get() == Some(sequence) {
        return;
    }
    let buffer_pending = is_buffer_capture(sequence);
    if !buffer_pending {
        if !CAPTURE_QUEUE.with_borrow(|queue| queue.connected)
            || COPY_SAVE.get().is_some()
            || MANUAL_SAVE
                .get()
                .is_some_and(|(pending, _, _)| pending == sequence)
        {
            LAST_CAPTURE.set(Some(sequence));
            return;
        }
        if unsafe { GetClipboardOwner() }.ok() == Some(window) {
            cancel_automatic(window);
            LAST_CAPTURE.set(Some(sequence));
            return;
        }
    }
    let source = clipboard_source();
    if !buffer_pending && !CAPTURE_FILTERS.with_borrow(|filters| filters.allows_source(&source)) {
        cancel_automatic(window);
        LAST_CAPTURE.set(Some(sequence));
        return;
    }
    if buffer_pending {
        BUFFER_RETRIES.set(CAPTURE_ATTEMPTS);
        if try_capture_buffer(window, sequence).is_err() {
            unsafe { SetTimer(Some(window), BUFFER_TIMER, 35, None) };
        }
        return;
    }
    RETRIES.set(CAPTURE_ATTEMPTS);
    let delay = CAPTURE_OPTIONS.with_borrow(|options| options.delay_ms);
    cancel_automatic(window);
    CAPTURE_QUEUE.with_borrow_mut(|queue| queue.schedule(sequence, source, Instant::now(), delay));
    if delay == 0 {
        capture(window);
    } else {
        unsafe { SetTimer(Some(window), CAPTURE_TIMER, delay, None) };
    }
}

fn is_buffer_capture(sequence: u32) -> bool {
    BUFFER_ACTION.with_borrow(|action| {
        matches!(
            action, Some(BufferAction::Capture { sequence: original, .. }) if sequence != *original
        )
    })
}

fn try_capture_buffer(window: HWND, sequence: u32) -> windows::core::Result<()> {
    let result = Clipboard::open(window).map(|clipboard| {
        let formats = clipboard.read(window)?;
        LAST_CAPTURE.set(Some(unsafe { GetClipboardSequenceNumber() }));
        if is_buffer_capture(sequence)
            && let Some(BufferAction::Capture { slot, snapshot, .. }) = BUFFER_ACTION.take()
        {
            let _ = unsafe { KillTimer(Some(window), BUFFER_TIMER) };
            if let Err(error) = clipboard.restore(&snapshot) {
                crate::log_error!("Could not restore the clipboard: {error}");
            }
            Some(Event::BufferCapture(slot, formats))
        } else {
            None
        }
    });
    match result {
        Ok(Some(event)) => send(event),
        Ok(None) => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

fn capture(window: HWND) {
    let Some((sequence, source)) =
        CAPTURE_QUEUE.with_borrow_mut(|queue| queue.take_ready(Instant::now()))
    else {
        return;
    };
    let _ = unsafe { KillTimer(Some(window), CAPTURE_TIMER) };
    if unsafe { GetClipboardSequenceNumber() } != sequence || LAST_CAPTURE.get() == Some(sequence) {
        return;
    }
    match Clipboard::open(window) {
        Ok(clipboard) if unsafe { GetClipboardSequenceNumber() } == sequence => {
            emit_clipboard(window, &clipboard, &source, None);
        }
        Ok(_) => {}
        Err(_) if RETRIES.get() > 0 => {
            RETRIES.set(RETRIES.get() - 1);
            CAPTURE_QUEUE
                .with_borrow_mut(|queue| queue.schedule(sequence, source, Instant::now(), 35));
            unsafe { SetTimer(Some(window), CAPTURE_TIMER, 35, None) };
        }
        Err(_) => {}
    }
}

fn emit_clipboard(
    window: HWND,
    clipboard: &Clipboard,
    source: &str,
    group: Option<GroupCaptureTarget>,
) {
    let formats = clipboard.read(window);
    LAST_CAPTURE.set(Some(unsafe { GetClipboardSequenceNumber() }));
    if let Some(formats) = formats
        && !formats.get(&Format::UnicodeText).is_some_and(|text| {
            CAPTURE_FILTERS.with_borrow(|filters| {
                filters.excludes_text(source, &String::from_utf8_lossy(text))
            })
        })
    {
        send(match group {
            Some(group) => Event::GroupCapture(group, formats),
            None => Event::Clipboard(formats),
        });
    }
}

fn request_manual_save(window: HWND, group: Option<GroupCaptureTarget>) {
    cancel_automatic(window);
    MANUAL_SAVE.set(Some((
        unsafe { GetClipboardSequenceNumber() },
        CAPTURE_ATTEMPTS,
        group,
    )));
    finish_manual_save(window);
}

fn finish_manual_save(window: HWND) {
    let _ = unsafe { KillTimer(Some(window), MANUAL_SAVE_TIMER) };
    let Some((sequence, retries, group)) = MANUAL_SAVE.take() else {
        return;
    };
    match Clipboard::open(window) {
        Ok(clipboard) if unsafe { GetClipboardSequenceNumber() } == sequence => {
            emit_clipboard(window, &clipboard, "", group);
        }
        Ok(_) => {}
        Err(_) if retries > 0 => {
            MANUAL_SAVE.set(Some((sequence, retries - 1, group)));
            unsafe { SetTimer(Some(window), MANUAL_SAVE_TIMER, 35, None) };
        }
        Err(_) => send(Event::ManualSaveFailed),
    }
}

fn finish_copy_and_save(window: HWND) {
    let Some(CopySave {
        sequence,
        due: Some(due),
        group,
    }) = COPY_SAVE.get()
    else {
        return;
    };
    if Instant::now() < due {
        return;
    }
    let _ = unsafe { KillTimer(Some(window), COPY_SAVE_TIMER) };
    COPY_SAVE.set(None);
    if unsafe { GetClipboardSequenceNumber() } != sequence {
        request_manual_save(window, group);
    }
}

fn finish_buffer_action(window: HWND, retry: bool) {
    let _ = unsafe { KillTimer(Some(window), BUFFER_TIMER) };
    if retry
        && BUFFER_ACTION.with_borrow(|action| matches!(action, Some(BufferAction::Capture { .. })))
    {
        let sequence = unsafe { GetClipboardSequenceNumber() };
        if is_buffer_capture(sequence)
            && try_capture_buffer(window, sequence).is_err()
            && BUFFER_RETRIES.get() > 0
        {
            BUFFER_RETRIES.set(BUFFER_RETRIES.get() - 1);
            unsafe { SetTimer(Some(window), BUFFER_TIMER, 35, None) };
            return;
        }
        BUFFER_ACTION.take();
        return;
    }
    let Some(BufferAction::Restore { snapshot, attempts }) = BUFFER_ACTION.take() else {
        return;
    };
    match Clipboard::open(window) {
        Ok(clipboard) => {
            if unsafe { GetClipboardOwner() }.ok() == Some(window)
                && let Err(error) = clipboard.restore(&snapshot)
            {
                crate::log_error!("Could not restore the clipboard: {error}");
            }
        }
        Err(_) if retry && attempts > 0 => {
            BUFFER_ACTION.replace(Some(BufferAction::Restore {
                snapshot,
                attempts: attempts - 1,
            }));
            unsafe { SetTimer(Some(window), BUFFER_TIMER, 35, None) };
        }
        Err(error) => crate::log_error!("Could not restore the clipboard: {error}"),
    }
}

pub fn play_copy_sound() {
    let _ = unsafe { MessageBeep(MB_OK) };
}

struct Clipboard;

#[derive(Clone, Copy)]
struct ClipboardFormats {
    ditto: u32,
    exclude_from_monitoring: u32,
    include_in_history: u32,
    upload_to_cloud: u32,
    html: u32,
    rtf: u32,
    png: u32,
}

impl ClipboardFormats {
    const PASTE_ORDER: [Format; 6] = [
        Format::Html,
        Format::Rtf,
        Format::Png,
        Format::Dib,
        Format::FileDrop,
        Format::UnicodeText,
    ];

    fn register() -> Result<Self> {
        fn register(name: PCWSTR) -> Result<u32> {
            let format = unsafe { RegisterClipboardFormatW(name) };
            if format == 0 {
                return Err(Error::from_thread().into());
            }
            Ok(format)
        }
        Ok(Self {
            ditto: register(w!("Clipboard Viewer Ignore"))?,
            exclude_from_monitoring: register(w!("ExcludeClipboardContentFromMonitorProcessing"))?,
            include_in_history: register(w!("CanIncludeInClipboardHistory"))?,
            upload_to_cloud: register(w!("CanUploadToCloudClipboard"))?,
            html: register(w!("HTML Format"))?,
            rtf: register(w!("Rich Text Format"))?,
            png: register(w!("PNG"))?,
        })
    }

    fn id(self, format: &Format) -> u32 {
        match format {
            Format::UnicodeText => UNICODE_TEXT,
            Format::Rtf => self.rtf,
            Format::FileDrop => FILE_DROP,
            Format::Dib => DIB,
            Format::Html => self.html,
            Format::Png => self.png,
            Format::Other(_) => unreachable!(),
        }
    }

    fn should_ignore(self) -> bool {
        unsafe {
            IsClipboardFormatAvailable(self.ditto).is_ok()
                || IsClipboardFormatAvailable(self.exclude_from_monitoring).is_ok()
                || (IsClipboardFormatAvailable(self.include_in_history).is_ok()
                    && GetClipboardData(self.include_in_history)
                        .ok()
                        .and_then(|handle| {
                            with_clipboard_buffer(handle, |source, bytes| {
                                bytes >= size_of::<u32>() && source.cast::<u32>().read() == 0
                            })
                        })
                        .unwrap_or(false))
        }
    }

    /// Reads each of the `types` chosen on the Supported Types page.
    fn collect(self, types: &[Format], mut read: impl FnMut(u32) -> Option<Vec<u8>>) -> Formats {
        types
            .iter()
            .filter_map(|format| {
                let id = match format {
                    Format::Other(name) => other_clipboard_id(name).filter(|id| {
                        ![
                            self.ditto,
                            self.exclude_from_monitoring,
                            self.upload_to_cloud,
                            self.include_in_history,
                        ]
                        .contains(id)
                    })?,
                    known => self.id(known),
                };
                let format = format.clone();
                let data = read(id)?;
                if format == Format::UnicodeText {
                    let units: Vec<u16> = data
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .copied()
                        .map(u16::from_le_bytes)
                        .collect();
                    return decode_text(&units).map(|text| (format, text.into_bytes()));
                }
                (!data.is_empty()).then_some((format, data))
            })
            .collect()
    }

    fn publish(
        self,
        clip: &Formats,
        mut publish: impl FnMut(u32, &[u8]) -> windows::core::Result<()>,
    ) -> windows::core::Result<()> {
        let opt_out = 0u32.to_le_bytes();
        publish(self.upload_to_cloud, &opt_out)?;
        publish(self.include_in_history, &opt_out)?;
        for (format, data) in clip {
            if let Format::Other(name) = format
                && !data.is_empty()
                && let Some(id) = other_clipboard_id(name)
                && ![
                    self.ditto,
                    self.exclude_from_monitoring,
                    self.upload_to_cloud,
                    self.include_in_history,
                ]
                .contains(&id)
            {
                publish(id, data)?;
            }
        }
        for format in Self::PASTE_ORDER {
            let Some(data) = clip.get(&format) else {
                continue;
            };
            if format == Format::UnicodeText {
                let text = String::from_utf8_lossy(data);
                let utf16: Vec<u8> = text
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect();
                publish(self.id(&format), &utf16)?;
            } else if !data.is_empty() {
                publish(self.id(&format), data)?;
            }
        }
        Ok(())
    }
}

fn other_clipboard_id(name: &str) -> Option<u32> {
    Some(match name {
        "CF_TEXT" => 1,
        "CF_SYLK" => 4,
        "CF_DIF" => 5,
        "CF_TIFF" => 6,
        "CF_OEMTEXT" => 7,
        "CF_PENDATA" => 10,
        "CF_RIFF" => 11,
        "CF_WAVE" => 12,
        "CF_LOCALE" => 16,
        "CF_DIBV5" => 17,
        "CF_DSPTEXT" => 0x81,
        "CF_BITMAP" | "CF_METAFILEPICT" | "CF_PALETTE" | "CF_ENHMETAFILE" | "CF_OWNERDISPLAY"
        | "CF_DSPBITMAP" | "CF_DSPMETAFILEPICT" | "CF_DSPENHMETAFILE" => return None,
        _ if name.is_empty() || name.contains('\0') => return None,
        _ => {
            let name: Vec<_> = name.encode_utf16().chain([0]).collect();
            let id = unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) };
            return (id != 0).then_some(id);
        }
    })
}

impl Clipboard {
    fn open(window: HWND) -> windows::core::Result<Self> {
        unsafe { OpenClipboard(Some(window))? };
        Ok(Self)
    }

    fn read(&self, listener: HWND) -> Option<Formats> {
        unsafe {
            let formats = FORMATS.get()?;
            let clip = if GetClipboardOwner().ok() == Some(listener) || formats.should_ignore() {
                Formats::new()
            } else {
                let types = CAPTURE_OPTIONS.with_borrow(CaptureSettings::supported_formats);
                formats.collect(&types, |id| {
                    IsClipboardFormatAvailable(id).ok()?;
                    let handle = GetClipboardData(id).ok()?;
                    with_clipboard_buffer(handle, |source, bytes| {
                        slice::from_raw_parts(source, bytes).to_vec()
                    })
                })
            };
            (!clip.is_empty()).then_some(clip)
        }
    }

    fn snapshot(&self) -> Snapshot {
        let mut snapshot = Vec::new();
        unsafe {
            let mut id = EnumClipboardFormats(0);
            while id != 0 {
                // GDI objects and metafiles are handles, not HGLOBAL data.
                if !matches!(id, 2 | 3 | 9 | 14 | 0x82 | 0x83 | 0x8e | 0x300..=0x3ff)
                    && let Ok(handle) = GetClipboardData(id)
                    && let Some(data) = with_clipboard_buffer(handle, |source, bytes| {
                        slice::from_raw_parts(source, bytes).to_vec()
                    })
                {
                    snapshot.push((id, data));
                }
                id = EnumClipboardFormats(id);
            }
        }
        snapshot
    }

    fn restore(&self, snapshot: &Snapshot) -> windows::core::Result<()> {
        unsafe { EmptyClipboard()? };
        for (id, data) in snapshot {
            Self::set_data(*id, data)?;
        }
        Ok(())
    }

    fn write(&self, clip: &Formats, formats: ClipboardFormats) -> windows::core::Result<()> {
        unsafe { EmptyClipboard()? };
        formats.publish(clip, Self::set_data)
    }

    fn set_data(format: u32, data: &[u8]) -> windows::core::Result<()> {
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
            let result = (|| {
                let destination = GlobalLock(memory).cast::<u8>();
                if destination.is_null() {
                    return Err(Error::from_thread());
                }
                destination.copy_from_nonoverlapping(data.as_ptr(), data.len());
                let _ = GlobalUnlock(memory);
                SetClipboardData(format, Some(HANDLE(memory.0)))?;
                Ok(())
            })();
            if result.is_err() {
                let _ = GlobalFree(Some(memory));
            }
            result
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn plain_text_from_snapshot(snapshot: &[(u32, Vec<u8>)]) -> Option<Formats> {
    const ANSI_TEXT: u32 = 1; // CF_TEXT
    let mut plain = Formats::new();
    for (id, data) in snapshot {
        match *id {
            UNICODE_TEXT => {
                let units: Vec<u16> = data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .collect();
                if let Some(text) = decode_text(&units) {
                    plain.insert(Format::UnicodeText, text.into_bytes());
                }
            }
            ANSI_TEXT if !data.is_empty() => {
                plain.insert(Format::Other("CF_TEXT".into()), data.clone());
            }
            _ => {}
        }
    }
    if !plain.is_empty() {
        return Some(plain);
    }
    let files = snapshot
        .iter()
        .find_map(|(id, data)| (*id == FILE_DROP).then_some(data.as_slice()))
        .and_then(crate::preview::file_paths)?;
    let mut text = String::new();
    for path in files {
        if !std::path::Path::new(&path).is_dir() {
            text.push_str(&path);
            text.push_str("\r\n");
        }
    }
    if text.is_empty() {
        return None;
    }
    plain.insert(Format::UnicodeText, text.into_bytes());
    Some(plain)
}

fn with_clipboard_buffer<T>(handle: HANDLE, read: impl FnOnce(*const u8, usize) -> T) -> Option<T> {
    unsafe {
        let memory = HGLOBAL(handle.0);
        let bytes = GlobalSize(memory);
        let source = GlobalLock(memory).cast::<u8>();
        if source.is_null() {
            return None;
        }
        let result = read(source, bytes);
        let _ = GlobalUnlock(memory);
        Some(result)
    }
}

fn decode_text(units: &[u16]) -> Option<String> {
    let end = units.iter().position(|&unit| unit == 0)?;
    (end > 0).then(|| String::from_utf16_lossy(&units[..end]))
}

/// Opens an https page in the default browser.
fn open_web_page(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(url.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        crate::log_error!("Could not open the release page");
    }
}

fn tray_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: TRAY_ID,
        ..Default::default()
    }
}

fn set_tray_appearance(data: &mut NOTIFYICONDATAW, hotkey: Hotkey) {
    let connected = CAPTURE_QUEUE.with_borrow(|queue| queue.connected);
    let icon_id = if connected { 1 } else { 2 };
    if let Ok(icon) = unsafe {
        GetModuleHandleW(None)
            .and_then(|module| {
                LoadIconW(
                    Some(HINSTANCE(module.0)),
                    PCWSTR(std::ptr::without_provenance(icon_id)),
                )
            })
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
    } {
        data.uFlags |= NIF_ICON;
        data.hIcon = icon;
    }
    let disconnected = TRAY_LABELS.with_borrow(|labels| labels.disconnected.clone());
    let tip = if connected {
        format!("Ditto — {hotkey}")
    } else {
        format!("Ditto {disconnected} — {hotkey}")
    };
    data.uFlags |= NIF_TIP;
    for (slot, unit) in data.szTip.iter_mut().zip(tip.encode_utf16()) {
        *slot = unit;
    }
}

fn add_tray(window: HWND, hotkey: Hotkey) -> Result<()> {
    let mut data = tray_data(window);
    data.uFlags = NIF_MESSAGE;
    data.uCallbackMessage = TRAY_CALLBACK;
    set_tray_appearance(&mut data, hotkey);
    if !unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool() {
        bail!("Shell_NotifyIconW(NIM_ADD) failed");
    }
    Ok(())
}

fn tray_menu(window: HWND, target: HWND) {
    let labels = TRAY_LABELS.with_borrow(Clone::clone);
    let show: Vec<u16> = labels.show_quick_paste.encode_utf16().chain([0]).collect();
    let options: Vec<u16> = labels.options.encode_utf16().chain([0]).collect();
    let import_legacy: Vec<u16> = labels.import_legacy.encode_utf16().chain([0]).collect();
    let import_clips: Vec<u16> = labels.import_clips.encode_utf16().chain([0]).collect();
    let quit: Vec<u16> = labels.quit.encode_utf16().chain([0]).collect();
    let capture_label = if CAPTURE_QUEUE.with_borrow(|queue| queue.connected) {
        labels.disconnect
    } else {
        labels.connect
    };
    let capture: Vec<u16> = capture_label.encode_utf16().chain([0]).collect();
    let save: Vec<u16> = labels.save_current.encode_utf16().chain([0]).collect();
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let mut cursor = POINT::default();
        if AppendMenuW(menu, MF_STRING, SHOW as usize, PCWSTR(show.as_ptr())).is_ok()
            && AppendMenuW(
                menu,
                MF_STRING,
                TOGGLE_CAPTURE as usize,
                PCWSTR(capture.as_ptr()),
            )
            .is_ok()
            && AppendMenuW(
                menu,
                MF_STRING,
                SAVE_CURRENT as usize,
                PCWSTR(save.as_ptr()),
            )
            .is_ok()
            && AppendMenuW(menu, MF_STRING, OPTIONS as usize, PCWSTR(options.as_ptr())).is_ok()
            && AppendMenuW(
                menu,
                MF_STRING,
                IMPORT_CLIPS as usize,
                PCWSTR(import_clips.as_ptr()),
            )
            .is_ok()
            && AppendMenuW(
                menu,
                MF_STRING,
                IMPORT_LEGACY as usize,
                PCWSTR(import_legacy.as_ptr()),
            )
            .is_ok()
            && AppendMenuW(menu, MF_STRING, QUIT as usize, PCWSTR(quit.as_ptr())).is_ok()
            && GetCursorPos(&mut cursor).is_ok()
        {
            let _ = SetForegroundWindow(window);
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                cursor.x,
                cursor.y,
                None,
                window,
                None,
            );
            let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
            match command.0 as u32 {
                SHOW => send(Event::Show(target)),
                TOGGLE_CAPTURE => send(Event::ToggleCapture),
                SAVE_CURRENT => send(Event::SaveCurrent),
                OPTIONS => send(Event::OpenOptions),
                IMPORT_CLIPS => send(Event::ImportClips(window)),
                IMPORT_LEGACY => send(Event::ChooseLegacyDatabase(window)),
                QUIT => send(Event::Quit),
                _ => {}
            }
        }
        let _ = DestroyMenu(menu);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_capture_waits_for_the_newest_update_and_pause_drops_it() {
        let now = Instant::now();
        let mut queue = CaptureQueue::default();
        queue.schedule(1, "paused.exe".into(), now, 0);
        assert!(queue.take_ready(now).is_none());
        queue.set_connected(true);
        queue.schedule(2, "old.exe".into(), now, 100);
        queue.schedule(3, "new.exe".into(), now + Duration::from_millis(50), 100);
        assert!(queue.take_ready(now + Duration::from_millis(100)).is_none());
        assert_eq!(
            queue.take_ready(now + Duration::from_millis(150)),
            Some((3, "new.exe".into()))
        );
        queue.schedule(4, "pending.exe".into(), now, 100);
        queue.set_connected(false);
        queue.set_connected(true);
        assert!(queue.take_ready(now + Duration::from_millis(100)).is_none());
        queue.schedule(5, "immediate.exe".into(), now, 0);
        assert_eq!(queue.take_ready(now), Some((5, "immediate.exe".into())));
    }

    #[test]
    fn fits_popup_to_work_area_including_negative_monitor_coordinates() {
        let area = RECT {
            left: -1200,
            top: 20,
            right: 0,
            bottom: 800,
        };
        assert_eq!(
            fit_popup(POINT { x: -20, y: 790 }, 300, 300, area, false),
            RECT {
                left: -300,
                top: 500,
                right: 0,
                bottom: 800
            }
        );
        assert_eq!(
            fit_popup(POINT { x: -600, y: 410 }, 300, 300, area, true),
            RECT {
                left: -750,
                top: 260,
                right: -450,
                bottom: 560
            }
        );
        assert_eq!(fit_popup(POINT::default(), 1500, 1000, area, false), area);
    }

    fn registered_formats() -> ClipboardFormats {
        ClipboardFormats::register().unwrap()
    }

    #[test]
    fn unicode_text_uses_first_terminator_and_ignores_buffer_padding() {
        let text = "한글🚀\r\nsecond line";
        let units: Vec<u16> = text.encode_utf16().chain([0, 65, 66]).collect();
        assert_eq!(decode_text(&units).as_deref(), Some(text));
        assert_eq!(decode_text(&[0, 65]), None);
        assert_eq!(decode_text(&[65, 66]), None);
    }

    #[test]
    fn paste_sets_both_dword_opt_outs_before_the_text() {
        let formats = registered_formats();
        let clip = Formats::from([(Format::UnicodeText, "é".as_bytes().to_vec())]);
        let mut published = Vec::new();
        formats
            .publish(&clip, |format, data| {
                published.push((format, data.to_vec()));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            published,
            [
                (formats.upload_to_cloud, vec![0; 4]),
                (formats.include_in_history, vec![0; 4]),
                (UNICODE_TEXT, vec![0xe9, 0, 0, 0])
            ]
        );

        published.clear();
        let result = formats.publish(&clip, |format, data| {
            published.push((format, data.to_vec()));
            if format == formats.include_in_history {
                Err(windows::Win32::Foundation::E_FAIL.into())
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(
            published,
            [
                (formats.upload_to_cloud, vec![0; 4]),
                (formats.include_in_history, vec![0; 4])
            ]
        );
    }

    #[test]
    fn collects_and_republishes_every_native_format() {
        let formats = registered_formats();
        let native = [
            (formats.html, b"HTML\0".as_slice()),
            (formats.rtf, b"RTF\0".as_slice()),
            (formats.png, b"png".as_slice()),
            (DIB, b"dib".as_slice()),
            (FILE_DROP, b"drop".as_slice()),
            (UNICODE_TEXT, b"x\0\0\0".as_slice()),
        ];
        let types = CaptureSettings::default().supported_formats();
        let clip = formats.collect(&types, |id| {
            native
                .iter()
                .find(|(format, _)| *format == id)
                .map(|(_, data)| data.to_vec())
        });
        assert_eq!(clip.len(), native.len());
        assert_eq!(clip[&Format::UnicodeText], b"x");
        let mut published = Vec::new();
        formats
            .publish(&clip, |id, data| {
                published.push((id, data.to_vec()));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            &published[2..],
            &native.map(|(id, data)| (id, data.to_vec()))
        );
    }

    #[test]
    fn captures_rich_data_without_unicode_text() {
        let formats = registered_formats();
        let types = CaptureSettings::default().supported_formats();
        let clip = formats.collect(&types, |id| {
            (id == formats.html).then(|| b"HTML\0".to_vec())
        });
        assert_eq!(clip, Formats::from([(Format::Html, b"HTML\0".to_vec())]));
    }

    #[test]
    fn collects_only_the_supported_types() {
        let formats = registered_formats();
        let custom = "DittoRust.SupportedTypeTest";
        let custom_id = other_clipboard_id(custom).unwrap();
        let read = |id: u32| match id {
            1 => Some(b"ansi\0".to_vec()),
            UNICODE_TEXT => Some(b"x\0\0\0".to_vec()),
            DIB => Some(b"dib".to_vec()),
            id if id == custom_id => Some(b"custom".to_vec()),
            _ => None,
        };
        let settings = CaptureSettings {
            supported_types: vec!["CF_TEXT".into(), custom.into(), "CF_UNICODETEXT".into()],
            ..Default::default()
        };
        let clip = formats.collect(&settings.supported_formats(), read);
        assert_eq!(
            clip,
            Formats::from([
                (Format::Other("CF_TEXT".into()), b"ansi\0".to_vec()),
                (Format::Other(custom.into()), b"custom".to_vec()),
                (Format::UnicodeText, b"x".to_vec()),
            ])
        );
        let defaults = formats.collect(&CaptureSettings::default().supported_formats(), read);
        assert!(!defaults.contains_key(&Format::Other("CF_TEXT".into())));
        assert!(defaults.contains_key(&Format::Dib));
    }

    #[test]
    fn republishes_imported_registered_formats_and_handle_free_native_formats() {
        let custom = "DittoRust.ImportTest";
        let custom_id = other_clipboard_id(custom).unwrap();
        let clip = Formats::from([
            (Format::Other(custom.into()), b"custom".to_vec()),
            (Format::Other("CF_TEXT".into()), b"ansi\0".to_vec()),
            (
                Format::Other("CF_BITMAP".into()),
                b"not a bitmap handle".to_vec(),
            ),
            (Format::Other("Empty format".into()), vec![]),
        ]);
        let mut published = Vec::new();
        let formats = registered_formats();
        formats
            .publish(&clip, |id, data| {
                published.push((id, data.to_vec()));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            &published[2..],
            &[(1, b"ansi\0".to_vec()), (custom_id, b"custom".to_vec())]
        );
    }

    #[test]
    fn plain_text_snapshot_strips_rich_formats_and_formats_file_drops() {
        let utf16: Vec<u8> = "Hello 한글"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let snapshot = vec![
            (0xc001, b"<b>Hello</b>".to_vec()),
            (UNICODE_TEXT, utf16),
            (1, b"Hello\0".to_vec()),
        ];
        let plain = plain_text_from_snapshot(&snapshot).unwrap();
        assert_eq!(plain.len(), 2);
        assert_eq!(plain[&Format::UnicodeText], "Hello 한글".as_bytes());
        assert_eq!(plain[&Format::Other("CF_TEXT".into())], b"Hello\0");

        let mut drop_bytes = Vec::new();
        drop_bytes.extend_from_slice(&20u32.to_le_bytes()); // pFiles
        drop_bytes.extend_from_slice(&[0u8; 12]); // pt + fNC
        drop_bytes.extend_from_slice(&1u32.to_le_bytes()); // fWide = TRUE
        for unit in "C:\\a.txt\0C:\\b.txt\0\0".encode_utf16() {
            drop_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let drop_plain = plain_text_from_snapshot(&[(FILE_DROP, drop_bytes)]).unwrap();
        assert_eq!(
            drop_plain[&Format::UnicodeText],
            b"C:\\a.txt\r\nC:\\b.txt\r\n"
        );

        assert!(plain_text_from_snapshot(&[(DIB, b"img".to_vec())]).is_none());
    }
}
