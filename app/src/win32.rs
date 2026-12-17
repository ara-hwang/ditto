use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::slice;

use anyhow::{Context, Result, bail, ensure};
use async_channel::Sender;
use windows::Win32::Foundation::{
    GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::{
    DataExchange::*,
    LibraryLoader::GetModuleHandleW,
    Memory::*,
    Threading::{AttachThreadInput, GetCurrentThreadId},
};
use windows::Win32::UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*};
use windows::core::{Error, PCWSTR, w};

const CLASS: PCWSTR = w!("DittoRustClipboardListener");
const UNICODE_TEXT: u32 = 13; // CF_UNICODETEXT
const HOTKEY: i32 = 1;
const TRAY_ID: u32 = 1;
const TRAY_CALLBACK: u32 = WM_APP + 1;
const CAPTURE_TIMER: usize = 1;
const CAPTURE_ATTEMPTS: u8 = 10;
const SHOW: u32 = 1;
const QUIT: u32 = 2;

pub enum Event {
    Clipboard(String),
    Show(HWND),
    Quit,
}

thread_local! {
    static EVENTS: RefCell<Option<Sender<Event>>> = const { RefCell::new(None) };
    static FORMATS: Cell<Option<ClipboardFormats>> = const { Cell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static LAST_CAPTURE: Cell<Option<u32>> = const { Cell::new(None) };
    static RETRIES: Cell<u8> = const { Cell::new(0) };
    static TRAY_TARGET: Cell<HWND> = Cell::new(HWND::default());
}

pub struct Listener {
    window: HWND,
    instance: HINSTANCE,
}

impl Listener {
    pub fn new(sender: Sender<Event>) -> Result<Self> {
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
            FORMATS.set(Some(ClipboardFormats::register()?));
            LAST_CAPTURE.set(None);
            TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            RegisterHotKey(
                Some(window),
                HOTKEY,
                MOD_CONTROL | MOD_NOREPEAT,
                VK_OEM_3.0.into(),
            )
            .context(
                "Could not register Ctrl+`; close another Ditto instance or free the shortcut",
            )?;
            AddClipboardFormatListener(window).context("Could not monitor the clipboard")?;
            add_tray(window).context("Could not add the Ditto system tray icon")?;
            Ok(listener)
        }
    }

    pub fn paste(&self, target: HWND, text: &str) -> Result<()> {
        unsafe {
            ensure!(
                !target.is_invalid() && IsWindow(Some(target)).as_bool(),
                "The previous window is no longer available."
            );
            let formats = FORMATS
                .get()
                .context("Clipboard formats are not registered.")?;
            let clipboard = Clipboard::open(self.window).context("The clipboard is busy.")?;
            clipboard.write(text, formats)?;
            drop(clipboard);

            ensure!(
                focus_window(target),
                "Windows did not restore the previous window. The clip is on the clipboard."
            );
            let inputs = [
                key(VK_CONTROL, KEYBD_EVENT_FLAGS::default()),
                key(VIRTUAL_KEY(b'V'.into()), KEYBD_EVENT_FLAGS::default()),
                key(VIRTUAL_KEY(b'V'.into()), KEYEVENTF_KEYUP),
                key(VK_CONTROL, KEYEVENTF_KEYUP),
            ];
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
            let _ = UnregisterHotKey(Some(self.window), HOTKEY);
            let _ = DestroyWindow(self.window);
            let _ = UnregisterClassW(CLASS, Some(self.instance));
        }
    }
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
    let message: Vec<u16> = format!("{error:#}").encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(None, PCWSTR(message.as_ptr()), w!("Ditto"), MB_ICONERROR);
    }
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
        WM_HOTKEY if wp.0 == HOTKEY as usize => send(Event::Show(foreground_target())),
        TRAY_CALLBACK if wp.0 == TRAY_ID as usize => match lp.0 as u32 {
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => TRAY_TARGET.set(foreground_target()),
            WM_LBUTTONUP => send(Event::Show(TRAY_TARGET.get())),
            WM_RBUTTONUP => tray_menu(window, TRAY_TARGET.get()),
            _ => {}
        },
        message if message == TASKBAR_CREATED.get() && message != 0 => {
            let _ = add_tray(window);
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
    if let Ok(Some(text)) = result {
        send(Event::Clipboard(text));
    }
}

struct Clipboard;

#[derive(Clone, Copy)]
struct ClipboardFormats {
    ditto: u32,
    exclude_from_monitoring: u32,
    include_in_history: u32,
    upload_to_cloud: u32,
}

impl ClipboardFormats {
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
        })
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

    fn publish_text(
        self,
        text: &str,
        mut publish: impl FnMut(u32, &[u8]) -> windows::core::Result<()>,
    ) -> windows::core::Result<()> {
        let opt_out = 0u32.to_le_bytes();
        publish(self.upload_to_cloud, &opt_out)?;
        publish(self.include_in_history, &opt_out)?;
        let utf16: Vec<u8> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        publish(UNICODE_TEXT, &utf16)
    }
}

impl Clipboard {
    fn open(window: HWND) -> windows::core::Result<Self> {
        unsafe { OpenClipboard(Some(window))? };
        Ok(Self)
    }

    fn read(&self, listener: HWND) -> Option<String> {
        unsafe {
            let sequence = GetClipboardSequenceNumber();
            if LAST_CAPTURE.get() == Some(sequence) {
                return None;
            }
            let text = if GetClipboardOwner().ok() == Some(listener)
                || IsClipboardFormatAvailable(UNICODE_TEXT).is_err()
                || FORMATS.get().is_some_and(ClipboardFormats::should_ignore)
            {
                None
            } else {
                GetClipboardData(UNICODE_TEXT).ok().and_then(read_text)
            };
            LAST_CAPTURE.set(Some(GetClipboardSequenceNumber()));
            text
        }
    }

    fn write(&self, text: &str, formats: ClipboardFormats) -> windows::core::Result<()> {
        unsafe { EmptyClipboard()? };
        formats.publish_text(text, Self::set_data)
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

fn read_text(handle: HANDLE) -> Option<String> {
    with_clipboard_buffer(handle, |source, bytes| unsafe {
        decode_text(slice::from_raw_parts(
            source.cast::<u16>(),
            bytes / size_of::<u16>(),
        ))
    })?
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

fn add_tray(window: HWND) -> Result<()> {
    let mut data = tray_data(window);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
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
    for (slot, unit) in data.szTip.iter_mut().zip("Ditto — Ctrl+`".encode_utf16()) {
        *slot = unit;
    }
    if !unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool() {
        bail!("Shell_NotifyIconW(NIM_ADD) failed");
    }
    Ok(())
}

fn tray_menu(window: HWND, target: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let mut cursor = POINT::default();
        if AppendMenuW(menu, MF_STRING, SHOW as usize, w!("Show Quick Paste")).is_ok()
            && AppendMenuW(menu, MF_STRING, QUIT as usize, w!("Quit Ditto")).is_ok()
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
                QUIT => send(Event::Quit),
                _ => {}
            }
        }
        let _ = DestroyMenu(menu);
    }
}

#[cfg(test)]
mod tests {
    use super::{ClipboardFormats, UNICODE_TEXT, decode_text};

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
        let formats = ClipboardFormats {
            ditto: 1,
            exclude_from_monitoring: 2,
            include_in_history: 3,
            upload_to_cloud: 4,
        };
        let mut published = Vec::new();
        formats
            .publish_text("é", |format, data| {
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
        let result = formats.publish_text("é", |format, data| {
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
}
