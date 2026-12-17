use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::slice;

use anyhow::{Context, Result, bail, ensure};
use async_channel::Sender;
use ditto_core::{Format, Formats, Hotkey};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
    WPARAM,
};
use windows::Win32::System::{
    DataExchange::*,
    LibraryLoader::GetModuleHandleW,
    Memory::*,
    Registry::*,
    Threading::{AttachThreadInput, GetCurrentThreadId},
};
use windows::Win32::UI::{
    Controls::Dialogs::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*,
};
use windows::core::{Error, PCWSTR, PWSTR, w};

use crate::options::DatabaseAction;

const CLASS: PCWSTR = w!("DittoRustClipboardListener");
const UNICODE_TEXT: u32 = 13; // CF_UNICODETEXT
const DIB: u32 = 8; // CF_DIB
const FILE_DROP: u32 = 15; // CF_HDROP
const HOTKEY_IDS: [i32; 2] = [1, 2];
const TRAY_ID: u32 = 1;
const TRAY_CALLBACK: u32 = WM_APP + 1;
const CAPTURE_TIMER: usize = 1;
const CAPTURE_ATTEMPTS: u8 = 10;
const SHOW: u32 = 1;
const QUIT: u32 = 2;
const OPTIONS: u32 = 3;
const IMPORT_LEGACY: u32 = 4;

pub enum Event {
    Clipboard(Formats),
    Show(HWND),
    Hotkey(HWND, Hotkey),
    OpenOptions,
    HistoryChanged,
    ChooseLegacyDatabase(HWND),
    ImportLegacyDatabase(PathBuf, Option<HWND>),
    DatabaseMaintenance(DatabaseAction, HWND),
    AutomaticMaintenance,
    Quit,
}

#[derive(Clone, Debug)]
pub struct TrayLabels {
    pub show_quick_paste: String,
    pub options: String,
    pub import_legacy: String,
    pub quit: String,
}

impl Default for TrayLabels {
    fn default() -> Self {
        Self {
            show_quick_paste: "Show Quick Paste".into(),
            options: "Options...".into(),
            import_legacy: "Import Legacy Database...".into(),
            quit: "Quit Ditto".into(),
        }
    }
}

thread_local! {
    static EVENTS: RefCell<Option<Sender<Event>>> = const { RefCell::new(None) };
    static FORMATS: Cell<Option<ClipboardFormats>> = const { Cell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static LAST_CAPTURE: Cell<Option<u32>> = const { Cell::new(None) };
    static RETRIES: Cell<u8> = const { Cell::new(0) };
    static TRAY_TARGET: Cell<HWND> = Cell::new(HWND::default());
    static REGISTERED_HOTKEY: Cell<Option<(i32, Hotkey)>> = const { Cell::new(None) };
    static TRAY_LABELS: RefCell<TrayLabels> = RefCell::new(TrayLabels::default());
}

pub struct Listener {
    window: HWND,
    instance: HINSTANCE,
}

impl Listener {
    pub fn new(sender: Sender<Event>, hotkey: Hotkey, tray_labels: TrayLabels) -> Result<Self> {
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
            let listener = Self { window, instance };
            EVENTS.replace(Some(sender));
            TRAY_LABELS.replace(tray_labels);
            FORMATS.set(Some(ClipboardFormats::register()?));
            LAST_CAPTURE.set(None);
            TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            register_hotkey(window, HOTKEY_IDS[0], hotkey)?;
            REGISTERED_HOTKEY.set(Some((HOTKEY_IDS[0], hotkey)));
            AddClipboardFormatListener(window).context("Could not monitor the clipboard")?;
            add_tray(window, hotkey).context("Could not add the Ditto system tray icon")?;
            Ok(listener)
        }
    }

    pub fn update_tray_labels(&self, labels: TrayLabels) {
        TRAY_LABELS.replace(labels);
    }

    pub fn update_hotkey(&self, hotkey: Hotkey) -> Result<()> {
        let (previous_id, previous) = REGISTERED_HOTKEY
            .get()
            .context("No shortcut is registered")?;
        if hotkey == previous {
            return Ok(());
        }
        let id = if previous_id == HOTKEY_IDS[0] {
            HOTKEY_IDS[1]
        } else {
            HOTKEY_IDS[0]
        };
        register_hotkey(self.window, id, hotkey)?;
        unsafe {
            if let Err(error) = UnregisterHotKey(Some(self.window), previous_id) {
                let _ = UnregisterHotKey(Some(self.window), id);
                return Err(error).context("Could not release the previous shortcut");
            }
        }
        REGISTERED_HOTKEY.set(Some((id, hotkey)));
        let mut data = tray_data(self.window);
        set_tray_tip(&mut data, hotkey);
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        Ok(())
    }

    pub fn copy_clip(&self, clip: &Formats) -> Result<()> {
        let formats = FORMATS
            .get()
            .context("Clipboard formats are not registered.")?;
        let clipboard = Clipboard::open(self.window).context("The clipboard is busy.")?;
        Ok(clipboard.write(clip, formats)?)
    }

    pub fn paste(&self, target: HWND, clip: &Formats) -> Result<()> {
        unsafe {
            ensure!(
                !target.is_invalid() && IsWindow(Some(target)).as_bool(),
                "The previous window is no longer available."
            );
            self.copy_clip(clip)?;

            ensure!(
                focus_window(target),
                "Windows did not restore the previous window. The clip is on the clipboard."
            );
            let mut inputs = Vec::with_capacity(12);
            for modifier in [
                VK_LSHIFT,
                VK_RSHIFT,
                VK_LCONTROL,
                VK_RCONTROL,
                VK_LMENU,
                VK_RMENU,
                VK_LWIN,
                VK_RWIN,
            ] {
                if GetAsyncKeyState(modifier.0.into()) < 0 {
                    inputs.push(key(modifier, KEYEVENTF_KEYUP));
                }
            }
            inputs.extend([
                key(VK_CONTROL, KEYBD_EVENT_FLAGS::default()),
                key(VIRTUAL_KEY(b'V'.into()), KEYBD_EVENT_FLAGS::default()),
                key(VIRTUAL_KEY(b'V'.into()), KEYEVENTF_KEYUP),
                key(VK_CONTROL, KEYEVENTF_KEYUP),
            ]);
            ensure!(
                SendInput(&inputs, size_of::<INPUT>() as i32) == inputs.len() as u32,
                "Windows blocked the paste. The clip is on the clipboard."
            );
        }
        Ok(())
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            EVENTS.replace(None);
            let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(self.window));
            let _ = KillTimer(Some(self.window), CAPTURE_TIMER);
            let _ = RemoveClipboardFormatListener(self.window);
            if let Some((id, _)) = REGISTERED_HOTKEY.take() {
                let _ = UnregisterHotKey(Some(self.window), id);
            }
            let _ = DestroyWindow(self.window);
            let _ = UnregisterClassW(CLASS, Some(self.instance));
        }
    }
}

fn register_hotkey(window: HWND, id: i32, hotkey: Hotkey) -> Result<()> {
    ensure!(
        hotkey.is_valid(),
        "Choose a modifier and a non-modifier key"
    );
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
    unsafe { RegisterHotKey(Some(window), id, flags, hotkey.vk.into()) }.with_context(|| {
        format!("Could not register {hotkey}; Windows or another app may be using it")
    })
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
        if GetForegroundWindow() == target {
            return true;
        }

        let foreground = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let current = GetCurrentThreadId();
        if foreground != 0
            && foreground != current
            && AttachThreadInput(current, foreground, true).as_bool()
        {
            let _ = BringWindowToTop(target);
            let _ = SetForegroundWindow(target);
            let _ = AttachThreadInput(current, foreground, false);
        }
        GetForegroundWindow() == target
    }
}

pub fn report_startup_error(error: &anyhow::Error) {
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
    let initial_folder: Option<Vec<u16>> =
        initial_folder.map(|path| path.as_os_str().encode_wide().chain([0]).collect());
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let filter: Vec<u16> = format!("{filter_ditto}\0*.db\0{filter_all}\0*.*\0\0")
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

fn key(key: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn send(event: Event) {
    EVENTS.with_borrow(|sender| {
        if let Some(sender) = sender {
            let _ = sender.try_send(event);
        }
    });
}

extern "system" fn window_proc(window: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match message {
        WM_CLIPBOARDUPDATE => {
            RETRIES.set(CAPTURE_ATTEMPTS);
            capture(window);
        }
        WM_TIMER if wp.0 == CAPTURE_TIMER => capture(window),
        WM_HOTKEY => {
            if let Some((id, hotkey)) = REGISTERED_HOTKEY.get()
                && wp.0 == id as usize
            {
                send(Event::Hotkey(foreground_target(), hotkey));
            }
        }
        TRAY_CALLBACK if wp.0 == TRAY_ID as usize => match lp.0 as u32 {
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => TRAY_TARGET.set(foreground_target()),
            WM_LBUTTONUP => send(Event::Show(TRAY_TARGET.get())),
            WM_RBUTTONUP => tray_menu(window, TRAY_TARGET.get()),
            _ => {}
        },
        message if message == TASKBAR_CREATED.get() && message != 0 => {
            if let Some((_, hotkey)) = REGISTERED_HOTKEY.get() {
                let _ = add_tray(window, hotkey);
            }
        }
        _ => return unsafe { DefWindowProcW(window, message, wp, lp) },
    }
    LRESULT(0)
}

fn capture(window: HWND) {
    let result = Clipboard::open(window).map(|clipboard| clipboard.read(window));
    unsafe {
        let _ = KillTimer(Some(window), CAPTURE_TIMER);
        if result.is_err() && RETRIES.get() > 0 {
            RETRIES.set(RETRIES.get() - 1);
            SetTimer(Some(window), CAPTURE_TIMER, 35, None);
        }
    }
    if let Ok(Some(formats)) = result {
        send(Event::Clipboard(formats));
    }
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

    fn collect(self, mut read: impl FnMut(u32) -> Option<Vec<u8>>) -> Formats {
        Format::ALL
            .into_iter()
            .filter_map(|format| {
                let data = read(self.id(&format))?;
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
            let sequence = GetClipboardSequenceNumber();
            if LAST_CAPTURE.get() == Some(sequence) {
                return None;
            }
            let formats = FORMATS.get()?;
            let clip = if GetClipboardOwner().ok() == Some(listener) || formats.should_ignore() {
                Formats::new()
            } else {
                formats.collect(|id| {
                    IsClipboardFormatAvailable(id).ok()?;
                    let handle = GetClipboardData(id).ok()?;
                    with_clipboard_buffer(handle, |source, bytes| {
                        slice::from_raw_parts(source, bytes).to_vec()
                    })
                })
            };
            LAST_CAPTURE.set(Some(GetClipboardSequenceNumber()));
            (!clip.is_empty()).then_some(clip)
        }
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

fn tray_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: TRAY_ID,
        ..Default::default()
    }
}

fn set_tray_tip(data: &mut NOTIFYICONDATAW, hotkey: Hotkey) {
    data.uFlags |= NIF_TIP;
    for (slot, unit) in data
        .szTip
        .iter_mut()
        .zip(format!("Ditto — {hotkey}").encode_utf16())
    {
        *slot = unit;
    }
}

fn add_tray(window: HWND, hotkey: Hotkey) -> Result<()> {
    let mut data = tray_data(window);
    data.uFlags = NIF_MESSAGE | NIF_ICON;
    data.uCallbackMessage = TRAY_CALLBACK;
    data.hIcon = unsafe {
        let app_icon = GetModuleHandleW(None).ok().and_then(|module| {
            LoadIconW(
                Some(HINSTANCE(module.0)),
                PCWSTR(std::ptr::without_provenance(1)),
            )
            .ok()
        });
        match app_icon {
            Some(icon) => icon,
            None => LoadIconW(None, IDI_APPLICATION)?,
        }
    };
    set_tray_tip(&mut data, hotkey);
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
    let quit: Vec<u16> = labels.quit.encode_utf16().chain([0]).collect();
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let mut cursor = POINT::default();
        if AppendMenuW(menu, MF_STRING, SHOW as usize, PCWSTR(show.as_ptr())).is_ok()
            && AppendMenuW(menu, MF_STRING, OPTIONS as usize, PCWSTR(options.as_ptr())).is_ok()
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
                OPTIONS => send(Event::OpenOptions),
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

    fn registered_formats() -> ClipboardFormats {
        ClipboardFormats {
            ditto: 1,
            exclude_from_monitoring: 2,
            include_in_history: 3,
            upload_to_cloud: 4,
            html: 0xc000,
            rtf: 0xc001,
            png: 0xc002,
        }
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
                (4, vec![0; 4]),
                (3, vec![0; 4]),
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
        assert_eq!(published, [(4, vec![0; 4]), (3, vec![0; 4])]);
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
        let clip = formats.collect(|id| {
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
        let clip = formats.collect(|id| (id == formats.html).then(|| b"HTML\0".to_vec()));
        assert_eq!(clip, Formats::from([(Format::Html, b"HTML\0".to_vec())]));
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
        let mut formats = registered_formats();
        formats.include_in_history = 0xc100;
        formats.upload_to_cloud = 0xc101;
        formats.ditto = 0xc102;
        formats.exclude_from_monitoring = 0xc103;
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
}
