use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{Format, Hotkey};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum DuplicatePolicy {
    #[default]
    MoveToTop,
    AllowExceptConsecutive,
    AllowAll,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct RegexExclusion {
    pub pattern: String,
    pub executables: String,
}

pub const REGEX_EXCLUSION_COUNT: usize = 15;
pub const MAX_CAPTURE_DELAY_MS: u32 = 0x7fff_ffff;

/// The clipboard formats saved when the Supported Types list is empty: the
/// ones this port has always saved.
pub const DEFAULT_SUPPORTED_TYPES: [&str; 6] = [
    "CF_UNICODETEXT",
    "Rich Text Format",
    "CF_HDROP",
    "CF_DIB",
    "HTML Format",
    "PNG",
];

/// The types offered under Primary Clipboard Types when adding a supported
/// type, as in original Ditto's Add Supported Type dialog, without the
/// standard formats that are GDI handles rather than data and cannot be saved.
pub const PRIMARY_TYPES: [&str; 18] = [
    "CF_TEXT",
    "CF_SYLK",
    "CF_DIF",
    "CF_TIFF",
    "CF_OEMTEXT",
    "CF_DIB",
    "CF_PENDATA",
    "CF_RIFF",
    "CF_WAVE",
    "CF_UNICODETEXT",
    "CF_HDROP",
    "CF_LOCALE",
    "CF_DIBV5",
    "Rich Text Format",
    "Rich Text Format Without Objects",
    "RichEdit Text and Objects",
    "HTML Format",
    "PNG",
];

/// Standard clipboard formats that hold GDI handles, which cannot be saved.
const HANDLE_TYPES: [&str; 8] = [
    "CF_BITMAP",
    "CF_METAFILEPICT",
    "CF_PALETTE",
    "CF_ENHMETAFILE",
    "CF_OWNERDISPLAY",
    "CF_DSPBITMAP",
    "CF_DSPMETAFILEPICT",
    "CF_DSPENHMETAFILE",
];

/// The name of a standard clipboard format, as original Ditto shows it.
pub fn standard_type_name(id: u32) -> Option<&'static str> {
    Some(match id {
        1 => "CF_TEXT",
        2 => "CF_BITMAP",
        3 => "CF_METAFILEPICT",
        4 => "CF_SYLK",
        5 => "CF_DIF",
        6 => "CF_TIFF",
        7 => "CF_OEMTEXT",
        8 => "CF_DIB",
        9 => "CF_PALETTE",
        10 => "CF_PENDATA",
        11 => "CF_RIFF",
        12 => "CF_WAVE",
        13 => "CF_UNICODETEXT",
        14 => "CF_ENHMETAFILE",
        15 => "CF_HDROP",
        16 => "CF_LOCALE",
        17 => "CF_DIBV5",
        0x80 => "CF_OWNERDISPLAY",
        0x81 => "CF_DSPTEXT",
        0x82 => "CF_DSPBITMAP",
        0x83 => "CF_DSPMETAFILEPICT",
        0x8E => "CF_DSPENHMETAFILE",
        _ => return None,
    })
}

/// Whether a clipboard format of this name can be saved: not empty, not one
/// of the GDI handle formats.
pub fn can_save_type(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && !name.contains('\0') && !HANDLE_TYPES.contains(&name)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct CaptureSettings {
    pub connected: bool,
    pub include: String,
    pub exclude: String,
    pub regex_exclusions: [RegexExclusion; REGEX_EXCLUSION_COUNT],
    pub delay_ms: u32,
    pub copy_and_save_delay_ms: u32,
    pub duplicates: DuplicatePolicy,
    pub save_current: Option<Hotkey>,
    pub copy_and_save: Option<Hotkey>,
    /// The clipboard formats to save, by name, as in original Ditto's
    /// Supported Types page.
    pub supported_types: Vec<String>,
}

impl CaptureSettings {
    /// The formats to read from the clipboard, in list order without repeats;
    /// the defaults when the list holds none that can be saved.
    pub fn supported_formats(&self) -> Vec<Format> {
        let mut formats = Vec::new();
        for name in &self.supported_types {
            let name = name.trim();
            if can_save_type(name) {
                let format = Format::from_name(name.to_owned());
                if !formats.contains(&format) {
                    formats.push(format);
                }
            }
        }
        if formats.is_empty() {
            formats = DEFAULT_SUPPORTED_TYPES
                .iter()
                .map(|name| Format::from_name((*name).to_owned()))
                .collect();
        }
        formats
    }
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            connected: true,
            include: "*".into(),
            exclude: String::new(),
            regex_exclusions: Default::default(),
            delay_ms: 100,
            copy_and_save_delay_ms: 1000,
            duplicates: DuplicatePolicy::default(),
            save_current: None,
            copy_and_save: None,
            supported_types: DEFAULT_SUPPORTED_TYPES.map(String::from).to_vec(),
        }
    }
}

fn patterns(list: &str) -> impl Iterator<Item = &str> {
    list.split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

fn executable_matcher(list: &str) -> Option<Regex> {
    let alternatives: Vec<_> = patterns(list)
        .map(|pattern| {
            pattern.chars().fold(String::new(), |mut output, ch| {
                match ch {
                    '*' => output.push_str(".*"),
                    '?' => output.push('.'),
                    other => output.push_str(&regex::escape(&other.to_string())),
                }
                output
            })
        })
        .collect();
    if alternatives.is_empty() {
        return None;
    }
    Regex::new(&format!(r"(?is)\A(?:{})\z", alternatives.join("|"))).ok()
}

impl RegexExclusion {
    pub fn compile(&self) -> Result<Regex, regex::Error> {
        Regex::new(&format!(r"\A(?:{})\z", self.pattern))
    }
}

pub struct CaptureFilters {
    include: Option<Regex>,
    exclude: Option<Regex>,
    text: Vec<(Regex, Option<Regex>)>,
}

impl CaptureFilters {
    pub fn new(settings: &CaptureSettings) -> Self {
        Self {
            include: executable_matcher(&settings.include),
            exclude: executable_matcher(&settings.exclude),
            text: settings
                .regex_exclusions
                .iter()
                .filter(|rule| !rule.pattern.is_empty())
                .filter_map(|rule| {
                    Some((rule.compile().ok()?, executable_matcher(&rule.executables)))
                })
                .collect(),
        }
    }

    pub fn allows_source(&self, executable: &str) -> bool {
        self.include
            .as_ref()
            .is_none_or(|rule| rule.is_match(executable))
            && !self
                .exclude
                .as_ref()
                .is_some_and(|rule| rule.is_match(executable))
    }

    pub fn excludes_text(&self, executable: &str, text: &str) -> bool {
        !text.is_empty()
            && self.text.iter().any(|(rule, processes)| {
                (executable.is_empty()
                    || processes
                        .as_ref()
                        .is_none_or(|rule| rule.is_match(executable)))
                    && rule.is_match(text)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_types_choose_the_saved_formats() {
        let defaults = CaptureSettings::default().supported_formats();
        assert_eq!(
            defaults,
            [
                Format::UnicodeText,
                Format::Rtf,
                Format::FileDrop,
                Format::Dib,
                Format::Html,
                Format::Png,
            ]
        );
        let settings = CaptureSettings {
            supported_types: vec![
                " CF_TEXT ".into(),
                "CF_UNICODETEXT".into(),
                "CF_TEXT".into(),
                "CF_BITMAP".into(),
                String::new(),
            ],
            ..Default::default()
        };
        assert_eq!(
            settings.supported_formats(),
            [Format::Other("CF_TEXT".into()), Format::UnicodeText]
        );
        let unusable = CaptureSettings {
            supported_types: vec!["CF_ENHMETAFILE".into()],
            ..Default::default()
        };
        assert_eq!(unusable.supported_formats(), defaults);
        assert!(PRIMARY_TYPES.iter().all(|name| can_save_type(name)));
        assert_eq!(standard_type_name(13), Some("CF_UNICODETEXT"));
        assert_eq!(standard_type_name(0xC000), None);
        assert!(!can_save_type(standard_type_name(2).unwrap()));
        assert!(
            DEFAULT_SUPPORTED_TYPES
                .iter()
                .all(|name| PRIMARY_TYPES.contains(name))
        );
    }

    #[test]
    fn executable_lists_use_wildcards_case_insensitively_and_exclusion_wins() {
        let settings = CaptureSettings {
            include: " NOTEPAD.exe ; editor?.exe ".into(),
            exclude: "editor2.* ; notepad.com".into(),
            ..Default::default()
        };
        let filters = CaptureFilters::new(&settings);
        assert!(filters.allows_source("Notepad.EXE"));
        assert!(filters.allows_source("editor1.exe"));
        assert!(!filters.allows_source("EDITor2.EXE"));
        assert!(!filters.allows_source("editor10.exe"));
        assert!(!filters.allows_source(""));
        assert!(CaptureFilters::new(&CaptureSettings::default()).allows_source(""));
    }

    #[test]
    fn regex_rules_match_whole_text_and_can_limit_the_source() {
        let mut settings = CaptureSettings::default();
        settings.regex_exclusions[0] = RegexExclusion {
            pattern: "[0-9]+|secret".into(),
            executables: "editor*.exe".into(),
        };
        settings.regex_exclusions[1].pattern = "private.*".into();
        settings.regex_exclusions[2].pattern = "[".into();
        assert!(settings.regex_exclusions[2].compile().is_err());
        let filters = CaptureFilters::new(&settings);
        assert!(filters.excludes_text("EDITOR7.EXE", "12345"));
        assert!(filters.excludes_text("editor.exe", "secret"));
        assert!(filters.excludes_text("", "secret"));
        assert!(!filters.excludes_text("editor.exe", "abc12345"));
        assert!(!filters.excludes_text("editor.exe", "secretary"));
        assert!(!filters.excludes_text("notepad.exe", "12345"));
        assert!(filters.excludes_text("notepad.exe", "private text"));
        assert!(!filters.excludes_text("notepad.exe", "["));
    }
}
