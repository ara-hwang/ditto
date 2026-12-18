use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use crate::Formats;

use serde::{Deserialize, Serialize};

use crate::capture::{CaptureSettings, MAX_CAPTURE_DELAY_MS};
use crate::keybindings::QuickPasteBindings;
use crate::paste::{DEFAULT_REVERSE, DEFAULT_SEPARATOR};
use crate::paste_keys::PasteKeySettings;
use crate::search::SearchOptions;

#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
pub struct HotkeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Hotkey {
    pub modifiers: HotkeyModifiers,
    pub vk: u16,
}

impl Default for Hotkey {
    fn default() -> Self {
        Self {
            modifiers: HotkeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            vk: 0xC0,
        }
    }
}

impl Hotkey {
    pub(crate) fn packed(self) -> u16 {
        let mods = self.modifiers;
        self.vk
            | (u16::from(mods.shift) << 8)
            | (u16::from(mods.ctrl) << 9)
            | (u16::from(mods.alt) << 10)
            | (u16::from(mods.win) << 11)
    }

    pub(crate) fn from_packed(value: u16) -> Option<Self> {
        let hotkey = Self {
            vk: value & 0xff,
            modifiers: HotkeyModifiers {
                shift: value & 0x100 != 0,
                ctrl: value & 0x200 != 0,
                alt: value & 0x400 != 0,
                win: value & 0x800 != 0,
            },
        };
        hotkey.is_valid().then_some(hotkey)
    }

    pub fn is_valid(self) -> bool {
        let mods = self.modifiers;
        (mods.ctrl || mods.alt || mods.shift || mods.win) && is_valid_global_vk(self.vk)
    }
}

pub(crate) fn is_valid_global_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x08..=0x09
            | 0x0C..=0x0D
            | 0x13
            | 0x1B
            | 0x20..=0x28
            | 0x2C..=0x2E
            | 0x30..=0x39
            | 0x41..=0x5A
            | 0x60..=0x87
            | 0xBA..=0xC0
            | 0xDB..=0xDF
            | 0xE2
    )
}

pub(crate) fn is_valid_action_vk(vk: u16) -> bool {
    is_valid_global_vk(vk) || vk == 0x5D
}

pub(crate) fn format_modifiers(mods: HotkeyModifiers, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    for (enabled, name) in [
        (mods.ctrl, "Ctrl+"),
        (mods.alt, "Alt+"),
        (mods.shift, "Shift+"),
        (mods.win, "Win+"),
    ] {
        if enabled {
            f.write_str(name)?;
        }
    }
    Ok(())
}

pub(crate) fn format_vk(vk: u16, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0C => "Clear",
        0x0D => "Enter",
        0x13 => "Pause",
        0x1B => "Esc",
        0x20 => "Space",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2C => "Print Screen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x30..=0x39 | 0x41..=0x5A => return write!(f, "{}", vk as u8 as char),
        0x5D => "Apps",
        0x60..=0x69 => return write!(f, "Numpad {}", vk - 0x60),
        0x6A => "Numpad *",
        0x6B => "Numpad +",
        0x6C => "Numpad Separator",
        0x6D => "Numpad -",
        0x6E => "Numpad .",
        0x6F => "Numpad /",
        0x70..=0x87 => return write!(f, "F{}", vk - 0x70 + 1),
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        0xE2 => "OEM 102",
        _ => return write!(f, "VK {vk:#04X}"),
    })
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        format_modifiers(self.modifiers, f)?;
        format_vk(self.vk, f)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Settings {
    pub hotkey: Hotkey,
    pub activate_hotkeys: [Option<Hotkey>; 2],
    pub text_only_paste_hotkey: Option<Hotkey>,
    pub position_hotkeys: [Option<Hotkey>; POSITION_COUNT],
    pub move_position_clip_to_top: bool,
    pub position_hotkeys_use_current_group: bool,
    pub send_paste_on_position_hotkeys: bool,
    pub copy_buffers: [CopyBufferSettings; BUFFER_COUNT],
    pub start_with_windows: bool,
    pub max_saved_copies_enabled: bool,
    pub max_saved_copies: u32,
    pub expire_after_enabled: bool,
    pub expire_after_days: u32,
    pub prompt_when_deleting_clips: bool,
    pub multi_paste_separator: String,
    pub multi_paste_reverse: bool,
    pub send_paste_after_selection: bool,
    pub update_order_on_paste: bool,
    pub update_order_on_ctrl_c: bool,
    pub save_multi_paste: bool,
    pub slugify_separator: String,
    pub language: Option<String>,
    pub theme: Option<String>,
    pub max_clip_size_bytes: u32,
    pub automatic_backups: bool,
    #[serde(default)]
    pub database_path: Option<String>,
    pub search: SearchOptions,
    pub capture: CaptureSettings,
    pub quick_paste: QuickPasteSettings,
    pub paste_keys: PasteKeySettings,
    pub last_toggled_group: Option<i64>,
    pub quick_paste_bindings: QuickPasteBindings,
    /// Program used to compare two clips; empty finds an installed one.
    pub diff_app: String,
    /// Web search address; `%s` becomes the clip's text.
    pub web_search_url: String,
    /// Translation address; `%s` becomes the clip's text.
    pub translate_url: String,
    /// QR code site; the clip's text goes after it. Empty shows the QR code
    /// in Ditto.
    pub qr_code_url: String,
    /// Offers dragged text and image clips as files too, like original
    /// Ditto's "Add file drop when dragging clips".
    pub file_drop_on_drag: bool,
    /// Keeps the history database encrypted with a key protected for the
    /// Windows user. Applied when Ditto starts.
    pub encrypt_history: bool,
    /// Looks for a newer Ditto release on GitHub once a day.
    pub check_for_updates: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickPastePosition {
    #[default]
    Caret,
    Cursor,
    Previous,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct QuickPasteBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct QuickPasteSettings {
    pub position: QuickPastePosition,
    pub bounds: Option<QuickPasteBounds>,
    pub always_on_top: bool,
    pub transparency_enabled: bool,
    pub transparency_percent: u8,
    pub keep_on_deactivate: bool,
    pub show_tray_icon: bool,
    pub show_in_taskbar: bool,
    pub hide_taskbar_icon_on_close: bool,
}

impl Default for QuickPasteSettings {
    fn default() -> Self {
        Self {
            position: QuickPastePosition::Caret,
            bounds: None,
            always_on_top: false,
            transparency_enabled: false,
            transparency_percent: 14,
            keep_on_deactivate: false,
            show_tray_icon: true,
            show_in_taskbar: false,
            hide_taskbar_icon_on_close: true,
        }
    }
}

impl QuickPasteSettings {
    pub const MAX_TRANSPARENCY: u8 = 99;

    pub fn opacity(self) -> u8 {
        if self.transparency_enabled {
            (255 - u16::from(self.transparency_percent.min(Self::MAX_TRANSPARENCY)) * 255 / 100)
                as u8
        } else {
            255
        }
    }

    pub fn hides_on_deactivate(self) -> bool {
        !self.always_on_top && !self.keep_on_deactivate
    }

    pub fn minimizes_on_close(self) -> bool {
        self.show_in_taskbar && !self.hide_taskbar_icon_on_close
    }
}

pub const POSITION_COUNT: usize = 10;
pub const BUFFER_COUNT: usize = 5;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct CopyBufferSettings {
    pub copy: Option<Hotkey>,
    pub paste: Option<Hotkey>,
    pub cut: Option<Hotkey>,
    pub play_sound: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: Hotkey::default(),
            activate_hotkeys: [None; 2],
            text_only_paste_hotkey: None,
            position_hotkeys: [None; POSITION_COUNT],
            move_position_clip_to_top: false,
            position_hotkeys_use_current_group: false,
            send_paste_on_position_hotkeys: true,
            copy_buffers: [CopyBufferSettings::default(); BUFFER_COUNT],
            start_with_windows: false,
            max_saved_copies_enabled: false,
            max_saved_copies: 500,
            expire_after_enabled: false,
            expire_after_days: 5,
            prompt_when_deleting_clips: true,
            multi_paste_separator: DEFAULT_SEPARATOR.into(),
            multi_paste_reverse: DEFAULT_REVERSE,
            send_paste_after_selection: true,
            update_order_on_paste: true,
            update_order_on_ctrl_c: false,
            save_multi_paste: false,
            slugify_separator: "-".into(),
            language: None,
            theme: None,
            max_clip_size_bytes: 0,
            automatic_backups: true,
            database_path: None,
            search: SearchOptions::default(),
            capture: CaptureSettings::default(),
            quick_paste: QuickPasteSettings::default(),
            paste_keys: PasteKeySettings::default(),
            last_toggled_group: None,
            quick_paste_bindings: QuickPasteBindings::default(),
            diff_app: String::new(),
            web_search_url: crate::share::DEFAULT_WEB_SEARCH_URL.into(),
            translate_url: crate::share::DEFAULT_TRANSLATE_URL.into(),
            qr_code_url: String::new(),
            file_drop_on_drag: true,
            encrypt_history: false,
            check_for_updates: true,
        }
    }
}

impl Settings {
    pub fn allows_clip(&self, formats: &Formats) -> bool {
        self.max_clip_size_bytes == 0
            || formats
                .values()
                .all(|bytes| bytes.len() <= self.max_clip_size_bytes as usize)
    }

    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let data = match fs::read(path) {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let settings: Self = serde_json::from_slice(&data)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        self.validate()?;
        let path = path.as_ref();
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer_pretty(&mut temp, self)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    }

    fn validate(&self) -> io::Result<()> {
        self.paste_keys.validate()?;
        if !self.hotkey.is_valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The Quick Paste shortcut must include a modifier and a non-modifier key.",
            ));
        }
        if self
            .activate_hotkeys
            .iter()
            .copied()
            .chain([self.text_only_paste_hotkey])
            .chain(self.position_hotkeys.iter().copied())
            .chain(
                self.copy_buffers
                    .iter()
                    .flat_map(|buffer| [buffer.copy, buffer.paste, buffer.cut]),
            )
            .chain([self.capture.save_current, self.capture.copy_and_save])
            .flatten()
            .any(|hotkey| !hotkey.is_valid())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid activation, plain-text paste, position, copy buffer, or capture shortcut.",
            ));
        }
        if let Err(message) = self.quick_paste_bindings.validate() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        if self.capture.delay_ms > MAX_CAPTURE_DELAY_MS
            || self.capture.copy_and_save_delay_ms > MAX_CAPTURE_DELAY_MS
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid capture delay.",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_settings_use_original_defaults() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let settings = Settings::load(directory.path().join("settings.json"))?;
        assert_eq!(settings.hotkey.to_string(), "Ctrl+`");
        assert!(settings.hotkey.is_valid());
        assert!(!settings.start_with_windows);
        assert!(!settings.max_saved_copies_enabled);
        assert_eq!(settings.max_saved_copies, 500);
        assert!(!settings.expire_after_enabled);
        assert_eq!(settings.expire_after_days, 5);
        assert!(settings.prompt_when_deleting_clips);
        assert_eq!(settings.multi_paste_separator, "[LF]");
        assert!(settings.multi_paste_reverse);
        assert_eq!(settings.max_clip_size_bytes, 0);
        assert!(settings.automatic_backups);
        assert_eq!(settings.language, None);
        assert_eq!(settings.theme, None);
        Ok(())
    }

    #[test]
    fn clip_size_limit_checks_each_format_and_zero_is_unlimited() {
        use crate::Format;

        let mut formats =
            Formats::from([(Format::UnicodeText, vec![0; 4]), (Format::Rtf, vec![0; 4])]);
        let limit = Settings {
            max_clip_size_bytes: 4,
            ..Settings::default()
        };
        assert!(limit.allows_clip(&formats));
        formats.insert(Format::Dib, vec![0; 5]);
        assert!(!limit.allows_clip(&formats));
        assert!(Settings::default().allows_clip(&formats));
    }

    #[test]
    fn round_trips_and_replaces_settings() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("settings.json");
        Settings::default().save(&path)?;
        let settings = Settings {
            hotkey: Hotkey {
                modifiers: HotkeyModifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                vk: b'V'.into(),
            },
            activate_hotkeys: [
                Some(Hotkey {
                    modifiers: HotkeyModifiers {
                        alt: true,
                        ..Default::default()
                    },
                    vk: b'D'.into(),
                }),
                None,
            ],
            text_only_paste_hotkey: Some(Hotkey {
                modifiers: HotkeyModifiers {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                },
                vk: b'V'.into(),
            }),
            start_with_windows: true,
            max_saved_copies_enabled: true,
            max_saved_copies: 12,
            expire_after_enabled: true,
            expire_after_days: 2,
            prompt_when_deleting_clips: false,
            multi_paste_separator: " | [lf] ".into(),
            multi_paste_reverse: false,
            send_paste_after_selection: false,
            update_order_on_paste: false,
            update_order_on_ctrl_c: true,
            save_multi_paste: true,
            slugify_separator: "__".into(),
            language: Some("Korean".into()),
            theme: Some("Nord".into()),
            max_clip_size_bytes: 128,
            automatic_backups: false,
            database_path: Some(r"%LOCALAPPDATA%\DittoRust\alternate.sqlite3".into()),
            search: SearchOptions {
                full_text: true,
                mode: crate::search::SearchMode::Regex,
                ..SearchOptions::default()
            },
            position_hotkeys: [Some(Hotkey::default()); POSITION_COUNT],
            move_position_clip_to_top: true,
            position_hotkeys_use_current_group: true,
            send_paste_on_position_hotkeys: false,
            copy_buffers: [CopyBufferSettings {
                cut: Some(Hotkey::default()),
                ..Default::default()
            }; BUFFER_COUNT],
            capture: CaptureSettings {
                connected: false,
                delay_ms: 400,
                save_current: Some(Hotkey::default()),
                ..Default::default()
            },
            quick_paste: QuickPasteSettings {
                position: QuickPastePosition::Previous,
                bounds: Some(QuickPasteBounds {
                    x: -600,
                    y: 280,
                    width: 500,
                    height: 420,
                }),
                always_on_top: true,
                transparency_enabled: true,
                transparency_percent: 30,
                keep_on_deactivate: true,
                show_tray_icon: false,
                show_in_taskbar: true,
                hide_taskbar_icon_on_close: false,
            },
            paste_keys: PasteKeySettings::default(),
            last_toggled_group: Some(42),
            quick_paste_bindings: QuickPasteBindings::default(),
            diff_app: r"C:\Tools\WinMergeU.exe".into(),
            web_search_url: "https://duckduckgo.com/?q=%s".into(),
            translate_url: "https://papago.naver.com/?st=%s".into(),
            qr_code_url: "https://qr.example/?data=".into(),
            file_drop_on_drag: false,
            encrypt_history: true,
            check_for_updates: false,
        };
        settings.save(&path)?;
        assert_eq!(Settings::load(&path)?, settings);
        assert_eq!(settings.hotkey.to_string(), "Ctrl+Shift+V");
        Ok(())
    }

    #[test]
    fn quick_paste_defaults_and_window_behavior() -> io::Result<()> {
        let settings: Settings = serde_json::from_str("{}")?;
        assert_eq!(settings.database_path, None);
        let mut popup = settings.quick_paste;
        assert_eq!(popup.position, QuickPastePosition::Caret);
        assert_eq!(popup.bounds, None);
        assert!(popup.show_tray_icon);
        assert!(popup.hides_on_deactivate());
        assert!(!popup.minimizes_on_close());
        assert_eq!(popup.opacity(), 255);
        popup.always_on_top = true;
        assert!(!popup.hides_on_deactivate());
        popup.always_on_top = false;
        popup.keep_on_deactivate = true;
        assert!(!popup.hides_on_deactivate());
        popup.show_in_taskbar = true;
        assert!(!popup.minimizes_on_close());
        popup.hide_taskbar_icon_on_close = false;
        assert!(popup.minimizes_on_close());
        popup.transparency_enabled = true;
        assert_eq!(popup.opacity(), 220);
        popup.transparency_percent = u8::MAX;
        assert!(popup.opacity() > 0);
        Ok(())
    }

    #[test]
    fn settings_from_before_multi_paste_keep_the_original_defaults() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("settings.json");
        fs::write(&path, br#"{"start_with_windows":true}"#)?;
        let settings = Settings::load(&path)?;
        assert!(settings.start_with_windows);
        assert_eq!(settings.multi_paste_separator, "[LF]");
        assert!(settings.multi_paste_reverse);
        assert!(settings.send_paste_after_selection);
        assert!(settings.send_paste_on_position_hotkeys);
        assert!(settings.update_order_on_paste);
        assert!(!settings.update_order_on_ctrl_c);
        assert!(!settings.save_multi_paste);
        assert_eq!(settings.slugify_separator, "-");
        assert_eq!(settings.language, None);
        assert_eq!(settings.theme, None);
        assert_eq!(settings.capture, CaptureSettings::default());
        assert!(settings.file_drop_on_drag);
        Ok(())
    }

    #[test]
    fn validates_modifier_and_key_and_formats_function_keys() {
        let mut hotkey = Hotkey {
            modifiers: HotkeyModifiers::default(),
            vk: 0x70,
        };
        assert!(!hotkey.is_valid());
        hotkey.modifiers.alt = true;
        assert!(hotkey.is_valid());
        assert_eq!(hotkey.to_string(), "Alt+F1");
        for vk in [0, 0x10, 0x11, 0x12, 0x5B, 0xA0, 0xA5, u16::MAX] {
            hotkey.vk = vk;
            assert!(!hotkey.is_valid());
        }
    }

    #[test]
    fn reports_malformed_settings_and_preserves_file_on_failed_save() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("settings.json");
        fs::write(&path, "{")?;
        assert_eq!(
            Settings::load(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        Settings::default().save(&path)?;
        let invalid = Settings {
            hotkey: Hotkey {
                vk: 0,
                ..Hotkey::default()
            },
            ..Default::default()
        };
        assert_eq!(
            invalid.save(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(Settings::load(&path)?, Settings::default());
        Ok(())
    }
}
