use std::io;

use serde::{Deserialize, Serialize};

pub const MAX_ACTIVATION_DELAY_MS: u32 = 5_000;
pub const MAX_KEY_DOWN_DELAY_MS: u32 = 1_000;
pub const MAX_RESTORE_DELAY_MS: u32 = 60_000;
const MAX_STROKES: usize = 16;

#[derive(Clone, Copy)]
pub enum PasteAction {
    Copy,
    Cut,
    Paste,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct KeySequences {
    pub copy: String,
    pub cut: String,
    pub paste: String,
}

impl KeySequences {
    pub fn get(&self, action: PasteAction) -> &str {
        match action {
            PasteAction::Copy => &self.copy,
            PasteAction::Cut => &self.cut,
            PasteAction::Paste => &self.paste,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        [&*self.copy, &*self.cut, &*self.paste].into_iter()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ExecutableKeys {
    pub executable: String,
    pub keys: KeySequences,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PasteKeySettings {
    pub elevated: bool,
    pub activation_delay_ms: u32,
    pub key_down_delay_ms: u32,
    pub clipboard_restore_delay_ms: u32,
    pub defaults: KeySequences,
    pub executables: Vec<ExecutableKeys>,
}

impl Default for PasteKeySettings {
    fn default() -> Self {
        Self {
            elevated: true,
            activation_delay_ms: 100,
            key_down_delay_ms: 10,
            clipboard_restore_delay_ms: 750,
            defaults: KeySequences {
                copy: "^{VKEY67}".into(),
                cut: "^{VKEY88}".into(),
                paste: "^{VKEY86}".into(),
            },
            executables: Vec::new(),
        }
    }
}

impl PasteKeySettings {
    pub fn sequence(&self, action: PasteAction, executable: &str) -> &str {
        self.executables
            .iter()
            .find(|entry| entry.executable.eq_ignore_ascii_case(executable))
            .map(|entry| entry.keys.get(action))
            .filter(|sequence| !sequence.trim().is_empty())
            .unwrap_or_else(|| self.defaults.get(action))
    }

    pub fn valid_executable(&self, index: usize) -> bool {
        let name = &self.executables[index].executable;
        name.to_ascii_lowercase().ends_with(".exe")
            && name.len() > 4
            && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
            && !name.chars().any(char::is_control)
            && self.executables[..index]
                .iter()
                .all(|other| !other.executable.eq_ignore_ascii_case(name))
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.activation_delay_ms > MAX_ACTIVATION_DELAY_MS
            || self.key_down_delay_ms > MAX_KEY_DOWN_DELAY_MS
            || self.clipboard_restore_delay_ms > MAX_RESTORE_DELAY_MS
            || self
                .defaults
                .iter()
                .any(|keys| parse_sequence(keys).is_none())
            || self.executables.iter().enumerate().any(|(index, entry)| {
                !self.valid_executable(index)
                    || entry
                        .keys
                        .iter()
                        .any(|keys| !keys.trim().is_empty() && parse_sequence(keys).is_none())
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid paste key settings.",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stroke {
    pub modifiers: u8,
    pub vk: u16,
}

pub const CTRL: u8 = 1;
pub const SHIFT: u8 = 2;
pub const ALT: u8 = 4;
pub const WIN: u8 = 8;

pub fn parse_sequence(text: &str) -> Option<Vec<Stroke>> {
    let mut rest = text.trim();
    let mut strokes = Vec::new();
    let mut modifiers = 0;
    while let Some(ch) = rest.chars().next() {
        rest = &rest[ch.len_utf8()..];
        let (vk, count) = match ch {
            '^' | '+' | '%' | '@' => {
                modifiers |= match ch {
                    '^' => CTRL,
                    '+' => SHIFT,
                    '%' => ALT,
                    _ => WIN,
                };
                continue;
            }
            '{' => {
                let (token, tail) = rest.split_once('}')?;
                rest = tail;
                let mut parts = token.split_ascii_whitespace();
                let vk = named_key(&parts.next()?.to_ascii_uppercase())?;
                let count = parts
                    .next()
                    .map_or(Some(1), |count| count.parse::<usize>().ok())?;
                if parts.next().is_some() {
                    return None;
                }
                (vk, count)
            }
            '~' => (0x0D, 1),
            c if c.is_ascii_alphanumeric() => (c.to_ascii_uppercase() as u16, 1),
            _ => return None,
        };
        if count == 0 || count > MAX_STROKES - strokes.len() {
            return None;
        }
        strokes.extend(std::iter::repeat_n(Stroke { modifiers, vk }, count));
        modifiers = 0;
    }
    (!strokes.is_empty() && modifiers == 0).then_some(strokes)
}

fn named_key(token: &str) -> Option<u16> {
    Some(match token {
        "BACKSPACE" | "BKSP" | "BS" => 0x08,
        "TAB" => 0x09,
        "CLEAR" => 0x0C,
        "ENTER" => 0x0D,
        "ESC" | "ESCAPE" => 0x1B,
        "SPACE" => 0x20,
        "PGUP" => 0x21,
        "PGDN" => 0x22,
        "END" => 0x23,
        "HOME" => 0x24,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "INS" | "INSERT" => 0x2D,
        "DEL" | "DELETE" => 0x2E,
        _ if token.starts_with("VKEY") => token[4..].parse().ok().filter(|key| {
            matches!(key, 0x08..=0x09 | 0x0C..=0x0D | 0x13 | 0x1B | 0x20..=0x28
                | 0x2C..=0x2E | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x87
                | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2)
        })?,
        _ if token.starts_with('F') => {
            let number: u16 = token[1..].parse().ok()?;
            if !(1..=24).contains(&number) {
                return None;
            }
            0x6F + number
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Settings;

    #[test]
    fn parses_ditto_key_sequences() {
        assert_eq!(
            parse_sequence("^{VKEY86}+{ins}^+{f10}{Tab 2}"),
            Some(vec![
                Stroke {
                    modifiers: CTRL,
                    vk: 0x56
                },
                Stroke {
                    modifiers: SHIFT,
                    vk: 0x2D
                },
                Stroke {
                    modifiers: CTRL | SHIFT,
                    vk: 0x79
                },
                Stroke {
                    modifiers: 0,
                    vk: 0x09
                },
                Stroke {
                    modifiers: 0,
                    vk: 0x09
                },
            ])
        );
        for invalid in [
            "", "^", "{F25}", "{VKEY17}", "{Tab 0}", "{Tab 17}", "{Tab", "^v+",
        ] {
            assert_eq!(parse_sequence(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn settings_round_trip_and_match_each_action_independently() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{}")?;
        let mut settings = Settings::load(&path)?;
        assert_eq!(settings.paste_keys.activation_delay_ms, 100);
        assert_eq!(settings.paste_keys.key_down_delay_ms, 10);
        assert_eq!(settings.paste_keys.clipboard_restore_delay_ms, 750);
        assert!(settings.paste_keys.elevated);
        settings.paste_keys.activation_delay_ms = 200;
        settings.paste_keys.executables.push(ExecutableKeys {
            executable: "Notepad.exe".into(),
            keys: KeySequences {
                paste: "+{INSERT}".into(),
                ..Default::default()
            },
        });
        settings.save(&path)?;
        assert_eq!(Settings::load(&path)?, settings);
        assert_eq!(
            settings
                .paste_keys
                .sequence(PasteAction::Paste, "NOTEPAD.EXE"),
            "+{INSERT}"
        );
        assert_eq!(
            settings
                .paste_keys
                .sequence(PasteAction::Copy, "NOTEPAD.EXE"),
            "^{VKEY67}"
        );
        assert_eq!(
            settings.paste_keys.sequence(PasteAction::Cut, "other.exe"),
            "^{VKEY88}"
        );
        settings
            .paste_keys
            .executables
            .push(settings.paste_keys.executables[0].clone());
        assert!(settings.save(&path).is_err());
        Ok(())
    }
}
