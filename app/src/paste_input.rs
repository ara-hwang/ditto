use std::env;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt as _;
use std::thread;
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use ditto_core::paste_keys::{
    ALT, CTRL, MAX_ACTIVATION_DELAY_MS, MAX_KEY_DOWN_DELAY_MS, PasteAction, PasteKeySettings,
    SHIFT, Stroke, WIN, parse_sequence,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, HWND, WAIT_OBJECT_0};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::{
    DataExchange::GetClipboardSequenceNumber,
    Threading::{
        GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
    },
};
use windows::Win32::UI::{
    Input::KeyboardAndMouse::*,
    Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        ShellExecuteExW,
    },
    WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, SW_HIDE},
};
use windows::core::{PCWSTR, w};

use crate::language::Language;
use crate::win32::{focus_window, window_executable};

const HELPER_ARG: &str = "--elevated-clipboard-input";

struct InputRequest {
    target: HWND,
    pid: u32,
    activation: u32,
    hold: u32,
    clipboard_sequence: Option<u32>,
    strokes: Vec<Stroke>,
}

impl InputRequest {
    fn from_helper_args(args: &[&str]) -> Option<Self> {
        let [target, pid, activation, hold, clipboard_sequence, sequence] = *args else {
            return None;
        };
        let target = HWND(target.parse::<usize>().ok()? as *mut _);
        let pid = pid.parse().ok()?;
        let activation = activation.parse().ok()?;
        let hold = hold.parse().ok()?;
        if target.is_invalid()
            || pid == 0
            || activation > MAX_ACTIVATION_DELAY_MS
            || hold > MAX_KEY_DOWN_DELAY_MS
        {
            return None;
        }
        Some(Self {
            target,
            pid,
            activation,
            hold,
            clipboard_sequence: match clipboard_sequence {
                "-" => None,
                sequence => Some(sequence.parse().ok()?),
            },
            strokes: parse_sequence(sequence)
                .filter(|strokes| is_standard_clipboard_chord(strokes))?,
        })
    }

    fn target_exists(&self) -> bool {
        window_pid(self.target) == self.pid
    }

    fn send(&self) -> bool {
        thread::sleep(Duration::from_millis(self.activation.into()));
        let focused = || unsafe { GetForegroundWindow() } == self.target && self.target_exists();
        if !focused()
            || self
                .clipboard_sequence
                .is_some_and(|sequence| (unsafe { GetClipboardSequenceNumber() }) != sequence)
        {
            return false;
        }
        let release: Vec<_> = [
            VK_LSHIFT,
            VK_RSHIFT,
            VK_LCONTROL,
            VK_RCONTROL,
            VK_LMENU,
            VK_RMENU,
            VK_LWIN,
            VK_RWIN,
        ]
        .into_iter()
        .filter(|key| unsafe { GetAsyncKeyState(key.0.into()) } < 0)
        .map(|key| input(key, true))
        .collect();
        inject(&release)
            && self
                .strokes
                .iter()
                .all(|&stroke| focused() && send_stroke(stroke, self.hold))
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn elevated(process: HANDLE) -> windows::core::Result<bool> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token)? };
    let token = Handle(token);
    let mut elevation = TOKEN_ELEVATION::default();
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut 0,
        )?;
    }
    Ok(elevation.TokenIsElevated != 0)
}

fn window_pid(target: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(target, Some(&mut pid)) };
    pid
}

fn target_elevation(pid: u32) -> Option<bool> {
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map(Handle)
        .and_then(|process| elevated(process.0))
        .ok()
}

fn is_standard_clipboard_chord(strokes: &[Stroke]) -> bool {
    let [Stroke { modifiers, vk }] = *strokes else {
        return false;
    };
    matches!(
        (modifiers, VIRTUAL_KEY(vk)),
        (CTRL, VK_C | VK_X | VK_V | VK_INSERT) | (SHIFT, VK_DELETE | VK_INSERT)
    )
}

fn sequence_for_target(sequence: &str, action: PasteAction, elevation: Option<bool>) -> &str {
    if elevation == Some(false)
        || parse_sequence(sequence).is_some_and(|strokes| is_standard_clipboard_chord(&strokes))
    {
        sequence
    } else {
        match action {
            PasteAction::Copy => "^c",
            PasteAction::Cut => "^x",
            PasteAction::Paste => "^v",
        }
    }
}

pub fn send(
    target: HWND,
    action: PasteAction,
    settings: &PasteKeySettings,
    lang: &Language,
) -> Result<()> {
    let pid = window_pid(target);
    ensure!(pid != 0, "{}", lang.shortcut_target_unavailable());
    let name = window_executable(target).unwrap_or_default();
    let target_elevation = target_elevation(pid);
    let sequence = sequence_for_target(settings.sequence(action, &name), action, target_elevation);
    let strokes = parse_sequence(sequence)
        .ok_or_else(|| anyhow::anyhow!("{}", lang.shortcut_input_blocked()))?;
    let request = InputRequest {
        target,
        pid,
        activation: settings.activation_delay_ms,
        hold: settings.key_down_delay_ms,
        clipboard_sequence: matches!(action, PasteAction::Paste)
            .then(|| unsafe { GetClipboardSequenceNumber() }),
        strokes,
    };
    if target_elevation == Some(true)
        && matches!(elevated(unsafe { GetCurrentProcess() }), Ok(false))
    {
        ensure!(settings.elevated, "{}", lang.elevated_paste_disabled());
        return launch_helper(&request, sequence, lang);
    }
    ensure!(
        request.target_exists() && focus_window(target),
        "{}",
        lang.shortcut_target_unavailable()
    );
    ensure!(request.send(), "{}", lang.shortcut_input_blocked());
    Ok(())
}

fn launch_helper(request: &InputRequest, sequence: &str, lang: &Language) -> Result<()> {
    let exe: Vec<u16> = env::current_exe()
        .map_err(|_| anyhow::anyhow!("{}", lang.elevated_paste_failed()))?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let params: Vec<u16> = format!(
        "{HELPER_ARG} {} {} {} {} {} \"{}\"",
        request.target.0 as usize,
        request.pid,
        request.activation,
        request.hold,
        request
            .clipboard_sequence
            .map_or_else(|| "-".into(), |value| value.to_string()),
        sequence.trim()
    )
    .encode_utf16()
    .chain([0])
    .collect();
    let mut service = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(error) = unsafe { ShellExecuteExW(&mut service) } {
        if error.code() == ERROR_CANCELLED.to_hresult() {
            bail!("{}", lang.elevated_paste_cancelled());
        }
        bail!("{}", lang.elevated_paste_failed());
    }
    let process = Handle(service.hProcess);
    let mut exit_code = 1;
    ensure!(
        !process.0.is_invalid()
            && unsafe { WaitForSingleObject(process.0, 25_000) } == WAIT_OBJECT_0
            && unsafe { GetExitCodeProcess(process.0, &mut exit_code) }.is_ok()
            && exit_code == 0,
        "{}",
        lang.elevated_paste_failed()
    );
    Ok(())
}

pub fn run_helper() -> Option<bool> {
    let mut args = env::args_os().skip(1);
    if args.next()? != HELPER_ARG {
        return None;
    }
    let args: Vec<_> = args.collect();
    let request = args
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()
        .and_then(|args| InputRequest::from_helper_args(&args));
    Some(request.is_some_and(|request| {
        request.target_exists()
            && matches!(elevated(unsafe { GetCurrentProcess() }), Ok(true))
            && target_elevation(request.pid) == Some(true)
            && focus_window(request.target)
            && request.send()
    }))
}

fn send_stroke(stroke: Stroke, hold: u32) -> bool {
    let keys: Vec<_> = [
        (CTRL, VK_LCONTROL),
        (SHIFT, VK_LSHIFT),
        (ALT, VK_LMENU),
        (WIN, VK_LWIN),
    ]
    .into_iter()
    .filter_map(|(flag, key)| (stroke.modifiers & flag != 0).then_some(key))
    .chain([VIRTUAL_KEY(stroke.vk)])
    .collect();
    let mut down: Vec<_> = keys.iter().map(|&key| input(key, false)).collect();
    let up = keys.iter().rev().map(|&key| input(key, true));
    if hold == 0 {
        down.extend(up);
        if inject(&down) {
            return true;
        }
        inject(
            &keys
                .iter()
                .rev()
                .map(|&key| input(key, true))
                .collect::<Vec<_>>(),
        );
        return false;
    }
    let sent = inject(&down);
    if sent {
        thread::sleep(Duration::from_millis(hold.into()));
    }
    inject(&up.collect::<Vec<_>>()) && sent
}

fn inject(inputs: &[INPUT]) -> bool {
    inputs.is_empty()
        || unsafe { SendInput(inputs, size_of::<INPUT>() as i32) } == inputs.len() as u32
}

fn input(key: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS::default();
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if matches!(
        key,
        VK_PRIOR
            | VK_NEXT
            | VK_END
            | VK_HOME
            | VK_LEFT
            | VK_UP
            | VK_RIGHT
            | VK_DOWN
            | VK_INSERT
            | VK_DELETE
            | VK_SNAPSHOT
            | VK_RCONTROL
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_DIVIDE
    ) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_requires_one_bounded_request_for_an_explicit_target() {
        let mut args = ["1", "2", "100", "10", "42", "+{INSERT}"];
        let request = InputRequest::from_helper_args(&args).unwrap();
        assert_eq!(request.pid, 2);
        assert_eq!(request.clipboard_sequence, Some(42));
        assert_eq!(
            request.strokes,
            [Stroke {
                modifiers: SHIFT,
                vk: VK_INSERT.0
            }]
        );
        assert!(InputRequest::from_helper_args(&args[..5]).is_none());
        for (slot, invalid) in [
            (0, "0"),
            (1, "0"),
            (2, "5001"),
            (3, "1001"),
            (4, "x"),
            (5, "{APPACTIVATE x}"),
        ] {
            let previous = args[slot];
            args[slot] = invalid;
            assert!(InputRequest::from_helper_args(&args).is_none(), "{invalid}");
            args[slot] = previous;
        }
    }

    #[test]
    fn helper_accepts_only_one_standard_clipboard_chord() {
        let request =
            |sequence| InputRequest::from_helper_args(&["1", "2", "100", "10", "-", sequence]);
        for sequence in ["^c", "^x", "^v", "^{INSERT}", "+{DELETE}", "+{INSERT}"] {
            assert!(request(sequence).is_some(), "{sequence}");
        }
        for sequence in [
            "@r",
            "%{F4}",
            "^+v",
            "^c^v",
            "^{VKEY86 2}",
            "{INSERT}",
            "^a",
        ] {
            assert!(parse_sequence(sequence).is_some(), "{sequence}");
            assert!(request(sequence).is_none(), "{sequence}");
        }
    }

    #[test]
    fn custom_sequences_are_used_only_when_the_target_is_not_elevated() {
        for (action, fallback) in [
            (PasteAction::Copy, "^c"),
            (PasteAction::Cut, "^x"),
            (PasteAction::Paste, "^v"),
        ] {
            assert_eq!(sequence_for_target("^c^v", action, Some(false)), "^c^v");
            assert_eq!(sequence_for_target("^c^v", action, Some(true)), fallback);
            assert_eq!(sequence_for_target("^c^v", action, None), fallback);
        }
        assert_eq!(
            sequence_for_target("+{INSERT}", PasteAction::Paste, Some(true)),
            "+{INSERT}"
        );
    }
}
