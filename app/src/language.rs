use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow, ensure};
use ditto_core::keybindings::{MouseAction, QuickPasteAction};
use ditto_core::paste::TextTransform;
use ditto_core::{Hotkey, QuickPastePosition};
use roxmltree::Document;

use crate::paste::PasteMode;

pub const DEFAULT_LANGUAGE: &str = "English";

macro_rules! original_languages {
    ($($name:literal),+ $(,)?) => {
        const BUILT_INS: &[(&str, &[u8])] = &[
            $(($name, include_bytes!(concat!("../../Debug/Language/", $name, ".xml"))),)+
        ];
    };
}

original_languages![
    "Bulgarian",
    "Chinese Simplified",
    "Chinese Traditional",
    "Croatian",
    "Czech",
    "Danish",
    "Deutsch",
    "Dutch",
    "English",
    "Finnish",
    "French",
    "Greek",
    "Hebrew",
    "Hungarian",
    "Italian",
    "Japanese",
    "Korean",
    "Persian",
    "Polski",
    "Portuguese (Brazil)",
    "Portuguese",
    "Romanian",
    "Russian",
    "Slovak",
    "Slovenian",
    "Spanish",
    "Swedish",
    "Tamil",
    "Turkish",
    "Ukrainian",
];

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LanguageHeader {
    pub name: String,
    pub version: String,
    pub author: String,
    pub notes: String,
    pub language_code: String,
}

#[derive(Clone, Debug, Default)]
struct Section {
    by_id: HashMap<i32, String>,
    by_key: HashMap<String, String>,
    by_english: HashMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub struct Language {
    pub header: LanguageHeader,
    sections: HashMap<String, Section>,
}

#[derive(Clone)]
pub struct Languages {
    directories: Vec<PathBuf>,
}

impl Languages {
    pub fn new(user_directory: PathBuf) -> Self {
        let mut directories = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.join("Language")))
            .into_iter()
            .collect::<Vec<_>>();
        directories.push(user_directory);
        Self { directories }
    }

    fn files(&self) -> BTreeMap<String, PathBuf> {
        let mut files = BTreeMap::new();
        for directory in &self.directories {
            let Ok(entries) = fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
                    && let Some(stem) = path.file_stem().and_then(|name| name.to_str())
                    && !stem.is_empty()
                    && path.is_file()
                {
                    files.insert(stem.to_ascii_lowercase(), path);
                }
            }
        }
        files
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: BTreeMap<_, _> = BUILT_INS
            .iter()
            .map(|(name, _)| (name.to_ascii_lowercase(), (*name).to_owned()))
            .collect();
        for (key, path) in self.files() {
            if let Some(name) = path.file_stem().and_then(|name| name.to_str()) {
                names.insert(key, name.to_owned());
            }
        }
        let mut names: Vec<_> = names.into_values().collect();
        names.sort_by_key(|name| name.to_ascii_lowercase());
        names
    }

    pub fn load(&self, name: Option<&str>) -> Result<Language> {
        let requested = name
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(DEFAULT_LANGUAGE);
        let key = requested.to_ascii_lowercase();
        if let Some(path) = self.files().get(&key) {
            let bytes = fs::read(path)
                .with_context(|| format!("Could not read language file {}", path.display()))?;
            let stem = path
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or(requested);
            return Language::parse(stem, &bytes)
                .with_context(|| format!("Could not parse language file {}", path.display()));
        }
        if let Some((canonical, bytes)) = BUILT_INS
            .iter()
            .find(|(built_in, _)| built_in.eq_ignore_ascii_case(requested))
        {
            return Language::parse(canonical, bytes)
                .with_context(|| format!("Could not parse built-in language {canonical}"));
        }
        Err(anyhow!("Language \"{requested}\" was not found."))
    }

    pub fn load_or_default(&self, name: Option<&str>) -> Language {
        self.load(name)
            .or_else(|_| self.load(Some(DEFAULT_LANGUAGE)))
            .unwrap_or_default()
    }
}

impl Language {
    pub fn parse(name: &str, bytes: &[u8]) -> Result<Self> {
        let text = decode_xml_bytes(bytes);
        let sanitized = escape_bare_ampersands(&text);
        let doc = Document::parse(&sanitized)?;
        let root = doc.root_element();
        ensure!(
            root.tag_name().name() == "Ditto_Language_File",
            "Missing Ditto_Language_File root"
        );
        let header = LanguageHeader {
            name: name.to_owned(),
            version: root.attribute("Version").unwrap_or_default().to_owned(),
            author: root.attribute("Author").unwrap_or_default().to_owned(),
            notes: root.attribute("Notes").unwrap_or_default().to_owned(),
            language_code: root
                .attribute("LanguageCode")
                .unwrap_or_default()
                .to_owned(),
        };
        let mut sections = HashMap::new();
        for section_node in root.children().filter(|node| node.is_element()) {
            let section_name = section_node.tag_name().name().to_owned();
            let mut section = Section::default();
            for item in section_node.children().filter(|node| node.is_element()) {
                let Some(raw_text) = item.text() else {
                    continue;
                };
                if raw_text.is_empty() {
                    continue;
                }
                let value = raw_text.replace("\\n", "\n");
                let id_attr = item.attribute("ID").unwrap_or_default().trim();
                let english_attr = item.attribute("English_Text").unwrap_or_default();
                if section_name == "Ditto_String_Table" {
                    if !id_attr.is_empty() {
                        section.by_key.insert(id_attr.to_owned(), value);
                    }
                    continue;
                }
                if let Ok(numeric_id) = id_attr.parse::<i32>() {
                    if numeric_id > 0 {
                        section.by_id.insert(numeric_id, value);
                    } else if numeric_id == -1 && !english_attr.is_empty() {
                        section
                            .by_english
                            .insert(english_attr.to_ascii_lowercase(), value);
                    } else if !id_attr.is_empty() {
                        section.by_key.insert(id_attr.to_owned(), value);
                    }
                } else if !id_attr.is_empty() {
                    section.by_key.insert(id_attr.to_owned(), value);
                } else if !english_attr.is_empty() {
                    section
                        .by_english
                        .insert(english_attr.to_ascii_lowercase(), value);
                }
            }
            sections.insert(section_name, section);
        }
        Ok(Self { header, sections })
    }

    pub fn is_korean(&self) -> bool {
        self.header.language_code.eq_ignore_ascii_case("kor")
            || self.header.name.eq_ignore_ascii_case("Korean")
    }

    fn section_id(&self, section: &str, id: i32) -> Option<&str> {
        self.sections
            .get(section)?
            .by_id
            .get(&id)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    fn section_english(&self, section: &str, english: &str) -> Option<&str> {
        self.sections
            .get(section)?
            .by_english
            .get(&english.to_ascii_lowercase())
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    fn string_table(&self, id: &str) -> Option<&str> {
        self.sections
            .get("Ditto_String_Table")?
            .by_key
            .get(id)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    fn ui_id(&self, section: &str, id: i32, default: &str) -> String {
        self.section_id(section, id)
            .map(|value| strip_mnemonic(strip_shortcut(value)))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    }

    fn ui_id_with_ko(&self, section: &str, id: i32, english: &str, korean: &str) -> String {
        if let Some(value) = self.section_id(section, id) {
            let cleaned = strip_mnemonic(strip_shortcut(value));
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
        self.fallback(english, korean)
    }

    fn ui_english(&self, section: &str, english: &str, default: &str) -> String {
        self.section_english(section, english)
            .map(|value| strip_mnemonic(strip_shortcut(value)))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    }

    fn ui_string(&self, id: &str, default: &str) -> String {
        self.string_table(id)
            .map(strip_mnemonic)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    }

    fn fallback(&self, english: &str, korean: &str) -> String {
        if self.is_korean() {
            korean.to_owned()
        } else {
            english.to_owned()
        }
    }

    // --- Tray menu (Win32 native menu supports '&' mnemonics directly) ---

    pub fn tray_show_quick_paste(&self) -> String {
        self.section_id("Ditto_Tray_Icon_Menu", 32773)
            .unwrap_or("Show Quick Paste")
            .to_owned()
    }

    pub fn tray_options(&self) -> String {
        self.section_id("Ditto_Right_Click_Menu", 32805)
            .or_else(|| self.section_id("Ditto_Tray_Icon_Menu", 32771))
            .unwrap_or("Options...")
            .to_owned()
    }

    pub fn tray_import_legacy(&self) -> String {
        self.fallback("Import Legacy Database...", "기존 데이터베이스 가져오기...")
    }

    pub fn clipboard_connection(&self, connected: bool) -> String {
        let (key, english, korean) = if connected {
            (
                "Disconnect_Clipboard",
                "Disconnect from Clipboard",
                "클립보드 연결 해제",
            )
        } else {
            ("Connect_Clipboard", "Connect to Clipboard", "클립보드 연결")
        };
        self.ui_string(key, &self.fallback(english, korean))
    }

    pub fn clipboard_disconnected(&self) -> String {
        self.ui_string(
            "disconnected",
            &self.fallback("[Disconnected]", "[연결 해제됨]"),
        )
    }

    pub fn save_current_clipboard(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Shortcuts",
            2062,
            "Save Current Clipboard",
            "현재 클립보드 저장",
        )
    }

    pub fn copy_and_save_clipboard(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Shortcuts",
            2068,
            "Copy and Save",
            "복사 및 현재 클립보드 저장",
        )
    }

    pub fn capture_toggle_error(&self, error: &impl std::fmt::Display) -> String {
        format!(
            "{}: {error}",
            self.fallback(
                "Could not change the clipboard connection",
                "클립보드 연결을 변경하지 못했습니다"
            )
        )
    }

    pub fn capture_tab(&self) -> String {
        self.fallback("Capture", "캡처")
    }

    // --- Options: Supported Types ---

    pub fn supported_types_tab(&self) -> String {
        if self.is_korean() {
            self.ui_string("SupportedTypesTitle", "지원 형식")
        } else {
            self.ui_string("SupportedTypesTitle", "Supported Types")
        }
    }

    pub fn supported_types_add(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_Supported_Types", 1015, "Add", "추가")
    }

    pub fn supported_types_delete(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_Supported_Types", 1016, "Delete", "삭제")
    }

    pub fn supported_types_current(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Supported_Types",
            2128,
            "Current Clipboard Types",
            "현재 클립보드 형식",
        )
    }

    pub fn supported_types_primary(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Supported_Types",
            2145,
            "Primary Clipboard Types",
            "주 클립보드 형식",
        )
    }

    pub fn supported_types_custom(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Supported_Types",
            2130,
            "Custom Clipboard Type",
            "사용자 정의 형식",
        )
    }

    pub fn supported_types_add_title(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Supported_Types_Add",
            -1,
            "Add Supported Type",
            "지원 형식 추가",
        )
    }

    pub fn supported_types_hint(&self) -> String {
        self.fallback(
            "Ditto saves only these clipboard formats. Removing a format stops new copies from keeping it.",
            "Ditto는 이 클립보드 형식만 저장합니다. 형식을 삭제하면 이후 복사에서 그 형식을 저장하지 않습니다.",
        )
    }

    pub fn supported_types_clipboard_empty(&self) -> String {
        self.fallback(
            "The clipboard has no formats that Ditto can save.",
            "클립보드에 Ditto가 저장할 수 있는 형식이 없습니다.",
        )
    }

    pub fn capture_include(&self) -> String {
        self.fallback("Include executables", "포함할 실행 파일")
    }

    pub fn capture_exclude(&self) -> String {
        self.fallback("Exclude executables", "제외할 실행 파일")
    }

    pub fn capture_executable_hint(&self) -> String {
        self.fallback(
            "Separate executable names with semicolons. Use * or ? as wildcards.",
            "실행 파일 이름은 세미콜론으로 구분합니다. * 또는 ?를 와일드카드로 사용할 수 있습니다.",
        )
    }

    pub fn capture_delay(&self) -> String {
        self.fallback("Capture delay (ms)", "캡처 지연 시간(ms)")
    }

    pub fn copy_and_save_delay(&self) -> String {
        self.fallback("Copy and Save delay (ms)", "복사 및 저장 지연 시간(ms)")
    }

    pub fn capture_delay_error(&self, label: &str, maximum: u32) -> String {
        format!(
            "{label}: {}",
            self.fallback(
                &format!("Enter a number from 0 to {maximum}."),
                &format!("0부터 {maximum}까지의 숫자를 입력하세요.")
            )
        )
    }

    pub fn allow_duplicates(&self) -> String {
        self.fallback("Allow duplicates", "중복 허용")
    }

    pub fn allow_consecutive_duplicates(&self) -> String {
        self.fallback("Allow back-to-back duplicates", "연속 중복 허용")
    }

    pub fn capture_regex_exclusions(&self) -> String {
        self.fallback(
            "Exclude clips by regular expression",
            "정규식으로 클립 제외",
        )
    }

    pub fn capture_regex_pattern(&self) -> String {
        self.fallback("Regular expression", "정규식")
    }

    pub fn capture_regex_executables(&self) -> String {
        self.fallback("Executables (optional)", "실행 파일(선택 사항)")
    }

    pub fn capture_regex_hint(&self) -> String {
        self.fallback("Rules match the entire copied text. Leave executables blank to match any application.", "규칙은 복사한 전체 텍스트와 일치해야 합니다. 실행 파일을 비워 두면 모든 앱에 적용됩니다.")
    }

    pub fn capture_regex_error(&self, row: usize) -> String {
        format!(
            "{} {row}",
            self.fallback(
                "Invalid regular expression on row",
                "잘못된 정규식이 있는 행:"
            )
        )
    }

    pub fn tray_quit(&self) -> String {
        self.section_id("Ditto_Tray_Icon_Menu", 32772)
            .or_else(|| self.section_id("Ditto_Right_Click_Menu", 32806))
            .unwrap_or("Quit Ditto")
            .to_owned()
    }

    // --- Quick Paste ---

    pub fn quick_paste_title(&self) -> String {
        let qp = self.tab_quick_paste();
        format!("Ditto {qp}")
    }

    pub fn search_placeholder(&self) -> String {
        self.ui_string("Search", "Search")
    }

    pub fn no_search_results(&self, query: &str) -> String {
        if let Some(prefix) = self.string_table("NoSearchResults") {
            let prefix = strip_mnemonic(prefix);
            let prefix = prefix.trim();
            if !prefix.is_empty() {
                return format!("{prefix} {query}");
            }
        }
        self.fallback("No search results.", "검색 결과가 없습니다.")
    }

    pub fn empty_group(&self) -> String {
        self.fallback("This group is empty.", "이 그룹이 비어 있습니다.")
    }

    pub fn empty_history(&self) -> String {
        self.fallback(
            "Copy something to start your clipboard history.",
            "항목을 복사하면 클립보드 기록이 시작됩니다.",
        )
    }

    pub fn whitespace_label(&self) -> String {
        self.fallback("(whitespace)", "(공백)")
    }

    pub fn pin_badge(&self) -> String {
        self.fallback("[Pin]", "[고정]")
    }

    pub fn back_button(&self) -> String {
        self.fallback("← Back", "← 뒤로")
    }

    pub fn groups(&self) -> String {
        self.ui_english(
            "Ditto_Right_Click_Menu",
            "Groups",
            &self.ui_string("GroupsTooltip", "Groups"),
        )
    }

    pub fn move_to_group(&self) -> String {
        self.ui_id(
            "Ditto_Right_Click_Menu",
            32840,
            &self.ui_english("Ditto_Move_To_Groups", "Move to Group", "Move to Group"),
        )
    }

    pub fn new_group(&self) -> String {
        self.ui_id(
            "Ditto_Move_To_Groups",
            1040,
            &self.ui_id("Ditto_Right_Click_Menu", 32811, "New Group"),
        )
    }

    pub fn new_group_menu(&self) -> String {
        format!("{}...", self.new_group())
    }

    pub fn new_group_selection(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32812, "New Group Selection")
    }

    pub fn toggle_last_group(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32925, "Toggle Last Group")
    }

    pub fn err_save_last_group(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("마지막 그룹을 저장할 수 없습니다: {error}")
        } else {
            format!("Could not save the last group: {error}")
        }
    }

    pub fn new_group_button(&self) -> String {
        format!("+ {}", self.new_group())
    }

    pub fn no_group_root(&self) -> String {
        self.fallback("-No Group-", "-그룹 없음-")
    }

    pub fn no_groups_yet(&self) -> String {
        self.fallback("No groups yet.", "아직 그룹이 없습니다.")
    }

    pub fn rename(&self) -> String {
        self.fallback("Rename", "이름 바꾸기")
    }

    pub fn delete(&self) -> String {
        self.ui_id(
            "Ditto_Clip_Properties",
            1021,
            &self.ui_id("Ditto_Options_Supported_Types", 1016, "Delete"),
        )
    }

    pub fn create(&self) -> String {
        self.fallback("Create", "만들기")
    }

    pub fn cancel(&self) -> String {
        self.ui_id(
            "Ditto_Options_Sheet",
            2,
            &self.ui_id("Ditto_Move_To_Groups", 2, "Cancel"),
        )
    }

    pub fn ok(&self) -> String {
        self.ui_id(
            "Ditto_Options_Sheet",
            1,
            &self.ui_id("Ditto_Move_To_Groups", 1, "OK"),
        )
    }

    pub fn apply(&self) -> String {
        self.ui_id("Ditto_Options_Sheet", 12321, "Apply")
    }

    pub fn group_name_placeholder(&self) -> String {
        self.fallback("Group name", "그룹 이름")
    }

    pub fn open_group(&self) -> String {
        self.fallback("Open Group", "그룹 열기")
    }

    pub fn group_properties(&self) -> String {
        self.fallback("Group Properties", "그룹 속성")
    }

    pub fn group_shortcut(&self) -> String {
        self.fallback("Open Group Hot Key", "그룹 열기 핫키")
    }

    pub fn move_to_group_shortcut(&self) -> String {
        self.fallback("Move to Group Hot Key", "그룹으로 이동 핫키")
    }

    pub fn rename_group(&self) -> String {
        self.fallback("Rename Group...", "그룹 이름 바꾸기...")
    }

    pub fn delete_group(&self) -> String {
        self.ui_id("Ditto_Groups_Right_Click_Menu", 32897, "Delete Group")
    }

    pub fn paste(&self) -> String {
        self.ui_id("Ditto_Options_CopyBuffers", 2080, "Paste")
    }

    pub fn copy_selection(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            116,
            "Copy Selection",
            "선택 항목 복사",
        )
    }

    pub fn special_paste(&self) -> String {
        self.ui_english("Ditto_Right_Click_Menu", "Special Paste", "Special Paste")
    }

    pub fn delete_entry(&self) -> String {
        self.ui_id_with_ko("Ditto_Right_Click_Menu", 32801, "Delete Entry", "항목 삭제")
    }

    pub fn delete_selected_clips_prompt(&self) -> String {
        self.ui_string(
            "Delete_Clip",
            &self.fallback("Delete Selected Clips?", "선택한 클립을 삭제하시겠습니까?"),
        )
    }

    pub fn quick_properties(&self) -> String {
        let fallback = self.fallback("Quick Properties", "빠른 속성");
        self.ui_english("Ditto_Right_Click_Menu", "Quick Properties", &fallback)
    }

    pub fn never_auto_delete(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32820,
            "Never Auto Delete",
            "자동 삭제 안 함",
        )
    }

    pub fn auto_delete(&self) -> String {
        self.ui_id_with_ko("Ditto_Right_Click_Menu", 32821, "Auto Delete", "자동 삭제")
    }

    pub fn remove_hot_key(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32822,
            "Remove Hot Key",
            "단축키 제거",
        )
    }

    pub fn remove_quick_paste(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32856,
            "Remove Quick Paste",
            "빠른 붙여넣기 텍스트 제거",
        )
    }

    pub fn err_change_clip_entries(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("선택한 클립을 변경할 수 없습니다: {error}")
        } else {
            format!("Could not change the selected clips: {error}")
        }
    }

    pub fn make_top_sticky(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32878, "Make Top Sticky Clip")
    }

    pub fn remove_sticky(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32880, "Remove Sticky Setting")
    }

    pub fn clip_order(&self) -> String {
        self.ui_english("Ditto_Right_Click_Menu", "Clip Order", "Clip Order")
    }

    pub fn move_clip_order(&self, order: ditto_core::ClipOrder) -> String {
        let (id, english) = match order {
            ditto_core::ClipOrder::Top => (32908, "Move To Top"),
            ditto_core::ClipOrder::Up => (32906, "Move Up"),
            ditto_core::ClipOrder::Down => (32907, "Move Down"),
            ditto_core::ClipOrder::Bottom => (32943, "Move To Last"),
        };
        self.ui_id("Ditto_Right_Click_Menu", id, english)
    }

    pub fn make_bottom_sticky(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32879, "Make Last Sticky Clip")
    }

    pub fn replace_top_sticky(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32938, "Replace Top Sticky Clip")
    }

    pub fn reset_clip_order(&self) -> String {
        self.fallback("Reset Clip Order", "클립 순서 재설정")
    }

    pub fn choose_reset_order_group(&self) -> String {
        self.fallback(
            "Select group to reset clip order",
            "클립 순서를 재설정할 그룹을 선택하세요",
        )
    }

    pub fn clip_order_reset(&self) -> String {
        self.fallback("Clip order reset.", "클립 순서를 재설정했습니다.")
    }

    pub fn err_reset_clip_order(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립 순서를 재설정할 수 없습니다: {error}")
        } else {
            format!("Could not reset clip order: {error}")
        }
    }

    pub fn special_paste_label(&self, mode: PasteMode) -> String {
        use TextTransform::*;
        match mode {
            PasteMode::Normal => self.paste(),
            PasteMode::Text(Plain) => {
                self.ui_id("Ditto_Right_Click_Menu", 32841, "Plain Text Only")
            }
            PasteMode::Text(Upper) => self.ui_id("Ditto_Right_Click_Menu", 32912, "UPPER CASE"),
            PasteMode::Text(Lower) => self.ui_id("Ditto_Right_Click_Menu", 32913, "lower case"),
            PasteMode::Text(Capitalize) => {
                self.ui_id("Ditto_Right_Click_Menu", 32914, "Capitalize Case")
            }
            PasteMode::Text(Sentence) => {
                self.ui_id("Ditto_Right_Click_Menu", 32915, "Sentence case")
            }
            PasteMode::Text(Invert) => self.ui_id("Ditto_Right_Click_Menu", 32958, "Invert Case"),
            PasteMode::Text(Trim) => {
                self.ui_id("Ditto_Right_Click_Menu", 32946, "Trim White Space")
            }
            PasteMode::Text(Posixify) => self.ui_id_with_ko(
                "Ditto_Right_Click_Menu",
                32999,
                "Posixify/Paths",
                "POSIX 경로로 변환",
            ),
            PasteMode::Text(Camel) => self.ui_id("Ditto_Right_Click_Menu", 32971, "CamelCase"),
            PasteMode::Text(Ascii) => self.ui_id_with_ko(
                "Ditto_Right_Click_Menu",
                32979,
                "Ascii Text Only",
                "ASCII 텍스트만",
            ),
            PasteMode::Text(RemoveLineFeeds) => {
                self.ui_id("Ditto_Right_Click_Menu", 32916, "Remove Line Feeds")
            }
            PasteMode::Text(AddLineFeeds(1)) => {
                self.ui_id("Ditto_Right_Click_Menu", 32918, "Paste + One Line Feed")
            }
            PasteMode::Text(AddLineFeeds(_)) => {
                self.ui_id("Ditto_Right_Click_Menu", 32919, "Paste + Two Line Feeds")
            }
            PasteMode::Text(CurrentTime) => {
                self.ui_id("Ditto_Right_Click_Menu", 32927, "Paste + Current Time")
            }
            PasteMode::Images { horizontal: true } => self.ui_id(
                "Ditto_Right_Click_Menu",
                32976,
                "Multiple Images Horizontally",
            ),
            PasteMode::Images { horizontal: false } => self.ui_id(
                "Ditto_Right_Click_Menu",
                32978,
                "Multiple Images Vertically",
            ),
            PasteMode::KeepOrder => self.ui_id(
                "Ditto_Right_Click_Menu",
                32945,
                "Paste, Don't Change Clip Order",
            ),
            PasteMode::Text(Typoglycemia) => {
                self.ui_id("Ditto_Right_Click_Menu", 32922, "Typoglycemia")
            }
            PasteMode::Text(Slugify) => self.ui_id("Ditto_Right_Click_Menu", 32954, "Slugify"),
            PasteMode::Guid => self.ui_id_with_ko(
                "Ditto_Right_Click_Menu",
                32998,
                "Paste new Guid",
                "새 GUID 붙여넣기",
            ),
            PasteMode::AsImage => self.ui_id_with_ko(
                "Ditto_Right_Click_Menu",
                33001,
                "Paste as Image",
                "이미지로 붙여넣기",
            ),
        }
    }

    // --- Quick Paste error messages ---

    pub fn err_read_history(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립보드 기록을 읽을 수 없습니다: {error}")
        } else {
            format!("Could not read clipboard history: {error}")
        }
    }

    pub fn err_select_history(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립보드 기록을 선택할 수 없습니다: {error}")
        } else {
            format!("Could not select clipboard history: {error}")
        }
    }

    pub fn err_no_data_for_paste_mode(&self) -> String {
        self.fallback(
            "The selected clips have no data for this paste mode.",
            "선택한 클립에 이 붙여넣기 모드에 해당하는 데이터가 없습니다.",
        )
    }

    pub fn err_group_not_found(&self) -> String {
        self.fallback(
            "The group no longer exists.",
            "그룹이 더 이상 존재하지 않습니다.",
        )
    }

    pub fn err_open_group(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("그룹을 열 수 없습니다: {error}")
        } else {
            format!("Could not open group: {error}")
        }
    }

    pub fn err_list_groups(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("그룹 목록을 불러올 수 없습니다: {error}")
        } else {
            format!("Could not list groups: {error}")
        }
    }

    pub fn err_toggle_sticky(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("고정 설정을 변경할 수 없습니다: {error}")
        } else {
            format!("Could not change sticky setting: {error}")
        }
    }

    pub fn err_move_missing(&self) -> String {
        self.fallback(
            "The clip or destination group no longer exists.",
            "클립 또는 대상 그룹이 더 이상 존재하지 않습니다.",
        )
    }

    pub fn err_move_clip(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립을 이동할 수 없습니다: {error}")
        } else {
            format!("Could not move clip: {error}")
        }
    }

    pub fn err_enter_group_name(&self) -> String {
        self.fallback("Enter a group name.", "그룹 이름을 입력하세요.")
    }

    pub fn err_save_group(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("그룹을 저장할 수 없습니다: {error}")
        } else {
            format!("Could not save group: {error}")
        }
    }

    pub fn err_read_current_group(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("현재 그룹을 읽을 수 없습니다: {error}")
        } else {
            format!("Could not read current group: {error}")
        }
    }

    pub fn err_delete_group(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("그룹을 삭제할 수 없습니다: {error}")
        } else {
            format!("Could not delete group: {error}")
        }
    }

    // --- Options ---

    pub fn options_title(&self) -> String {
        let options = self.ui_id("Ditto_Tray_Icon_Menu", 32771, "Options");
        format!("Ditto {options}")
    }

    pub fn tab_general(&self) -> String {
        self.ui_english(
            "Ditto_Options_General",
            "General",
            &self.ui_string("GeneralTitle", "General"),
        )
    }

    pub fn tab_shortcuts(&self) -> String {
        self.ui_english(
            "Ditto_Options_Shortcuts",
            "Keyboard Shortcuts",
            &self.ui_string("KeyboardShortcutsTitle", "Keyboard Shortcuts"),
        )
    }

    pub fn tab_database(&self) -> String {
        self.fallback("Database", "데이터베이스")
    }

    pub fn tab_quick_paste(&self) -> String {
        self.ui_string(
            "QuickPasteTitle",
            &self.fallback("Quick Paste", "빠른 붙여넣기"),
        )
    }

    pub fn tab_quick_paste_keyboard(&self) -> String {
        self.ui_string(
            "QuickPasteKeyboardTitle",
            &self.fallback("Quick Paste Keyboard", "빠른 붙여넣기 키보드"),
        )
    }

    pub fn popup_position_label(&self) -> String {
        self.ui_english(
            "Ditto_Options_General",
            "Popup Position",
            &self.fallback("Popup Position", "팝업 위치"),
        )
    }

    pub fn popup_position(&self, position: QuickPastePosition) -> String {
        let (key, en, ko) = match position {
            QuickPastePosition::Caret => ("AtCaret", "At Caret", "캐럿 위치"),
            QuickPastePosition::Cursor => ("AtCursor", "At Cursor", "커서 위치"),
            QuickPastePosition::Previous => {
                ("AtPreviousPosition", "At Previous Position", "이전 위치")
            }
        };
        self.ui_string(key, &self.fallback(en, ko))
    }

    pub fn popup_always_on_top(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32784,
            "Always on Top",
            "항상 위로",
        )
    }

    pub fn popup_transparency(&self) -> String {
        self.ui_string(
            "EnableQuickPasteTransparency",
            &self.fallback(
                "Enable Quick Paste Transparency",
                "빠른 붙여넣기 투명도 사용",
            ),
        )
    }

    pub fn popup_keep_on_deactivate(&self) -> String {
        self.ui_string(
            "DoNotHideOnDeactivate",
            &self.fallback("Do not hide when inactive", "비활성 상태일 때 숨기지 않기"),
        )
    }

    pub fn show_tray_icon(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_General",
            2003,
            "Display Icon in System Tray",
            "시스템 트레이 아이콘 표시",
        )
    }

    pub fn popup_show_in_taskbar(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32885,
            "Show In Taskbar",
            "작업 표시줄에 표시",
        )
    }

    pub fn popup_hide_taskbar_icon_on_close(&self) -> String {
        self.ui_string(
            "HideTaskbarIconOnClose",
            &self.fallback(
                "Hide taskbar icon on close",
                "닫을 때 작업 표시줄 아이콘 숨기기",
            ),
        )
    }

    pub fn invalid_transparency(&self, max: u8) -> String {
        let template = self.ui_string(
            "InvalidQuickPasteTransparency",
            &self.fallback(
                "Transparency must be between 0 and {max}%.",
                "투명도는 0~{max}%여야 합니다.",
            ),
        );
        template.replace("{max}", &max.to_string())
    }

    pub fn tab_copy_buffers(&self) -> String {
        self.ui_string("CopyBuffers", &self.fallback("Copy Buffers", "복사 버퍼"))
    }

    pub fn copy_buffer_title(&self, position: usize) -> String {
        let prefix = self.fallback("Copy Buffer", "복사 버퍼");
        let title = format!("{prefix} {position}");
        self.ui_english(
            "Ditto_Options_CopyBuffers",
            &format!("Copy Buffer {position}"),
            &title,
        )
    }

    pub fn copy_buffer_copy(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_CopyBuffers", 2079, "Copy", "복사")
    }

    pub fn copy_buffer_paste(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_CopyBuffers", 2080, "Paste", "붙여넣기")
    }

    pub fn copy_buffer_cut(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_CopyBuffers", 2081, "Cut", "잘라내기")
    }

    pub fn copy_buffer_sound(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_CopyBuffers",
            1042,
            "Play Sound on Copy",
            "복사 시 소리 재생",
        )
    }

    pub fn max_clip_size_bytes(&self) -> String {
        let base = self.ui_id("Ditto_Options_General", 2046, "Maximum clip size in bytes");
        if self.is_korean() {
            format!("{base} (0 = 제한 없음)")
        } else {
            format!("{base} (0 for no limit)")
        }
    }

    pub fn max_clip_size_label(&self) -> String {
        self.ui_id("Ditto_Options_General", 2046, "Maximum clip size")
    }

    pub fn automatic_backups(&self) -> String {
        self.fallback(
            "Back up the database automatically",
            "데이터베이스 자동 백업",
        )
    }

    pub fn automatic_backups_hint(&self) -> String {
        self.fallback(
            "Ditto keeps up to 50 daily copies in the Backups folder.",
            "Ditto는 Backups 폴더에 최대 50개의 일일 백업을 보관합니다.",
        )
    }

    pub fn backup_now(&self) -> String {
        self.fallback("Backup Now...", "지금 백업...")
    }

    pub fn database_path(&self) -> String {
        self.fallback("Database Path", "데이터베이스 경로")
    }

    pub fn database_path_hint(&self) -> String {
        self.fallback(
            "Leave blank to use the default database. Paths can include %ENV_VAR%.",
            "기본 데이터베이스를 사용하려면 비워 두세요. 경로에 %ENV_VAR%를 사용할 수 있습니다.",
        )
    }

    pub fn database_browse(&self) -> String {
        self.fallback("Browse...", "찾아보기...")
    }

    pub fn use_default_database(&self) -> String {
        self.fallback("Use Default", "기본값 사용")
    }

    pub fn choose_working_database(&self) -> String {
        self.fallback("Choose Database...", "데이터베이스 선택...")
    }

    pub fn restore_database(&self) -> String {
        self.fallback("Restore Database...", "데이터베이스 복원...")
    }

    pub fn restore_backup(&self) -> String {
        self.fallback("Restore Backup...", "백업 복원...")
    }

    pub fn restore_database_prompt(&self) -> String {
        self.fallback(
            "Replace the current clipboard history with the selected backup? The current history will be lost if the restore succeeds.",
            "현재 클립보드 기록을 선택한 백업으로 바꾸시겠습니까? 복원에 성공하면 현재 기록이 삭제됩니다.",
        )
    }

    pub fn restore_database_filter(&self) -> String {
        self.fallback(
            "Ditto backups (*.sqlite3; *.zdb; *.gz; *.z)",
            "Ditto 백업 (*.sqlite3; *.zdb; *.gz; *.z)",
        )
    }

    pub fn working_database_filter(&self) -> String {
        self.fallback(
            "SQLite databases (*.sqlite3; *.db)",
            "SQLite 데이터베이스 (*.sqlite3; *.db)",
        )
    }

    pub fn database_recovery(&self) -> String {
        self.fallback("Database Recovery", "데이터베이스 복구")
    }

    pub fn database_retry(&self) -> String {
        self.fallback("Retry", "다시 시도")
    }

    pub fn database_exit(&self) -> String {
        self.fallback("Exit", "종료")
    }

    pub fn database_open_error(&self, path: &std::path::Path) -> String {
        let label = self.fallback(
            "Could not open the database:",
            "데이터베이스를 열 수 없습니다:",
        );
        format!("{label}\n{}", path.display())
    }

    pub fn database_picker_error(&self) -> String {
        self.fallback(
            "Could not open the file picker",
            "파일 선택 창을 열 수 없습니다",
        )
    }

    pub fn database_restore_error(&self) -> String {
        self.fallback(
            "Could not restore the database",
            "데이터베이스를 복원할 수 없습니다",
        )
    }

    pub fn database_path_save_error(&self) -> String {
        self.fallback(
            "Could not save the database path",
            "데이터베이스 경로를 저장할 수 없습니다",
        )
    }

    pub fn database_restored(&self) -> String {
        self.fallback("Database restored.", "데이터베이스를 복원했습니다.")
    }

    pub fn database_editor_changed(&self) -> String {
        self.fallback(
            "The working database changed. Copy any unsaved text before closing this editor.",
            "작업 데이터베이스가 변경되었습니다. 편집기를 닫기 전에 저장하지 않은 텍스트를 복사하세요.",
        )
    }

    pub fn compact_database(&self) -> String {
        self.fallback("Compact Database", "데이터베이스 압축")
    }

    pub fn repair_database(&self) -> String {
        self.fallback("Repair Database", "데이터베이스 복구")
    }

    pub fn repair_database_hint(&self) -> String {
        self.fallback(
            "Repair rebuilds indexes and checks database integrity.",
            "복구는 인덱스를 다시 작성하고 데이터베이스 무결성을 검사합니다.",
        )
    }

    pub fn backup_picker_title(&self) -> String {
        self.ui_id(
            "Ditto_Right_Click_Menu",
            32962,
            &self.ui_id("Ditto_Tray_Icon_Menu", 32960, "Back Up Ditto Database"),
        )
    }

    pub fn file_filter_sqlite_backup(&self) -> String {
        self.fallback(
            "SQLite database backups (*.sqlite3)",
            "SQLite 데이터베이스 백업 (*.sqlite3)",
        )
    }

    pub fn database_backup_created(&self, destination: &std::path::Path) -> String {
        if self.is_korean() {
            format!(
                "데이터베이스 백업이 생성되었습니다:\n\n{}",
                destination.display()
            )
        } else {
            format!("Database backup created:\n\n{}", destination.display())
        }
    }

    pub fn database_compacted(&self) -> String {
        self.fallback("Database compacted.", "데이터베이스를 압축했습니다.")
    }

    pub fn database_repaired(&self) -> String {
        self.fallback(
            "Database indexes rebuilt and integrity checks passed.",
            "데이터베이스 인덱스를 다시 작성하고 무결성 검사를 통과했습니다.",
        )
    }

    pub fn start_with_windows(&self) -> String {
        self.ui_id(
            "Ditto_Options_General",
            2004,
            "Start Ditto on System Startup",
        )
    }

    pub fn max_saved_copies(&self) -> String {
        self.ui_id(
            "Ditto_Options_General",
            2008,
            "Maximum Number of Saved Copies",
        )
    }

    pub fn expire_after(&self) -> String {
        self.ui_id("Ditto_Options_General", 2009, "Paste Entries Expire after")
    }

    pub fn days(&self) -> String {
        self.ui_id("Ditto_Options_General", 2043, "Days")
    }

    pub fn prompt_when_deleting_clips(&self) -> String {
        self.ui_string(
            "2039",
            &self.fallback("Prompt when deleting clips", "클립 삭제 시 확인"),
        )
    }

    pub fn delete_unused_clips(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32968,
            "Delete All Non Used Clips",
            "사용하지 않는 클립 모두 삭제",
        )
    }

    pub fn delete_unused_clips_prompt(&self) -> String {
        self.ui_string(
            "Delete_Unused_Clips_Prompt",
            &self.fallback(
                "Delete all unprotected clips outside groups? Clips marked Never Auto Delete, pinned or starred clips, and clips with shortcuts or assigned to copy buffers are kept. This cannot be undone.",
                "그룹에 속하지 않은 보호되지 않은 클립을 모두 삭제하시겠습니까? 자동 삭제 안 함, 고정, 즐겨찾기로 표시된 클립과 단축키 또는 복사 버퍼에 할당된 클립은 유지됩니다. 이 작업은 되돌릴 수 없습니다.",
            ),
        )
    }

    pub fn unused_clips_deleted(&self, count: usize) -> String {
        if self.is_korean() {
            format!("사용하지 않는 클립 {count}개를 삭제했습니다.")
        } else {
            format!("Deleted {count} unused clip(s).")
        }
    }

    pub fn err_delete_unused_clips(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("사용하지 않는 클립을 삭제할 수 없습니다: {error}")
        } else {
            format!("Could not delete unused clips: {error}")
        }
    }

    // --- Options: Stats ---

    pub fn stats_tab(&self) -> String {
        if self.is_korean() {
            self.ui_string("StatsTitle", "통계")
        } else {
            self.ui_string("StatsTitle", "Stats")
        }
    }

    fn stats_label(&self, id: i32, english: &str, korean: &str) -> String {
        self.ui_id_with_ko("Ditto_Options_Stats", id, english, korean)
    }

    pub fn stats_odometer(&self) -> String {
        self.stats_label(2052, "Odometer", "총 복사 횟수")
    }

    pub fn stats_trip_odometer(&self) -> String {
        self.stats_label(2053, "Trip Odometer", "현재 세션 복사 횟수")
    }

    pub fn stats_copies(&self) -> String {
        self.stats_label(2054, "Copies", "복사 횟수")
    }

    pub fn stats_pastes(&self) -> String {
        self.stats_label(2055, "Pastes", "붙여넣기 횟수")
    }

    pub fn stats_reset(&self) -> String {
        self.stats_label(1006, "Reset", "초기화")
    }

    pub fn stats_saved_copies(&self) -> String {
        self.stats_label(2058, "Saved Copies", "저장된 복사본")
    }

    pub fn stats_saved_copy_data(&self) -> String {
        self.stats_label(2059, "Saved Copy Data", "저장된 복사 데이터")
    }

    pub fn stats_remove_all(&self) -> String {
        self.stats_label(1013, "Remove All", "모두 삭제")
    }

    pub fn stats_last_started(&self) -> String {
        self.stats_label(2060, "Last Started", "마지막 시작 시간")
    }

    pub fn stats_since_last_start(&self) -> String {
        self.stats_label(2068, "Since Last Start", "마지막 시작 이후")
    }

    pub fn stats_database_size(&self) -> String {
        self.stats_label(2061, "Database Size", "데이터베이스 크기")
    }

    pub fn stats_not_started(&self) -> String {
        self.fallback("Not counted yet", "아직 기록 없음")
    }

    pub fn stats_days_hours_minutes(&self, days: i64, hours: i64, minutes: i64) -> String {
        if self.is_korean() {
            format!("{days}일 {hours}시간 {minutes}분")
        } else {
            format!("{days}.{hours}.{minutes} (D.H.M)")
        }
    }

    pub fn remove_all_prompt(&self) -> String {
        self.ui_string(
            "Remove_All",
            &self.fallback(
                "This will remove all Copy Entries!\n\nContinue?",
                "모든 복사 항목이 삭제됩니다!\n\n계속하시겠습니까?",
            ),
        )
    }

    pub fn all_clips_removed(&self, count: usize) -> String {
        if self.is_korean() {
            format!("클립과 그룹 {count}개를 모두 삭제했습니다.")
        } else {
            format!("Removed all {count} clip(s) and group(s).")
        }
    }

    pub fn err_remove_all(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("모든 클립을 삭제할 수 없습니다: {error}")
        } else {
            format!("Could not remove all clips: {error}")
        }
    }

    pub fn err_read_stats(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("통계를 읽을 수 없습니다: {error}")
        } else {
            format!("Could not read the stats: {error}")
        }
    }

    pub fn multi_paste_separator(&self) -> String {
        self.ui_id(
            "Ditto_Options_General",
            2090,
            "Multi-Paste clip separator ([LF] = line feed)",
        )
    }

    pub fn multi_paste_reverse(&self) -> String {
        self.fallback("Multi-paste in reverse order", "역순으로 다중 붙여넣기")
    }

    pub fn advanced_options(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_General", 2124, "Advanced", "고급")
    }

    pub fn elevated_paste(&self) -> String {
        self.fallback(
            "Elevated privileges to paste into elevated apps",
            "관리자 권한으로 실행 중인 앱에 붙여넣기",
        )
    }

    pub fn elevated_paste_hint(&self) -> String {
        self.fallback(
            "Windows asks for consent before Ditto sends keys to an elevated app.",
            "Ditto가 관리자 권한 앱에 키를 보내기 전에 Windows에서 사용자 동의를 요청합니다.",
        )
    }

    pub fn activation_delay(&self) -> String {
        self.fallback("Activate window delay (ms)", "창 활성화 지연 시간(ms)")
    }

    pub fn key_down_delay(&self) -> String {
        self.fallback("Send keys delay (ms)", "키 누르기 유지 시간(ms)")
    }

    pub fn clipboard_restore_delay(&self) -> String {
        self.fallback(
            "Clipboard restore delay after buffer paste (ms)",
            "버퍼 붙여넣기 후 클립보드 복원 지연 시간(ms)",
        )
    }

    pub fn paste_key_sequences(&self) -> String {
        self.fallback(
            "Copy, cut and paste key sequences",
            "복사, 잘라내기 및 붙여넣기 키 시퀀스",
        )
    }

    pub fn paste_key_syntax(&self) -> String {
        self.fallback(
            "Use ^ for Ctrl, + for Shift, % for Alt and @ for Win, e.g. ^v or +{INSERT}.",
            "Ctrl은 ^, Shift는 +, Alt는 %, Win은 @로 입력하세요. 예: ^v 또는 +{INSERT}.",
        )
    }

    pub fn default_paste_keys(&self) -> String {
        self.fallback("Default", "기본값")
    }

    pub fn paste_key_executable(&self) -> String {
        self.fallback("Executable", "실행 파일")
    }

    pub fn paste_executable_hint(&self) -> String {
        self.fallback(
            "Enter an executable name (e.g. notepad.exe). Empty sequences use the default.",
            "실행 파일 이름(예: notepad.exe)을 입력하세요. 키 시퀀스를 비워 두면 기본값을 사용합니다.",
        )
    }

    pub fn add_paste_executable(&self) -> String {
        self.fallback("Add executable", "실행 파일 추가")
    }

    pub fn remove_paste_executable(&self) -> String {
        self.fallback("Remove", "제거")
    }

    pub fn paste_executable_error(&self, row: usize) -> String {
        self.fallback(
            &format!("Row {row}: enter a unique executable name ending in .exe."),
            &format!("{row}행: .exe로 끝나는 중복되지 않은 실행 파일 이름을 입력하세요."),
        )
    }

    pub fn paste_sequence_error(&self, label: &str, action: &str) -> String {
        self.fallback(
            &format!("{label} ({action}): enter a valid key sequence."),
            &format!("{label} ({action}): 올바른 키 시퀀스를 입력하세요."),
        )
    }

    pub fn elevated_paste_disabled(&self) -> String {
        self.fallback(
            "Sending keys to elevated apps is disabled in Advanced options.",
            "고급 옵션에서 관리자 권한 앱으로 키 보내기가 꺼져 있습니다.",
        )
    }

    pub fn elevated_paste_cancelled(&self) -> String {
        self.fallback(
            "The Windows elevation request was canceled.",
            "Windows 권한 상승 요청이 취소되었습니다.",
        )
    }

    pub fn elevated_paste_failed(&self) -> String {
        self.fallback(
            "Ditto could not send keys to the elevated window.",
            "Ditto가 관리자 권한 창에 키를 보내지 못했습니다.",
        )
    }

    pub fn paste_clip_available(&self) -> String {
        self.fallback(
            "The clip is on the clipboard.",
            "클립이 클립보드에 있습니다.",
        )
    }

    pub fn send_paste_after_selection(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_General",
            1041,
            "Paste clip in active window after selection",
            "선택한 클립을 활성 창에 붙여넣기",
        )
    }

    pub fn send_paste_on_position_hotkeys(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Shortcuts",
            1042,
            "Send Paste (otherwise only copy to clipboard)",
            "붙여넣기 실행 (해제하면 클립보드에만 복사)",
        )
    }

    pub fn update_order_on_paste(&self) -> String {
        self.fallback(
            "Update clip order on paste",
            "붙여넣을 때 클립 순서 업데이트",
        )
    }

    pub fn update_order_on_ctrl_c(&self) -> String {
        self.fallback(
            "Update clip order on Ctrl+C",
            "Ctrl+C로 복사할 때 클립 순서 업데이트",
        )
    }

    pub fn save_multi_paste(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_General",
            1039,
            "Save multi-pastes",
            "다중 붙여넣기 결과 저장",
        )
    }

    pub fn slugify_separator(&self) -> String {
        self.fallback(
            "Slugify separator (default: -)",
            "Slugify 구분자 (기본값: -)",
        )
    }

    pub fn language_label(&self) -> String {
        format!("{}:", self.ui_id("Ditto_Options_General", 2069, "Language"))
    }

    pub fn about_language(&self) -> String {
        self.ui_id("Ditto_Options_General", 2073, "About Language")
    }

    pub fn about_language_message(&self, header: &LanguageHeader) -> String {
        if self.is_korean() {
            format!(
                "언어 - {}\n버전 - {}\n작성자 - {}\n참고 - {}",
                header.name, header.version, header.author, header.notes
            )
        } else {
            format!(
                "Language - {}\nVersion - {}\nAuthor - {}\nNotes - {}",
                header.name, header.version, header.author, header.notes
            )
        }
    }

    pub fn theme_label(&self) -> String {
        format!("{}:", self.ui_id("Ditto_Options_General", 2092, "Theme"))
    }

    pub fn follow_windows_theme(&self) -> String {
        self.ui_string("FollowWindowsTheme", "(Follow windows light/dark themes)")
    }

    pub fn open_themes_folder(&self) -> String {
        self.fallback("Open Themes Folder", "테마 폴더 열기")
    }

    pub fn import_legacy_database(&self) -> String {
        self.fallback("Import Legacy Database...", "기존 데이터베이스 가져오기...")
    }

    pub fn activate_ditto(&self) -> String {
        self.ui_id("Ditto_Options_Shortcuts", 2048, "Activate Ditto")
    }

    pub fn activate_ditto_extra(&self, index: usize) -> String {
        let base = match index {
            0 => self.ui_id("Ditto_Options_Shortcuts", 2064, "Activate Ditto"),
            _ => self.ui_id("Ditto_Options_Shortcuts", 2066, "Activate Ditto"),
        };
        format!("{base} ({})", index + 2)
    }

    pub fn text_only_paste(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Shortcuts",
            2070,
            "Text Only Paste",
            "텍스트만 붙여넣기",
        )
    }

    pub fn global_hotkeys(&self) -> String {
        self.ui_english(
            "Ditto_GlobalHotKeys",
            "Global Hot Keys",
            &self.fallback("Global Hot Keys", "전역 핫키"),
        )
    }

    pub fn global_hotkeys_description(&self) -> String {
        self.ui_english(
            "Ditto_GlobalHotKeys",
            "Description",
            &self.fallback("Description", "설명"),
        )
    }

    pub fn global_hotkeys_hotkey(&self) -> String {
        self.ui_english(
            "Ditto_GlobalHotKeys",
            "HotKey",
            &self.fallback("Hot Key", "핫키"),
        )
    }

    pub fn global_hotkeys_registered(&self) -> String {
        self.ui_english(
            "Ditto_GlobalHotKeys",
            "Registered",
            &self.fallback("Registered", "등록됨"),
        )
    }

    pub fn global_hotkeys_yes(&self) -> String {
        self.ui_english("Ditto_GlobalHotKeys", "Yes", &self.fallback("Yes", "예"))
    }

    pub fn global_hotkeys_error(&self) -> String {
        self.ui_english(
            "Ditto_GlobalHotKeys",
            "Error",
            &self.fallback("Error", "오류"),
        )
    }

    pub fn global_hotkeys_clip_prefix(&self) -> String {
        let raw = self.ui_english(
            "Ditto_GlobalHotKeys",
            "(Clip) ",
            &self.fallback("(Clip) ", "(클립) "),
        );
        if raw.ends_with(' ') {
            raw
        } else {
            format!("{raw} ")
        }
    }

    pub fn global_hotkeys_empty(&self) -> String {
        self.fallback(
            "No global hot keys are configured.",
            "설정된 전역 핫키가 없습니다.",
        )
    }

    pub fn qpk_reset(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            2144,
            "Reset",
            "재설정",
        )
    }

    pub fn qpk_shortcuts_for_command(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            2148,
            "Shortcuts for selected command:",
            "선택한 명령어 단축키:",
        )
    }

    pub fn qpk_remove(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_Quick_Paste_Keyboard", 2124, "Remove", "제거")
    }

    pub fn qpk_add(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_Quick_Paste_Keyboard", 2132, "Add", "추가")
    }

    pub fn qpk_assign(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_Quick_Paste_Keyboard", 1040, "Assign", "할당")
    }

    pub fn qpk_enable_second_keypress(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            2146,
            "Enable Second Keypress",
            "두 번째 키 활성화",
        )
    }

    pub fn qpk_first_keypress(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            2149,
            "First Keypress",
            "첫 번째 키",
        )
    }

    pub fn qpk_second_keypress(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            2147,
            "Second Keypress",
            "두 번째 키",
        )
    }

    pub fn qpk_keyboard_shortcut(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            2127,
            "Keyboard Shortcut",
            "키보드 단축키",
        )
    }

    pub fn qpk_mouse_click(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            2130,
            "Mouse Click",
            "마우스 클릭",
        )
    }

    pub fn qpk_enter_key(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            2135,
            "Enter Key",
            "엔터 키",
        )
    }

    pub fn qpk_shift(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            1042,
            "Shift",
            "시프트",
        )
    }

    pub fn qpk_control(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            2139,
            "Control",
            "컨트롤",
        )
    }

    pub fn qpk_alt(&self) -> String {
        self.ui_id_with_ko("Ditto_Options_Quick_Paste_Keyboard", 2140, "Alt", "알트")
    }

    pub fn qpk_command_column(&self) -> String {
        self.fallback("Command", "명령")
    }

    pub fn qpk_shortcut_column(&self) -> String {
        self.fallback("Shortcut", "단축키")
    }

    pub fn qpk_double_stroke_timeout(&self) -> String {
        self.fallback(
            "Double key stroke timeout (ms)",
            "두 번째 키 입력 제한 시간 (ms)",
        )
    }

    pub fn qpk_press_key(&self) -> String {
        self.fallback("Press a key…", "키를 누르세요…")
    }

    pub fn qpk_mouse_action(&self, button: MouseAction) -> String {
        match button {
            MouseAction::Click => self.fallback("Click", "클릭"),
            MouseAction::DoubleClick => self.fallback("Double Click", "더블 클릭"),
            MouseAction::RightClick => self.fallback("Right Click", "오른쪽 클릭"),
            MouseAction::MiddleClick => self.fallback("Middle Click", "가운데 클릭"),
        }
    }

    pub fn qpk_action_label(&self, action: QuickPasteAction) -> String {
        let ko = match action {
            QuickPasteAction::ShowDescription => "전체 설명 보기",
            QuickPasteAction::NextDescription => "다음 전체 설명",
            QuickPasteAction::PrevDescription => "이전 전체 설명",
            QuickPasteAction::ShowMenu => "컨텍스트 메뉴 표시",
            QuickPasteAction::NewGroup => "새 그룹",
            QuickPasteAction::CloseWindow => "창 닫기",
            QuickPasteAction::ShowGroups => "그룹 보기",
            QuickPasteAction::NewClip => "새 클립",
            QuickPasteAction::EditClip => "클립 편집",
            QuickPasteAction::CancelFilter => "필터 취소",
            QuickPasteAction::ToggleShowPersistent => "지속적 표시 전환",
            QuickPasteAction::PasteSelected => "선택한 항목 붙여넣기",
            QuickPasteAction::DeleteSelected => "선택한 항목 삭제",
            QuickPasteAction::ClipProperties => "클립 속성",
            QuickPasteAction::PasteSelectedPlainText => "선택한 항목 일반 텍스트로 붙여넣기",
            QuickPasteAction::MoveClipToGroup => "클립을 그룹으로 이동",
            QuickPasteAction::ShowInTaskbar => "옵션 - 작업 표시줄에 표시",
            QuickPasteAction::CompareSelectedClips => "선택한 클립 비교",
            QuickPasteAction::SelectLeftSideCompare => "비교용 왼쪽 파일 선택",
            QuickPasteAction::SelectRightSideAndDoCompare => "비교용 오른쪽 파일 선택 및 실행",
            QuickPasteAction::ExportToTextFile => "텍스트 파일로 내보내기",
            QuickPasteAction::ExportToQrCode => "QR 코드로 내보내기",
            QuickPasteAction::ExportToGoogleTranslate => "Google 번역으로 내보내기",
            QuickPasteAction::ExportToImageFile => "이미지 파일로 내보내기",
            QuickPasteAction::SaveCurrentClipboard => "현재 클립보드 저장",
            QuickPasteAction::MoveClipUp => "클립 위로 이동",
            QuickPasteAction::MoveClipDown => "클립 아래로 이동",
            QuickPasteAction::MoveClipTop => "클립 상단으로 이동",
            QuickPasteAction::FilterOnSelectedClip => "선택한 클립으로 필터링",
            QuickPasteAction::PasteUpperCase => "대문자로 붙여넣기",
            QuickPasteAction::PasteLowerCase => "소문자로 붙여넣기",
            QuickPasteAction::PasteCapitalize => "첫 글자 대문자로 붙여넣기",
            QuickPasteAction::PasteSentenceCase => "문장 첫 글자 대문자로 붙여넣기",
            QuickPasteAction::PasteRemoveLineFeeds => "줄바꿈 제거하여 붙여넣기",
            QuickPasteAction::PasteAddOneLineFeed => "줄바꿈 1개 추가하여 붙여넣기",
            QuickPasteAction::PasteAddTwoLineFeeds => "줄바꿈 2개 추가하여 붙여넣기",
            QuickPasteAction::PasteTypoglycemia => "타이포글리세미아 붙여넣기",
            QuickPasteAction::PastePosition1 => "1번 위치에 붙여넣기",
            QuickPasteAction::PastePosition2 => "2번 위치에 붙여넣기",
            QuickPasteAction::PastePosition3 => "3번 위치에 붙여넣기",
            QuickPasteAction::PastePosition4 => "4번 위치에 붙여넣기",
            QuickPasteAction::PastePosition5 => "5번 위치에 붙여넣기",
            QuickPasteAction::PastePosition6 => "6번 위치에 붙여넣기",
            QuickPasteAction::PastePosition7 => "7번 위치에 붙여넣기",
            QuickPasteAction::PastePosition8 => "8번 위치에 붙여넣기",
            QuickPasteAction::PastePosition9 => "9번 위치에 붙여넣기",
            QuickPasteAction::PastePosition10 => "10번 위치에 붙여넣기",
            QuickPasteAction::MakeTopSticky => "상단 고정 클립 만들기",
            QuickPasteAction::MakeLastSticky => "하단 고정 클립 설정",
            QuickPasteAction::RemoveSticky => "고정 설정 제거",
            QuickPasteAction::PasteAddCurrentTime => "현재 시간 추가하여 붙여넣기",
            QuickPasteAction::GlobalHotKeys => "글로벌 단축키",
            QuickPasteAction::DeleteClipData => "클립 데이터 삭제",
            QuickPasteAction::ImportClip => "클립 가져오기",
            QuickPasteAction::ReplaceTopStickyClip => "상단 고정 클립 교체",
            QuickPasteAction::ToggleClipboardConnection => "클립보드 연결 전환",
            QuickPasteAction::MoveSelectionUp => "선택 위로 이동",
            QuickPasteAction::MoveSelectionDown => "선택 아래로 이동",
            QuickPasteAction::ToggleDescriptionWordWrap => "설명 창 줄 바꿈 전환",
            QuickPasteAction::ApplyLastSearch => "마지막 검색 적용",
            QuickPasteAction::ToggleSearchMethod => "검색 방법 전환",
            QuickPasteAction::PasteDontMoveClip => "붙여넣기(클립 이동 안 함)",
            QuickPasteAction::PasteTrimWhiteSpace => "공백 제거하여 붙여넣기",
            QuickPasteAction::MoveClipLast => "클립 마지막으로 이동",
            QuickPasteAction::TransparencyNone => "투명도 없음",
            QuickPasteAction::Transparency5 => "투명도 5%",
            QuickPasteAction::Transparency10 => "투명도 10%",
            QuickPasteAction::Transparency15 => "투명도 15%",
            QuickPasteAction::Transparency20 => "투명도 20%",
            QuickPasteAction::Transparency25 => "투명도 25%",
            QuickPasteAction::Transparency30 => "투명도 30%",
            QuickPasteAction::Transparency35 => "투명도 35%",
            QuickPasteAction::Transparency40 => "투명도 40%",
            QuickPasteAction::TransparencyToggle => "투명도 전환",
            QuickPasteAction::TransparencyIncrease => "투명도 증가",
            QuickPasteAction::TransparencyDecrease => "투명도 감소",
            QuickPasteAction::EmailToBody => "이메일 본문에 내용 넣기",
            QuickPasteAction::Gmail => "Gmail 본문에 내용 넣기",
            QuickPasteAction::Slugify => "Slugify로 붙여넣기",
            QuickPasteAction::InvertCase => "대소문자 반전하여 붙여넣기",
            QuickPasteAction::CopySelection => "선택 항목 복사",
            QuickPasteAction::ForceCloseWindow => "창 강제 닫기",
            QuickPasteAction::RefreshList => "목록 새로 고침",
            QuickPasteAction::DeleteAllNonUsedClips => "사용하지 않는 클립 모두 삭제",
            QuickPasteAction::SetDragFileName => "드래그 파일 이름 설정",
            QuickPasteAction::PasteCamelCase => "CamelCase로 붙여넣기",
            QuickPasteAction::PasteMultiImageHorizontal => "다중 이미지 가로로 붙여넣기",
            QuickPasteAction::PasteMultiImageVertical => "다중 이미지 세로로 붙여넣기",
            QuickPasteAction::AsciiTextOnly => "ASCII 텍스트만 붙여넣기",
            QuickPasteAction::PastePosition1PlainText => "1번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::PastePosition2PlainText => "2번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::PastePosition3PlainText => "3번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::PastePosition4PlainText => "4번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::PastePosition5PlainText => "5번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::PastePosition6PlainText => "6번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::PastePosition7PlainText => "7번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::PastePosition8PlainText => "8번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::PastePosition9PlainText => "9번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::PastePosition10PlainText => "10번 위치 일반 텍스트 붙여넣기",
            QuickPasteAction::ExportToWebSearch => "웹에서 검색",
            QuickPasteAction::GenerateGuid => "GUID 생성하여 붙여넣기",
            QuickPasteAction::PastePosixifyPaths => "POSIX 경로로 붙여넣기",
            QuickPasteAction::PasteAsImage => "이미지로 붙여넣기",
            QuickPasteAction::ShowStarredClips => "별표 표시 클립 보기",
        };
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            action.xml_id(),
            action.default_english(),
            ko,
        )
    }

    pub fn press_shortcut(&self) -> String {
        self.fallback("Press a shortcut…", "단축키를 누르세요…")
    }

    pub fn reset_default(&self) -> String {
        self.fallback("Reset Default", "기본값 복원")
    }

    pub fn paste_position(&self) -> String {
        self.fallback("Paste position", "위치별 붙여넣기")
    }

    pub fn move_position_clip_to_top(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Shortcuts",
            1043,
            "Move clip to top after pasting by position",
            "위치로 붙여넣은 클립을 목록 맨 위로 이동",
        )
    }

    pub fn position_hotkeys_use_current_group(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Shortcuts",
            1044,
            "Use the selected group for position shortcuts",
            "위치 단축키에 현재 선택된 그룹 사용",
        )
    }

    pub fn unassigned_shortcut(&self) -> String {
        self.fallback("None", "없음")
    }

    pub fn shortcut_hint(&self) -> String {
        self.fallback(
            "Click a shortcut to change it. Backspace clears it.",
            "단축키를 클릭해 변경하거나 Backspace로 지웁니다.",
        )
    }

    pub fn position_shortcut_hint(&self) -> String {
        self.fallback(
            "Click a shortcut to change it. Backspace clears an optional shortcut.",
            "단축키를 클릭해 변경합니다. 선택 단축키는 Backspace로 지웁니다.",
        )
    }

    pub fn shortcut_in_use(&self, hotkey: Hotkey) -> String {
        if self.is_korean() {
            format!("{hotkey} 단축키가 이미 지정되어 있습니다.")
        } else {
            format!("The shortcut {hotkey} is already assigned.")
        }
    }

    pub fn too_many_global_shortcuts(&self) -> String {
        self.fallback("Too many global shortcuts.", "전역 단축키가 너무 많습니다.")
    }

    pub fn register_shortcut_error(&self, hotkey: Hotkey) -> String {
        if self.is_korean() {
            format!(
                "{hotkey} 단축키를 등록할 수 없습니다. Windows 또는 다른 앱에서 사용 중일 수 있습니다."
            )
        } else {
            format!("Could not register {hotkey}; Windows or another app may be using it.")
        }
    }

    pub fn shortcut_action_error(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("단축키 동작을 실행할 수 없습니다: {error:#}")
        } else {
            format!("Could not run the shortcut action: {error:#}")
        }
    }

    pub fn shortcut_target_unavailable(&self) -> String {
        self.fallback(
            "The previous window is no longer available.",
            "이전 창을 더 이상 사용할 수 없습니다.",
        )
    }

    pub fn shortcut_clipboard_busy(&self) -> String {
        self.fallback("The clipboard is busy.", "클립보드가 사용 중입니다.")
    }

    pub fn shortcut_clipboard_formats_unavailable(&self) -> String {
        self.fallback(
            "Clipboard formats are not registered.",
            "클립보드 형식이 등록되지 않았습니다.",
        )
    }

    pub fn shortcut_input_blocked(&self) -> String {
        self.fallback(
            "Windows blocked the keyboard input.",
            "Windows에서 키보드 입력을 차단했습니다.",
        )
    }

    pub fn read_clip_shortcut_error(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립의 단축키를 읽을 수 없습니다: {error}")
        } else {
            format!("Could not read the clip shortcut: {error}")
        }
    }

    pub fn settings_saved(&self) -> String {
        self.fallback("Settings saved.", "설정이 저장되었습니다.")
    }

    pub fn invalid_shortcut_status(&self) -> String {
        self.fallback(
            "Press a shortcut with Ctrl, Alt, Shift, or Win.",
            "Ctrl, Alt, Shift 또는 Win 키와 함께 단축키를 누르세요.",
        )
    }

    pub fn invalid_hotkey_error(&self) -> String {
        self.fallback(
            "Choose a modifier and a non-modifier key.",
            "보조 키와 일반 키를 함께 선택하세요.",
        )
    }

    pub fn whole_number_error(&self, label: &str) -> String {
        if self.is_korean() {
            format!("{label}: 0부터 {} 사이의 정수를 입력하세요.", u32::MAX)
        } else {
            format!("{label} must be a whole number from 0 to {}.", u32::MAX)
        }
    }

    pub fn copy_xml_hint(&self) -> String {
        self.fallback(
            "Copy XML files here, then reopen Options.",
            "여기에 XML 파일을 복사한 뒤 옵션을 다시 여세요.",
        )
    }

    pub fn open_themes_folder_error(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("테마 폴더를 열 수 없습니다: {error}")
        } else {
            format!("Could not open Themes folder: {error}")
        }
    }

    pub fn error_log(&self) -> String {
        self.fallback("Error Log", "오류 기록")
    }

    pub fn open_error_log(&self) -> String {
        self.fallback("Open Error Log", "오류 기록 열기")
    }

    pub fn error_log_hint(&self, path: &std::path::Path) -> String {
        if self.is_korean() {
            format!(
                "오류와 충돌 내용은 {}에 기록됩니다. 문제를 알릴 때 이 파일을 함께 보내 주세요.",
                path.display()
            )
        } else {
            format!(
                "Errors and crashes are written to {}. Include this file when you report a problem.",
                path.display()
            )
        }
    }

    pub fn open_error_log_error(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("오류 기록을 열 수 없습니다: {error}")
        } else {
            format!("Could not open the error log: {error}")
        }
    }

    pub fn crash_message(&self, path: &std::path::Path) -> String {
        if self.is_korean() {
            format!(
                "오류가 생겨 Ditto가 멈췄습니다. 자세한 내용은 {}에 저장했습니다.",
                path.display()
            )
        } else {
            format!(
                "Ditto stopped because of an error. Details were saved to {}.",
                path.display()
            )
        }
    }

    // --- Legacy import prompt & file picker ---

    pub fn import_legacy_title(&self) -> String {
        self.fallback(
            "Import Legacy Ditto Database",
            "기존 Ditto 데이터베이스 가져오기",
        )
    }

    pub fn import_legacy_prompt(&self) -> String {
        self.fallback(
            "An original Ditto database was found. Import its clipboard history into Ditto?",
            "기존 Ditto 데이터베이스를 찾았습니다. 클립보드 기록을 Ditto로 가져올까요?",
        )
    }

    pub fn skip(&self) -> String {
        self.fallback("Skip", "건너뛰기")
    }

    pub fn import(&self) -> String {
        self.ui_id("Ditto_Tray_Icon_Menu", 32854, "Import")
    }

    pub fn import_complete(&self, clips: usize, groups: usize, duplicates: usize) -> String {
        if self.is_korean() {
            format!(
                "가져오기가 완료되었습니다.\n\n가져온 클립: {clips}\n가져온 그룹: {groups}\n건너뛴 중복 클립: {duplicates}"
            )
        } else {
            format!(
                "Import complete.\n\nClips imported: {clips}\nGroups imported: {groups}\nDuplicate clips skipped: {duplicates}"
            )
        }
    }

    pub fn file_filter_ditto_db(&self) -> String {
        self.fallback("Ditto databases (*.db)", "Ditto 데이터베이스 (*.db)")
    }

    pub fn compare_menu(&self) -> String {
        self.ui_english("Ditto_Right_Click_Menu", "Compare", "Compare")
    }

    pub fn compare_select_left(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32893,
            "Select Left Text",
            "왼쪽 텍스트 선택",
        )
    }

    pub fn compare_against_left(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32894,
            "Select Right Text And Compare Against Left",
            "오른쪽 텍스트 선택 후 비교",
        )
    }

    pub fn compare_selected(&self) -> String {
        self.ui_id_with_ko("Ditto_Right_Click_Menu", 32895, "Compare", "비교")
    }

    pub fn import_export_menu(&self) -> String {
        self.ui_english("Ditto_Right_Click_Menu", "Import/Export", "Import/Export")
    }

    pub fn import_clips(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32855,
            "Import Clip(s)",
            "클립 가져오기",
        )
    }

    pub fn export_clips(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32853,
            "Export Clip(s)",
            "클립 내보내기",
        )
    }

    pub fn export_clips_to_text(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32889,
            "Export Clip(s) to Text File(s)",
            "클립을 텍스트 파일로 내보내기",
        )
    }

    pub fn export_clips_to_image(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32902,
            "Export Clip(s) to Image File(s)",
            "클립을 이미지 파일로 내보내기",
        )
    }

    pub fn tray_import_clips(&self) -> String {
        self.fallback("Import Clip(s)...", "클립 가져오기...")
    }

    pub fn import_clips_title(&self) -> String {
        self.fallback("Import Clips", "클립 가져오기")
    }

    pub fn export_clips_title(&self) -> String {
        self.fallback("Export Clips", "클립 내보내기")
    }

    pub fn file_filter_exported_clips(&self) -> String {
        self.fallback("Exported Ditto Clips (.dto)", "내보낸 Ditto 클립 (.dto)")
    }

    pub fn file_filter_text_clips(&self) -> String {
        self.fallback("Exported Ditto Clips (.txt)", "내보낸 Ditto 클립 (.txt)")
    }

    pub fn import_clips_done(&self, count: usize) -> String {
        let prefix = self.ui_string(
            "Import_Successfully",
            &self.fallback("Successfully imported", "성공적으로 가져옴"),
        );
        let noun = if count == 1 {
            self.ui_string("Clip", &self.fallback("clip", "클립"))
        } else {
            self.ui_string("Clips", &self.fallback("clips", "클립"))
        };
        format!("{prefix} {count} {noun}")
    }

    pub fn err_import_clips(&self, error: &impl std::fmt::Display) -> String {
        let message = self.ui_string(
            "Error_Importing",
            &self.fallback("Error importing exported clip", "클립 가져오기 오류"),
        );
        format!("{message}: {error}")
    }

    pub fn err_export_clips(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립을 내보낼 수 없습니다: {error}")
        } else {
            format!("Could not export clips: {error}")
        }
    }

    pub fn export_nothing_to_write(&self, image: bool) -> String {
        match (image, self.is_korean()) {
            (true, true) => "선택한 클립에 이미지가 없습니다.".into(),
            (true, false) => "The selected clips have no image.".into(),
            (false, true) => "선택한 클립에 텍스트가 없습니다.".into(),
            (false, false) => "The selected clips have no text.".into(),
        }
    }

    pub fn compare_needs_two_clips(&self) -> String {
        self.fallback(
            "Select two clips to compare.",
            "비교할 클립 두 개를 선택하세요.",
        )
    }

    pub fn compare_needs_left(&self) -> String {
        self.fallback(
            "Choose Select Left Text on another clip first.",
            "먼저 다른 클립에서 왼쪽 텍스트 선택을 고르세요.",
        )
    }

    pub fn compare_needs_text(&self) -> String {
        self.fallback(
            "Both clips need text to compare.",
            "비교하려면 두 클립 모두 텍스트가 있어야 합니다.",
        )
    }

    pub fn compare_no_app(&self) -> String {
        self.fallback(
            "No compare program was found. Install WinMerge or Beyond Compare, or set one in Options > Quick Paste.",
            "비교 프로그램을 찾지 못했습니다. WinMerge나 Beyond Compare를 설치하거나 옵션 > 빠른 붙여넣기에서 지정하세요.",
        )
    }

    pub fn err_compare(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립을 비교할 수 없습니다: {error}")
        } else {
            format!("Could not compare clips: {error}")
        }
    }

    pub fn diff_app_label(&self) -> String {
        self.fallback("Compare program", "비교 프로그램")
    }

    pub fn set_drag_file_name(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Right_Click_Menu",
            32970,
            "Set Drag File Name",
            "드래그 파일 이름 설정",
        )
    }

    pub fn drag_file_name_placeholder(&self) -> String {
        self.fallback(
            "File name for clips dragged in the next 2 minutes",
            "앞으로 2분 동안 끌어 놓는 클립의 파일 이름",
        )
    }

    pub fn file_drop_on_drag(&self) -> String {
        self.fallback(
            "Add file drop when dragging clips",
            "클립을 끌 때 파일로도 놓을 수 있게 하기",
        )
    }

    pub fn err_drag_clips(&self, error: &impl std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립을 끌어 놓을 수 없습니다: {error}")
        } else {
            format!("Could not drag the clips: {error}")
        }
    }

    pub fn diff_app_placeholder(&self) -> String {
        self.fallback(
            "Find automatically (Beyond Compare, WinMerge, …)",
            "자동으로 찾기 (Beyond Compare, WinMerge 등)",
        )
    }

    pub fn file_filter_all(&self) -> String {
        self.fallback("All files (*.*)", "모든 파일 (*.*)")
    }

    pub fn view_full_description(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32793, "View Full Description")
    }

    pub fn view_as_qr_code(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32887, "View as QRCode")
    }

    pub fn export_to_google_translate(&self) -> String {
        self.ui_id(
            "Ditto_Right_Click_Menu",
            32900,
            "Export to Google Translate",
        )
    }

    pub fn export_to_web_search(&self) -> String {
        self.fallback("Search the Web", "웹에서 검색")
    }

    pub fn email_content_in_body(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32951, "EMail, Content In Body")
    }

    pub fn gmail_content_in_body(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32952, "Gmail, Content In Body")
    }

    pub fn send_needs_text(&self) -> String {
        self.fallback(
            "Select a clip with text first.",
            "먼저 텍스트가 있는 클립을 선택하세요.",
        )
    }

    pub fn send_bad_address(&self) -> String {
        self.fallback(
            "The web address in Options must start with https:// or http://.",
            "옵션의 웹 주소는 https:// 또는 http://로 시작해야 합니다.",
        )
    }

    pub fn qr_code_too_long(&self) -> String {
        self.fallback(
            "This clip is too long for a QR code.",
            "이 클립은 QR 코드로 만들기에 너무 깁니다.",
        )
    }

    // --- Update check ---

    pub fn check_for_updates(&self) -> String {
        self.fallback(
            "Check for new Ditto versions once a day",
            "하루에 한 번 새 Ditto 버전 확인",
        )
    }

    pub fn update_available_title(&self) -> String {
        self.fallback("A new Ditto is available", "새 Ditto가 나왔습니다")
    }

    pub fn update_available_text(&self, version: &str) -> String {
        if self.is_korean() {
            format!("Ditto {version}을(를) 받을 수 있습니다. 눌러서 릴리스 페이지를 여세요.")
        } else {
            format!("Ditto {version} is out. Click to open its release page.")
        }
    }

    // --- History encryption ---

    pub fn encrypt_history(&self) -> String {
        self.fallback(
            "Encrypt clipboard history (takes effect when Ditto restarts)",
            "클립보드 기록 암호화 (Ditto를 다시 시작하면 적용)",
        )
    }

    pub fn encrypt_history_hint(&self) -> String {
        self.fallback(
            "The key is protected for your Windows account and kept in history.key next to the settings. Backups made while encrypted need that key too, so keep history.key with them. The file from before the change stays next to the database until you delete it.",
            "키는 Windows 계정 전용으로 보호되어 설정 옆 history.key에 저장됩니다. 암호화된 동안 만든 백업도 이 키가 있어야 열리므로 history.key를 함께 보관하세요. 바꾸기 전 파일은 지울 때까지 데이터베이스 옆에 남습니다.",
        )
    }

    // --- Delete Clip Data ---

    pub fn delete_clip_data(&self) -> String {
        self.ui_id(
            "Ditto_Right_Click_Menu",
            32934,
            &self.ui_id("Ditto_DeleteClipData", -1, "Delete Clip Data"),
        )
    }

    pub fn delete_data_intro(&self) -> String {
        self.ui_id(
            "Ditto_DeleteClipData",
            2126,
            "Each clip in Ditto is made of multiple clipboard items, all clipboard items in Ditto are listed below.",
        )
    }

    pub fn delete_data_title(&self) -> String {
        self.ui_id("Ditto_DeleteClipData", 1042, "Title")
    }

    pub fn delete_data_used_range(&self) -> String {
        self.ui_id("Ditto_DeleteClipData", 1044, "Last Used Range")
    }

    pub fn delete_data_format(&self) -> String {
        self.ui_id("Ditto_DeleteClipData", 1045, "Format")
    }

    pub fn delete_data_search(&self) -> String {
        self.ui_id("Ditto_DeleteClipData", 1040, "Search")
    }

    pub fn delete_data_selected_count(&self) -> String {
        self.ui_id("Ditto_DeleteClipData", 2117, "Selected Count")
    }

    pub fn delete_data_selected_size(&self) -> String {
        self.ui_id("Ditto_DeleteClipData", 2116, "Selected Size")
    }

    pub fn delete_data_delete(&self) -> String {
        self.ui_id("Ditto_DeleteClipData", 2118, "Delete")
    }

    pub fn delete_data_all_formats(&self) -> String {
        self.fallback("All formats", "모든 형식")
    }

    pub fn delete_data_date_hint(&self) -> String {
        self.fallback(
            "Dates are YYYY-MM-DD. Leave both empty for any date.",
            "날짜는 YYYY-MM-DD 형식입니다. 둘 다 비우면 모든 날짜가 대상입니다.",
        )
    }

    pub fn delete_data_bad_date(&self) -> String {
        self.fallback(
            "Enter both dates as YYYY-MM-DD, with the first on or before the second.",
            "두 날짜를 YYYY-MM-DD 형식으로, 앞 날짜가 뒤 날짜보다 늦지 않게 입력하세요.",
        )
    }

    pub fn delete_data_clips(&self, clips: i64) -> String {
        if self.is_korean() {
            format!("클립 {clips}개")
        } else if clips == 1 {
            "1 clip".to_owned()
        } else {
            format!("{clips} clips")
        }
    }

    pub fn delete_data_biggest(&self, shown: usize) -> String {
        if self.is_korean() {
            format!("가장 큰 항목 {shown}개")
        } else {
            format!("The {shown} biggest items")
        }
    }

    pub fn delete_data_confirm(&self, items: i64, clips: i64) -> String {
        if self.is_korean() {
            format!(
                "찾은 클립보드 항목 {items}개를 모두 삭제합니다. 남은 형식이 없는 클립 {clips}개까지는 클립도 함께 지워질 수 있습니다. 되돌릴 수 없습니다."
            )
        } else {
            format!(
                "This deletes all {items} clipboard items found. Up to {clips} clips with no formats left are deleted with them. This can't be undone."
            )
        }
    }

    pub fn delete_data_done(&self, items: i64, clips: i64) -> String {
        if self.is_korean() {
            format!("클립보드 항목 {items}개와 클립 {clips}개를 삭제했습니다.")
        } else {
            format!("Deleted {items} clipboard items and {clips} clips.")
        }
    }

    pub fn delete_data_nothing(&self) -> String {
        self.fallback("Nothing matches.", "일치하는 항목이 없습니다.")
    }

    pub fn delete_data_error(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립 데이터를 처리하지 못했습니다: {error}")
        } else {
            format!("Could not work with clip data: {error}")
        }
    }

    pub fn web_search_url_label(&self) -> String {
        self.fallback("Web search address", "웹 검색 주소")
    }

    pub fn translate_url_label(&self) -> String {
        self.fallback("Translate address", "번역 주소")
    }

    pub fn qr_code_url_label(&self) -> String {
        self.fallback("QR code site", "QR 코드 사이트")
    }

    pub fn qr_code_url_placeholder(&self) -> String {
        self.fallback(
            "Empty shows the QR code in Ditto",
            "비워 두면 Ditto에서 QR 코드를 보여 줍니다",
        )
    }

    pub fn send_url_hint(&self) -> String {
        self.fallback(
            "%s becomes the clip's text. The QR code site gets the text at the end.",
            "%s 자리에 클립 텍스트가 들어갑니다. QR 코드 사이트는 주소 끝에 텍스트를 붙입니다.",
        )
    }

    pub fn filter_on_selected_clip(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32910, "Filter On Selected Clip")
    }

    pub fn edit_clip(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32860, "Edit Clip")
    }

    pub fn new_clip(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32867, "New Clip")
    }

    pub fn clip_properties_menu(&self) -> String {
        let label = self.ui_id_with_ko("Ditto_Right_Click_Menu", 32776, "Properties", "속성");
        format!("{label}...")
    }

    pub fn clip_properties(&self) -> String {
        self.ui_id_with_ko(
            "Ditto_Options_Quick_Paste_Keyboard",
            25,
            "Clip Properties",
            "클립 속성",
        )
    }

    pub fn clip_shortcut(&self) -> String {
        self.ui_id_with_ko("Ditto_Clip_Properties", 2039, "Shortcut", "단축키")
    }

    pub fn global_clip_shortcut(&self) -> String {
        self.ui_id_with_ko("Ditto_Clip_Properties", 1026, "Global Hot Key", "전역 핫키")
    }

    pub fn editor_title(&self) -> String {
        self.ui_string("Ditto_Edit", "Ditto Editor")
    }

    pub fn editor_new(&self) -> String {
        self.ui_string("New", "New")
    }

    pub fn editor_save(&self) -> String {
        self.ui_string("Save", "Save")
    }

    pub fn editor_save_all(&self) -> String {
        self.ui_string("Save_All", "Save All")
    }

    pub fn editor_save_close_copy(&self) -> String {
        self.ui_string("Save_Close", "Save, Close and Copy")
    }

    pub fn editor_close(&self) -> String {
        self.ui_id("Ditto_GlobalHotKeys", 2, "Close")
    }

    pub fn editor_clip_fallback(&self) -> String {
        self.ui_string("Clip", "Clip")
    }

    pub fn editor_clip_text_aria(&self) -> String {
        self.fallback("Clip text", "클립 텍스트")
    }

    pub fn editor_update_description(&self) -> String {
        self.ui_string("Update_Desc", "Update clip description on save?")
    }

    pub fn editor_confirm_save(&self) -> String {
        self.ui_string("SaveChanges", "Save changes before closing?")
    }

    pub fn editor_dont_save(&self) -> String {
        self.fallback("Don't Save", "저장 안 함")
    }

    pub fn editor_enter_text(&self) -> String {
        self.fallback(
            "Enter some text before saving the clip.",
            "클립을 저장하기 전에 텍스트를 입력하세요.",
        )
    }

    pub fn editor_clip_saved(&self) -> String {
        self.fallback("Clip saved.", "클립이 저장되었습니다.")
    }

    pub fn editor_save_error(&self, error: &dyn std::fmt::Display) -> String {
        format!(
            "{}: {error}",
            self.ui_string("ErrorSaving", "Could not save the clip")
        )
    }

    pub fn editor_copy_error(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립을 복사할 수 없습니다: {error}")
        } else {
            format!("Could not copy the clip: {error}")
        }
    }

    pub fn description_title(&self) -> String {
        let label = self.ui_id("Ditto_Options_General", 2053, "Description");
        let label = if label == "Description" {
            self.fallback("Description", "설명")
        } else {
            label
        };
        format!("Ditto {label}")
    }

    pub fn description_full_text_aria(&self) -> String {
        self.fallback("Full clip text", "전체 클립 텍스트")
    }

    pub fn description_footer(&self, chars: usize, words: usize) -> String {
        if self.is_korean() {
            format!("길이: {chars}  |  단어: {words}")
        } else {
            format!("Length: {chars}  |  Words: {words}")
        }
    }

    pub fn editor_preview(&self) -> String {
        self.fallback("Preview", "미리 보기")
    }

    pub fn editor_bold(&self) -> String {
        self.fallback("Bold", "굵게")
    }

    pub fn editor_italic(&self) -> String {
        self.fallback("Italic", "기울임")
    }

    pub fn editor_underline(&self) -> String {
        self.fallback("Underline", "밑줄")
    }

    pub fn editor_strikethrough(&self) -> String {
        self.fallback("Strikethrough", "취소선")
    }

    pub fn editor_color_name(&self, name: &str) -> String {
        match name {
            "Default" => self.fallback("Default", "기본"),
            "Red" => self.fallback("Red", "빨강"),
            "Blue" => self.fallback("Blue", "파랑"),
            "Green" => self.fallback("Green", "초록"),
            "Orange" => self.fallback("Orange", "주황"),
            "Purple" => self.fallback("Purple", "보라"),
            other => other.to_owned(),
        }
    }

    pub fn description_view_rtf(&self) -> String {
        self.fallback("View RTF", "RTF 보기")
    }

    pub fn description_view_html(&self) -> String {
        self.fallback("View HTML", "HTML 보기")
    }

    pub fn description_view_text(&self) -> String {
        self.fallback("View Text", "텍스트 보기")
    }

    pub fn description_view_image(&self) -> String {
        self.fallback("View Image", "이미지 보기")
    }

    pub fn description_actual_size(&self) -> String {
        self.fallback("Actual Size", "실제 크기")
    }

    pub fn description_fit_image(&self) -> String {
        self.fallback("Scale Image to Fit Window", "창에 맞게 이미지 크기 조정")
    }

    pub fn description_wrap_off(&self) -> String {
        self.fallback("Turn Off Text Wrap", "자동 줄 바꿈 끄기")
    }

    pub fn description_wrap_on(&self) -> String {
        self.fallback("Wrap Text", "자동 줄 바꿈")
    }

    pub fn search_options(&self) -> String {
        self.ui_string("SearchOptionsTooltip", "Search Options")
    }

    pub fn search_description(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32873, "Search Description")
    }

    pub fn search_full_text(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32874, "Search Full Text")
    }

    pub fn search_quick_paste(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32875, "Search Quick Paste")
    }

    pub fn search_contains(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32876, "Contains Text Search")
    }

    pub fn search_regex(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32899, "Regular Expression Search")
    }

    pub fn search_wildcard(&self) -> String {
        self.ui_id("Ditto_Right_Click_Menu", 32903, "Wildcard Search")
    }

    pub fn show_starred_clips(&self) -> String {
        self.fallback("Show Starred Clips", "별표 표시된 클립 보기")
    }

    pub fn star_clip(&self) -> String {
        self.fallback("Star Clip", "클립에 별표 표시")
    }

    pub fn unstar_clip(&self) -> String {
        self.fallback("Unstar Clip", "클립 별표 해제")
    }

    pub fn quick_paste_text(&self) -> String {
        self.ui_id("Ditto_Clip_Properties", 2125, "Quick Paste Text")
    }

    pub fn quick_paste_text_menu(&self) -> String {
        format!("{}...", self.quick_paste_text())
    }

    pub fn no_starred_clips(&self) -> String {
        self.fallback(
            "There are no starred clips.",
            "별표 표시된 클립이 없습니다.",
        )
    }

    pub fn err_save_search_settings(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("검색 설정을 저장할 수 없습니다: {error}")
        } else {
            format!("Could not save search settings: {error}")
        }
    }

    pub fn err_clip_not_found(&self) -> String {
        self.fallback(
            "The clip no longer exists.",
            "클립이 더 이상 존재하지 않습니다.",
        )
    }

    pub fn err_read_quick_paste_text(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("빠른 붙여넣기 텍스트를 읽을 수 없습니다: {error}")
        } else {
            format!("Could not read Quick Paste text: {error}")
        }
    }

    pub fn err_save_quick_paste_text(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("빠른 붙여넣기 텍스트를 저장할 수 없습니다: {error}")
        } else {
            format!("Could not save Quick Paste text: {error}")
        }
    }

    pub fn err_change_starred(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("별표 상태를 변경할 수 없습니다: {error}")
        } else {
            format!("Could not change starred status: {error}")
        }
    }

    pub fn no_editable_text(&self) -> String {
        self.fallback(
            "The selected clips do not contain editable text.",
            "선택한 클립에 편집 가능한 텍스트가 없습니다.",
        )
    }

    pub fn open_selected_clips_error(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("선택한 클립을 열 수 없습니다: {error}")
        } else {
            format!("Could not open the selected clips: {error}")
        }
    }

    pub fn open_clip_editor_error(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립 편집기를 열 수 없습니다: {error}")
        } else {
            format!("Could not open the clip editor: {error}")
        }
    }

    pub fn read_clip_description_error(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("클립 설명을 읽을 수 없습니다: {error}")
        } else {
            format!("Could not read clip description: {error}")
        }
    }

    pub fn open_description_window_error(&self, error: &dyn std::fmt::Display) -> String {
        if self.is_korean() {
            format!("설명 창을 열 수 없습니다: {error}")
        } else {
            format!("Could not open the description window: {error}")
        }
    }
}

fn decode_xml_bytes(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut output = String::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                output.push_str(valid);
                break;
            }
            Err(error) => {
                let (valid, tail) = rest.split_at(error.valid_up_to());
                if let Ok(valid) = std::str::from_utf8(valid) {
                    output.push_str(valid);
                }
                output.push(char::from(tail[0]));
                rest = &tail[1..];
            }
        }
    }
    output
}

fn escape_bare_ampersands(xml: &str) -> String {
    if !xml.contains('&') {
        return xml.to_owned();
    }
    let mut output = String::with_capacity(xml.len() + 32);
    let bytes = xml.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if is_xml_entity(&xml[i + 1..]) {
                output.push('&');
            } else {
                output.push_str("&amp;");
            }
            i += 1;
        } else {
            let ch = xml[i..].chars().next().unwrap();
            output.push(ch);
            i += ch.len_utf8();
        }
    }
    output
}

fn is_xml_entity(after_amp: &str) -> bool {
    if after_amp.starts_with("amp;")
        || after_amp.starts_with("lt;")
        || after_amp.starts_with("gt;")
        || after_amp.starts_with("quot;")
        || after_amp.starts_with("apos;")
    {
        return true;
    }
    if let Some(rest) = after_amp.strip_prefix("#x")
        && let Some(end) = rest.find(';')
    {
        return end > 0 && rest[..end].bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    if let Some(rest) = after_amp.strip_prefix('#')
        && let Some(end) = rest.find(';')
    {
        return end > 0 && rest[..end].bytes().all(|byte| byte.is_ascii_digit());
    }
    false
}

fn strip_shortcut(text: &str) -> &str {
    text.split('\t').next().unwrap_or(text)
}

fn strip_mnemonic(text: &str) -> String {
    let mut text = text.to_owned();
    // Strip trailing CJK-style accelerator suffixes like "(&A)" or "(&O)"
    if text.len() >= 4 {
        let bytes = text.as_bytes();
        let len = bytes.len();
        if bytes[len - 4] == b'('
            && bytes[len - 3] == b'&'
            && bytes[len - 2].is_ascii_alphanumeric()
            && bytes[len - 1] == b')'
        {
            text.truncate(len - 4);
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&' {
            match chars.peek() {
                Some('&') => {
                    out.push('&');
                    chars.next();
                }
                Some(next) if !next.is_whitespace() => {
                    // Mnemonic marker before an accelerator character; skip the '&'.
                }
                _ => out.push('&'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ships_and_parses_every_original_ditto_language_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let names = languages.names();
        assert_eq!(names.len(), BUILT_INS.len());
        assert!(names.iter().any(|name| name == "English"));
        assert!(names.iter().any(|name| name == "Korean"));
        for name in &names {
            let lang = languages.load(Some(name))?;
            assert_eq!(lang.header.name, *name);
        }
        Ok(())
    }

    #[test]
    fn localizes_capture_controls() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let languages = Languages::new(directory.path().into());
        let ko = languages.load(Some("Korean"))?;
        assert_eq!(ko.clipboard_connection(true), "클립보드 연결 해제");
        assert_eq!(ko.clipboard_connection(false), "클립보드 연결");
        assert_eq!(ko.save_current_clipboard(), "현재 클립보드 저장");
        assert_eq!(ko.copy_and_save_clipboard(), "복사 및 현재 클립보드 저장");
        assert_eq!(ko.capture_regex_pattern(), "정규식");
        Ok(())
    }

    #[test]
    fn localizes_copy_selection_and_paste_behavior_options() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;

        assert_eq!(en.copy_selection(), "Copy Selection");
        assert_eq!(ko.copy_selection(), "선택 항목 복사");
        assert!(ko.send_paste_after_selection().contains("붙여넣기"));
        assert!(ko.send_paste_on_position_hotkeys().contains("클립보드"));
        assert!(ko.update_order_on_paste().contains("클립 순서"));
        assert!(ko.update_order_on_ctrl_c().contains("Ctrl+C"));
        assert!(ko.save_multi_paste().contains("저장"));
        assert!(ko.slugify_separator().contains("구분자"));
        Ok(())
    }

    #[test]
    fn localizes_advanced_paste_options() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        assert_eq!(en.advanced_options(), "Advanced");
        assert!(ko.advanced_options().contains("고급"));
        assert!(ko.elevated_paste().contains("관리자 권한"));
        assert!(ko.activation_delay().contains("활성화"));
        assert!(ko.key_down_delay().contains("유지"));
        assert!(ko.clipboard_restore_delay().contains("복원"));
        assert!(ko.paste_executable_hint().contains("실행 파일"));
        assert!(ko.elevated_paste_cancelled().contains("취소"));
        Ok(())
    }

    #[test]
    fn localizes_the_error_log() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        let log = std::path::Path::new(r"C:\Ditto\Ditto.log");
        assert_eq!(en.open_error_log(), "Open Error Log");
        assert_eq!(ko.open_error_log(), "오류 기록 열기");
        assert_eq!(ko.error_log(), "오류 기록");
        assert_eq!(
            ko.crash_message(log),
            r"오류가 생겨 Ditto가 멈췄습니다. 자세한 내용은 C:\Ditto\Ditto.log에 저장했습니다."
        );
        assert!(en.error_log_hint(log).contains(r"C:\Ditto\Ditto.log"));
        Ok(())
    }

    #[test]
    fn localizes_the_search_and_transparency_actions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        assert_eq!(en.filter_on_selected_clip(), "Filter On Selected Clip");
        assert_eq!(ko.filter_on_selected_clip(), "선택한 클립 필터링");
        for (action, english) in [
            (
                QuickPasteAction::FilterOnSelectedClip,
                "Filter On Selected Clip",
            ),
            (QuickPasteAction::ApplyLastSearch, "Apply Last Search"),
            (QuickPasteAction::ToggleSearchMethod, "Toggle Search Method"),
            (QuickPasteAction::TransparencyNone, "Set Transparency None"),
            (QuickPasteAction::Transparency25, "Set Transparency 25%"),
            (QuickPasteAction::ImportClip, "Import Clip"),
            (QuickPasteAction::MoveClipLast, "Move Clip Last"),
        ] {
            assert_eq!(en.qpk_action_label(action), english);
            assert_ne!(ko.qpk_action_label(action), english);
        }
        assert_eq!(
            ko.qpk_action_label(QuickPasteAction::ImportClip),
            "클립 가져오기"
        );
        Ok(())
    }

    #[test]
    fn localizes_the_send_actions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        assert_eq!(en.view_as_qr_code(), "View as QRCode");
        assert_eq!(ko.view_as_qr_code(), "QR 코드로 보기");
        assert_eq!(ko.export_to_google_translate(), "Google 번역으로 내보내기");
        assert_eq!(ko.gmail_content_in_body(), "Gmail 본문에 내용 포함");
        assert_eq!(ko.export_to_web_search(), "웹에서 검색");
        assert_eq!(
            en.qpk_action_label(QuickPasteAction::ExportToWebSearch),
            "Export To Web Search"
        );
        assert_eq!(
            ko.qpk_action_label(QuickPasteAction::Gmail),
            "Gmail 본문에 내용 넣기"
        );
        assert!(ko.qr_code_too_long().contains("QR"));
        Ok(())
    }

    #[test]
    fn localizes_the_update_check() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        assert_eq!(
            en.check_for_updates(),
            "Check for new Ditto versions once a day"
        );
        assert!(ko.check_for_updates().contains("버전"));
        assert!(ko.update_available_text("0.0.2").contains("0.0.2"));
        Ok(())
    }

    #[test]
    fn localizes_history_encryption() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        assert!(
            en.encrypt_history()
                .starts_with("Encrypt clipboard history")
        );
        assert!(ko.encrypt_history().contains("암호화"));
        assert!(ko.encrypt_history_hint().contains("history.key"));
        Ok(())
    }

    #[test]
    fn localizes_delete_clip_data() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        assert_eq!(en.delete_clip_data(), "Delete Clip Data");
        assert_eq!(ko.delete_clip_data(), "클립 데이터 삭제");
        assert_eq!(en.delete_data_used_range(), "Last Used Range");
        assert_eq!(ko.delete_data_used_range(), "마지막 사용 범위");
        assert_eq!(ko.delete_data_delete(), "삭제");
        assert_eq!(
            ko.qpk_action_label(QuickPasteAction::DeleteClipData),
            "클립 데이터 삭제"
        );
        assert_eq!(en.delete_data_clips(1), "1 clip");
        assert!(en.delete_data_confirm(3, 2).contains("all 3"));
        Ok(())
    }

    #[test]
    fn localizes_stats() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        assert_eq!(en.stats_tab(), "Stats");
        assert_eq!(ko.stats_tab(), "통계");
        assert_eq!(en.stats_trip_odometer(), "Trip Odometer");
        assert_eq!(ko.stats_pastes(), "붙여넣기 횟수");
        assert_eq!(ko.stats_remove_all(), "모두 삭제");
        assert_eq!(ko.stats_database_size(), "데이터베이스 크기");
        assert_eq!(
            en.remove_all_prompt(),
            "This will remove all Copy Entries!\n\nContinue?"
        );
        assert_eq!(
            ko.remove_all_prompt(),
            "모든 복사 항목이 삭제됩니다!\n\n계속하시겠습니까?"
        );
        assert_eq!(en.stats_days_hours_minutes(2, 3, 4), "2.3.4 (D.H.M)");
        assert_eq!(ko.stats_days_hours_minutes(2, 3, 4), "2일 3시간 4분");
        Ok(())
    }

    #[test]
    fn localizes_supported_types() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        assert_eq!(en.supported_types_tab(), "Supported Types");
        assert_eq!(ko.supported_types_tab(), "지원 형식");
        assert_eq!(en.supported_types_add(), "Add");
        assert_eq!(ko.supported_types_delete(), "삭제");
        assert_eq!(ko.supported_types_current(), "현재 클립보드 형식");
        assert_eq!(ko.supported_types_primary(), "주 클립보드 형식");
        assert_eq!(ko.supported_types_custom(), "사용자 정의 형식");
        assert_eq!(en.supported_types_add_title(), "Add Supported Type");
        assert_eq!(ko.supported_types_add_title(), "지원 형식 추가");
        assert!(ko.supported_types_clipboard_empty().contains("클립보드"));
        Ok(())
    }

    #[test]
    fn localizes_dragging_clips_out() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;
        assert_eq!(en.set_drag_file_name(), "Set Drag File Name");
        assert_eq!(ko.set_drag_file_name(), "드래그 파일 이름 설정");
        assert_eq!(en.file_drop_on_drag(), "Add file drop when dragging clips");
        assert!(ko.file_drop_on_drag().contains("파일"));
        assert!(ko.drag_file_name_placeholder().contains("2분"));
        assert!(ko.err_drag_clips(&"x").contains("끌어"));
        Ok(())
    }

    #[test]
    fn localizes_copy_buffers_and_clip_shortcuts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;

        assert_eq!(en.tab_copy_buffers(), "Copy Buffers");
        assert_eq!(ko.tab_copy_buffers(), "복사 버퍼");
        for position in 1..=ditto_core::BUFFER_COUNT {
            assert_eq!(
                en.copy_buffer_title(position),
                format!("Copy Buffer {position}")
            );
            assert_eq!(
                ko.copy_buffer_title(position),
                format!("복사 버퍼 {position}")
            );
        }
        assert_eq!(ko.copy_buffer_cut(), "잘라내기");
        assert_eq!(ko.copy_buffer_sound(), "복사 시 소리 재생");
        assert_eq!(ko.paste_position(), "위치별 붙여넣기");
        assert_eq!(en.unassigned_shortcut(), "None");
        assert_eq!(ko.unassigned_shortcut(), "없음");
        assert_eq!(en.clip_properties_menu(), "Properties...");
        assert_eq!(ko.clip_properties_menu(), "속성...");
        assert_eq!(en.clip_properties(), "Clip Properties");
        assert_eq!(ko.clip_properties(), "클립 속성");
        assert_eq!(ko.global_clip_shortcut(), "전역 핫키 사용 가능");
        assert!(ko.shortcut_in_use(Hotkey::default()).contains("이미 지정"));
        Ok(())
    }

    #[test]
    fn localizes_quick_paste_window_options() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ko = Languages::new(dir.path().to_path_buf()).load(Some("Korean"))?;
        assert_eq!(ko.popup_position(QuickPastePosition::Caret), "캐럿 위치");
        assert_eq!(ko.popup_position(QuickPastePosition::Cursor), "커서 위치");
        assert_eq!(ko.popup_position(QuickPastePosition::Previous), "이전 위치");
        assert_eq!(ko.popup_transparency(), "빠른 붙여넣기 투명도 사용");
        assert_eq!(
            ko.popup_keep_on_deactivate(),
            "비활성 상태일 때 숨기지 않기"
        );
        assert_eq!(
            ko.popup_hide_taskbar_icon_on_close(),
            "닫을 때 작업 표시줄 아이콘 숨기기"
        );
        assert!(ko.invalid_transparency(99).contains("99%"));
        Ok(())
    }

    #[test]
    fn localizes_clip_deletion_and_quick_properties() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;

        assert_eq!(en.delete_entry(), "Delete Entry");
        assert_eq!(ko.delete_entry(), "항목 삭제");
        assert_eq!(
            ko.delete_selected_clips_prompt(),
            "선택한 클립을 삭제하시겠습니까?"
        );
        assert_eq!(ko.quick_properties(), "빠른 속성");
        assert_eq!(ko.never_auto_delete(), "자동 삭제 안 함");
        assert_eq!(ko.auto_delete(), "자동 삭제");
        assert_eq!(ko.remove_hot_key(), "핫키 제거");
        assert_eq!(ko.remove_quick_paste(), "빠른 붙여넣기 제거");
        assert_eq!(ko.prompt_when_deleting_clips(), "클립 삭제 시 확인");
        assert_eq!(ko.delete_unused_clips(), "사용하지 않은 클립 모두 삭제");
        assert!(
            ko.delete_unused_clips_prompt()
                .contains("되돌릴 수 없습니다")
        );
        Ok(())
    }

    #[test]
    fn resolves_korean_and_english_strings_from_original_xml() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());

        let en = languages.load(Some("English"))?;
        assert!(!en.is_korean());
        assert_eq!(en.header.language_code, "eng");
        assert_eq!(en.tab_general(), "General");
        assert_eq!(en.tab_shortcuts(), "Keyboard Shortcuts");
        assert_eq!(en.start_with_windows(), "Start Ditto on System Startup");
        assert_eq!(en.search_placeholder(), "Search");
        assert_eq!(en.special_paste(), "Special Paste");
        assert_eq!(en.ok(), "OK");
        assert_eq!(en.cancel(), "Cancel");
        assert_eq!(en.apply(), "Apply");
        assert_eq!(en.tray_show_quick_paste(), "Show Quick Paste");

        let ko = languages.load(Some("Korean"))?;
        assert!(ko.is_korean());
        assert_eq!(ko.header.language_code, "kor");
        assert_eq!(ko.header.author, "coreVoid");
        assert_eq!(ko.tab_general(), "일반");
        assert_eq!(ko.tab_shortcuts(), "키보드 단축키");
        assert_eq!(ko.start_with_windows(), "시스템 시작 시 Ditto 실행");
        assert_eq!(ko.max_saved_copies(), "저장된 복사본 최대 수");
        assert_eq!(ko.expire_after(), "붙여넣기 항목 만료 기간");
        assert_eq!(ko.days(), "일");
        assert_eq!(ko.language_label(), "언어:");
        assert_eq!(ko.about_language(), "언어 정보");
        assert_eq!(ko.theme_label(), "테마:");
        assert_eq!(
            ko.follow_windows_theme(),
            "(Windows 라이트/다크 테마 따르기)"
        );
        assert_eq!(ko.activate_ditto(), "Ditto 활성화");
        assert_eq!(ko.ok(), "확인");
        assert_eq!(ko.cancel(), "취소");
        assert_eq!(ko.apply(), "적용");
        assert_eq!(ko.search_placeholder(), "검색");
        assert_eq!(ko.groups(), "그룹");
        assert_eq!(ko.move_to_group(), "그룹으로 이동");
        assert_eq!(ko.new_group(), "새 그룹");
        assert_eq!(ko.delete_group(), "그룹 삭제");
        assert_eq!(ko.paste(), "붙여넣기");
        assert_eq!(ko.special_paste(), "특수 붙여넣기");
        assert_eq!(ko.make_top_sticky(), "상단 고정 클립 설정");
        assert_eq!(ko.remove_sticky(), "고정 설정 제거");
        assert_eq!(ko.clip_order(), "클립 순서");
        assert_eq!(ko.make_bottom_sticky(), "하단 고정 클립 설정");
        assert_eq!(ko.replace_top_sticky(), "상단 고정 클립 교체");
        assert_eq!(ko.reset_clip_order(), "클립 순서 재설정");
        assert_eq!(ko.toggle_last_group(), "마지막 그룹 전환");
        assert_eq!(ko.tray_show_quick_paste(), "빠른 붙여넣기 표시");
        assert_eq!(ko.tray_options(), "옵션...");
        assert_eq!(ko.tray_quit(), "종료");
        assert_eq!(ko.import(), "가져오기");

        // Every Special Paste mode has a distinct, non-empty label in Korean.
        for &(_, mode) in PasteMode::SPECIAL {
            let en_label = en.special_paste_label(mode);
            let ko_label = ko.special_paste_label(mode);
            assert!(!en_label.is_empty());
            assert!(!ko_label.is_empty());
            assert_ne!(en_label, ko_label);
        }
        Ok(())
    }

    #[test]
    fn strips_mnemonics_shortcuts_and_handles_latin1_and_custom_xml() -> Result<()> {
        assert_eq!(strip_mnemonic("&Options"), "Options");
        assert_eq!(strip_mnemonic("Copy && Paste"), "Copy & Paste");
        assert_eq!(strip_mnemonic("A & B"), "A & B");
        assert_eq!(strip_mnemonic("変換して貼り付け(&C)"), "変換して貼り付け");
        assert_eq!(
            strip_shortcut("Paste Plain Text Only\tShift-Enter"),
            "Paste Plain Text Only"
        );

        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("Custom.xml"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Ditto_Language_File Version="2" Author="Tester" Notes="Note" LanguageCode="tst">
  <Ditto_Options_General>
    <Item English_Text="General" ID="-1">Custom General</Item>
    <Item English_Text="Start Ditto on System Startup" ID="2004">&amp;Custom Startup</Item>
  </Ditto_Options_General>
  <Ditto_String_Table>
    <Item English_Text="Search" ID="Search">Line1\nLine2</Item>
  </Ditto_String_Table>
</Ditto_Language_File>"#,
        )?;
        fs::write(dir.path().join("Broken.xml"), "<not-valid")?;

        let languages = Languages::new(dir.path().to_path_buf());
        assert!(languages.names().iter().any(|name| name == "Custom"));
        let custom = languages.load(Some("custom"))?;
        assert_eq!(custom.header.author, "Tester");
        assert_eq!(custom.tab_general(), "Custom General");
        assert_eq!(custom.start_with_windows(), "Custom Startup");
        assert_eq!(custom.search_placeholder(), "Line1\nLine2");
        assert!(languages.load(Some("Broken")).is_err());
        assert!(languages.load(Some("NonExistent")).is_err());
        assert_eq!(
            languages.load_or_default(Some("NonExistent")).header.name,
            "English"
        );
        Ok(())
    }

    #[test]
    fn localizes_quick_paste_keyboard_and_global_hotkeys() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let languages = Languages::new(dir.path().to_path_buf());
        let en = languages.load(Some("English"))?;
        let ko = languages.load(Some("Korean"))?;

        assert_eq!(en.tab_quick_paste_keyboard(), "Quick Paste Keyboard");
        assert_eq!(ko.tab_quick_paste_keyboard(), "빠른 붙여넣기 키보드");
        assert_eq!(en.global_hotkeys(), "Global Hot Keys");
        assert_eq!(ko.global_hotkeys(), "전역 핫키");
        assert_eq!(en.global_hotkeys_registered(), "Registered");
        assert_eq!(ko.global_hotkeys_registered(), "등록됨");
        assert_eq!(en.text_only_paste(), "Text Only Paste");
        assert_eq!(ko.text_only_paste(), "텍스트만 붙여넣기");
        assert_eq!(ko.qpk_assign(), "할당");
        assert_eq!(ko.qpk_reset(), "재설정");
        for &action in QuickPasteAction::ALL {
            assert!(!en.qpk_action_label(action).is_empty());
            assert!(!ko.qpk_action_label(action).is_empty());
            assert_ne!(en.qpk_action_label(action), ko.qpk_action_label(action));
        }
        Ok(())
    }
}
