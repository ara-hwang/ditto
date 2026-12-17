use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::Hotkey;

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
