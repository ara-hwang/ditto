use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::settings::{HotkeyModifiers, format_modifiers, format_vk, is_valid_action_vk};

pub const MAX_BINDINGS_PER_ACTION: usize = 10;
pub const DEFAULT_DOUBLE_KEY_STROKE_TIMEOUT_MS: u32 = 350;
pub const MAX_DOUBLE_KEY_STROKE_TIMEOUT_MS: u32 = 10_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseAction {
    Click,
    DoubleClick,
    RightClick,
    MiddleClick,
}

impl MouseAction {
    pub const ALL: [Self; 4] = [
        Self::Click,
        Self::DoubleClick,
        Self::RightClick,
        Self::MiddleClick,
    ];
}

impl fmt::Display for MouseAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Click => "Click",
            Self::DoubleClick => "Double Click",
            Self::RightClick => "Right Click",
            Self::MiddleClick => "Middle Click",
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionInput {
    Keyboard {
        #[serde(default)]
        modifiers: HotkeyModifiers,
        vk: u16,
    },
    Mouse {
        #[serde(default)]
        modifiers: HotkeyModifiers,
        button: MouseAction,
    },
}

impl ActionInput {
    pub const fn key(vk: u16) -> Self {
        Self::Keyboard {
            modifiers: HotkeyModifiers {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
            },
            vk,
        }
    }

    pub const fn ctrl_key(vk: u16) -> Self {
        Self::Keyboard {
            modifiers: HotkeyModifiers {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
            },
            vk,
        }
    }

    pub const fn shift_key(vk: u16) -> Self {
        Self::Keyboard {
            modifiers: HotkeyModifiers {
                ctrl: false,
                alt: false,
                shift: true,
                win: false,
            },
            vk,
        }
    }

    pub const fn alt_key(vk: u16) -> Self {
        Self::Keyboard {
            modifiers: HotkeyModifiers {
                ctrl: false,
                alt: true,
                shift: false,
                win: false,
            },
            vk,
        }
    }

    pub const fn mouse(button: MouseAction, modifiers: HotkeyModifiers) -> Self {
        Self::Mouse { modifiers, button }
    }

    pub fn is_valid(self) -> bool {
        match self {
            Self::Keyboard { vk, .. } => is_valid_action_vk(vk),
            Self::Mouse { .. } => true,
        }
    }

    pub fn is_unmodified_text_key(self) -> bool {
        match self {
            Self::Keyboard { modifiers, vk } => {
                !modifiers.ctrl
                    && !modifiers.alt
                    && !modifiers.win
                    && matches!(
                        vk,
                        0x20 | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2
                    )
            }
            Self::Mouse { .. } => false,
        }
    }
}

impl fmt::Display for ActionInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Keyboard { modifiers, vk } => {
                format_modifiers(modifiers, f)?;
                format_vk(vk, f)
            }
            Self::Mouse { modifiers, button } => {
                format_modifiers(modifiers, f)?;
                write!(f, "{button}")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ActionBinding {
    pub first: ActionInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second: Option<ActionInput>,
}

impl ActionBinding {
    pub const fn single(first: ActionInput) -> Self {
        Self {
            first,
            second: None,
        }
    }

    pub const fn chord(first: ActionInput, second: ActionInput) -> Self {
        Self {
            first,
            second: Some(second),
        }
    }

    pub fn is_valid(self) -> bool {
        self.first.is_valid() && self.second.is_none_or(ActionInput::is_valid)
    }
}

impl fmt::Display for ActionBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.second {
            Some(second) => write!(f, "{} - {second}", self.first),
            None => write!(f, "{}", self.first),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickPasteAction {
    ShowDescription,
    NextDescription,
    PrevDescription,
    ShowMenu,
    NewGroup,
    CloseWindow,
    ShowGroups,
    NewClip,
    EditClip,
    CancelFilter,
    ToggleShowPersistent,
    PasteSelected,
    DeleteSelected,
    ClipProperties,
    PasteSelectedPlainText,
    MoveClipToGroup,
    ShowInTaskbar,
    CompareSelectedClips,
    SelectLeftSideCompare,
    SelectRightSideAndDoCompare,
    ExportToTextFile,
    ExportToQrCode,
    ExportToGoogleTranslate,
    ExportToImageFile,
    SaveCurrentClipboard,
    MoveClipUp,
    MoveClipDown,
    MoveClipTop,
    FilterOnSelectedClip,
    PasteUpperCase,
    PasteLowerCase,
    PasteCapitalize,
    PasteSentenceCase,
    PasteRemoveLineFeeds,
    PasteAddOneLineFeed,
    PasteAddTwoLineFeeds,
    PasteTypoglycemia,
    PastePosition1,
    PastePosition2,
    PastePosition3,
    PastePosition4,
    PastePosition5,
    PastePosition6,
    PastePosition7,
    PastePosition8,
    PastePosition9,
    PastePosition10,
    MakeTopSticky,
    MakeLastSticky,
    RemoveSticky,
    PasteAddCurrentTime,
    ImportClip,
    GlobalHotKeys,
    DeleteClipData,
    ReplaceTopStickyClip,
    ToggleClipboardConnection,
    MoveSelectionUp,
    MoveSelectionDown,
    ToggleDescriptionWordWrap,
    ApplyLastSearch,
    ToggleSearchMethod,
    MoveClipLast,
    PasteDontMoveClip,
    PasteTrimWhiteSpace,
    TransparencyNone,
    Transparency5,
    Transparency10,
    Transparency15,
    Transparency20,
    Transparency25,
    Transparency30,
    Transparency35,
    Transparency40,
    TransparencyToggle,
    TransparencyIncrease,
    TransparencyDecrease,
    EmailToBody,
    Gmail,
    Slugify,
    InvertCase,
    CopySelection,
    ForceCloseWindow,
    RefreshList,
    DeleteAllNonUsedClips,
    SetDragFileName,
    PasteCamelCase,
    PasteMultiImageHorizontal,
    PasteMultiImageVertical,
    AsciiTextOnly,
    PastePosition1PlainText,
    PastePosition2PlainText,
    PastePosition3PlainText,
    PastePosition4PlainText,
    PastePosition5PlainText,
    PastePosition6PlainText,
    PastePosition7PlainText,
    PastePosition8PlainText,
    PastePosition9PlainText,
    PastePosition10PlainText,
    ExportToWebSearch,
    GenerateGuid,
    PastePosixifyPaths,
    PasteAsImage,
    ShowStarredClips,
}

impl QuickPasteAction {
    pub const ALL: &'static [Self] = &[
        Self::ShowDescription,
        Self::NextDescription,
        Self::PrevDescription,
        Self::ShowMenu,
        Self::NewGroup,
        Self::CloseWindow,
        Self::ShowGroups,
        Self::NewClip,
        Self::EditClip,
        Self::CancelFilter,
        Self::ToggleShowPersistent,
        Self::PasteSelected,
        Self::DeleteSelected,
        Self::ClipProperties,
        Self::PasteSelectedPlainText,
        Self::MoveClipToGroup,
        Self::ShowInTaskbar,
        Self::CompareSelectedClips,
        Self::SelectLeftSideCompare,
        Self::SelectRightSideAndDoCompare,
        Self::ExportToTextFile,
        Self::ExportToQrCode,
        Self::ExportToGoogleTranslate,
        Self::ExportToImageFile,
        Self::SaveCurrentClipboard,
        Self::MoveClipUp,
        Self::MoveClipDown,
        Self::MoveClipTop,
        Self::FilterOnSelectedClip,
        Self::PasteUpperCase,
        Self::PasteLowerCase,
        Self::PasteCapitalize,
        Self::PasteSentenceCase,
        Self::PasteRemoveLineFeeds,
        Self::PasteAddOneLineFeed,
        Self::PasteAddTwoLineFeeds,
        Self::PasteTypoglycemia,
        Self::PastePosition1,
        Self::PastePosition2,
        Self::PastePosition3,
        Self::PastePosition4,
        Self::PastePosition5,
        Self::PastePosition6,
        Self::PastePosition7,
        Self::PastePosition8,
        Self::PastePosition9,
        Self::PastePosition10,
        Self::MakeTopSticky,
        Self::MakeLastSticky,
        Self::RemoveSticky,
        Self::PasteAddCurrentTime,
        Self::ImportClip,
        Self::GlobalHotKeys,
        Self::DeleteClipData,
        Self::ReplaceTopStickyClip,
        Self::ToggleClipboardConnection,
        Self::MoveSelectionUp,
        Self::MoveSelectionDown,
        Self::ToggleDescriptionWordWrap,
        Self::ApplyLastSearch,
        Self::ToggleSearchMethod,
        Self::MoveClipLast,
        Self::PasteDontMoveClip,
        Self::PasteTrimWhiteSpace,
        Self::TransparencyNone,
        Self::Transparency5,
        Self::Transparency10,
        Self::Transparency15,
        Self::Transparency20,
        Self::Transparency25,
        Self::Transparency30,
        Self::Transparency35,
        Self::Transparency40,
        Self::TransparencyToggle,
        Self::TransparencyIncrease,
        Self::TransparencyDecrease,
        Self::EmailToBody,
        Self::Gmail,
        Self::Slugify,
        Self::InvertCase,
        Self::CopySelection,
        Self::ForceCloseWindow,
        Self::RefreshList,
        Self::DeleteAllNonUsedClips,
        Self::SetDragFileName,
        Self::PasteCamelCase,
        Self::PasteMultiImageHorizontal,
        Self::PasteMultiImageVertical,
        Self::AsciiTextOnly,
        Self::PastePosition1PlainText,
        Self::PastePosition2PlainText,
        Self::PastePosition3PlainText,
        Self::PastePosition4PlainText,
        Self::PastePosition5PlainText,
        Self::PastePosition6PlainText,
        Self::PastePosition7PlainText,
        Self::PastePosition8PlainText,
        Self::PastePosition9PlainText,
        Self::PastePosition10PlainText,
        Self::ExportToWebSearch,
        Self::GenerateGuid,
        Self::PastePosixifyPaths,
        Self::PasteAsImage,
        Self::ShowStarredClips,
    ];

    /// Original Ditto `ActionEnums::ActionEnumValues` numeric ID used in language XML files.
    pub const fn xml_id(self) -> i32 {
        match self {
            Self::ShowDescription => 1,
            Self::NextDescription => 2,
            Self::PrevDescription => 3,
            Self::ShowMenu => 4,
            Self::NewGroup => 5,
            Self::CloseWindow => 9,
            Self::ShowGroups => 12,
            Self::NewClip => 13,
            Self::EditClip => 14,
            Self::CancelFilter => 19,
            Self::ToggleShowPersistent => 22,
            Self::PasteSelected => 23,
            Self::DeleteSelected => 24,
            Self::ClipProperties => 25,
            Self::PasteSelectedPlainText => 26,
            Self::MoveClipToGroup => 27,
            Self::ShowInTaskbar => 29,
            Self::CompareSelectedClips => 30,
            Self::SelectLeftSideCompare => 31,
            Self::SelectRightSideAndDoCompare => 32,
            Self::ExportToTextFile => 33,
            Self::ExportToQrCode => 34,
            Self::ExportToGoogleTranslate => 35,
            Self::ExportToImageFile => 36,
            Self::SaveCurrentClipboard => 37,
            Self::MoveClipUp => 38,
            Self::MoveClipDown => 39,
            Self::MoveClipTop => 40,
            Self::FilterOnSelectedClip => 41,
            Self::PasteUpperCase => 42,
            Self::PasteLowerCase => 43,
            Self::PasteCapitalize => 44,
            Self::PasteSentenceCase => 45,
            Self::PasteRemoveLineFeeds => 46,
            Self::PasteAddOneLineFeed => 47,
            Self::PasteAddTwoLineFeeds => 48,
            Self::PasteTypoglycemia => 49,
            Self::PastePosition1 => 65,
            Self::PastePosition2 => 66,
            Self::PastePosition3 => 67,
            Self::PastePosition4 => 68,
            Self::PastePosition5 => 69,
            Self::PastePosition6 => 70,
            Self::PastePosition7 => 71,
            Self::PastePosition8 => 72,
            Self::PastePosition9 => 73,
            Self::PastePosition10 => 74,
            Self::MakeTopSticky => 78,
            Self::MakeLastSticky => 79,
            Self::RemoveSticky => 80,
            Self::PasteAddCurrentTime => 81,
            Self::ImportClip => 82,
            Self::GlobalHotKeys => 83,
            Self::DeleteClipData => 84,
            Self::ReplaceTopStickyClip => 85,
            Self::ToggleClipboardConnection => 88,
            Self::MoveSelectionUp => 89,
            Self::MoveSelectionDown => 90,
            Self::ToggleDescriptionWordWrap => 91,
            Self::ApplyLastSearch => 92,
            Self::ToggleSearchMethod => 93,
            Self::MoveClipLast => 95,
            Self::PasteDontMoveClip => 96,
            Self::PasteTrimWhiteSpace => 97,
            Self::TransparencyNone => 98,
            Self::Transparency5 => 99,
            Self::Transparency10 => 100,
            Self::Transparency15 => 101,
            Self::Transparency20 => 102,
            Self::Transparency25 => 103,
            Self::Transparency30 => 104,
            Self::Transparency35 => 105,
            Self::Transparency40 => 106,
            Self::TransparencyToggle => 107,
            Self::TransparencyIncrease => 108,
            Self::TransparencyDecrease => 109,
            Self::EmailToBody => 110,
            Self::Gmail => 113,
            Self::Slugify => 114,
            Self::InvertCase => 115,
            Self::CopySelection => 116,
            Self::ForceCloseWindow => 117,
            Self::RefreshList => 118,
            Self::DeleteAllNonUsedClips => 119,
            Self::SetDragFileName => 121,
            Self::PasteCamelCase => 122,
            Self::PasteMultiImageHorizontal => 123,
            Self::PasteMultiImageVertical => 124,
            Self::AsciiTextOnly => 125,
            Self::PastePosition1PlainText => 126,
            Self::PastePosition2PlainText => 127,
            Self::PastePosition3PlainText => 128,
            Self::PastePosition4PlainText => 129,
            Self::PastePosition5PlainText => 130,
            Self::PastePosition6PlainText => 131,
            Self::PastePosition7PlainText => 132,
            Self::PastePosition8PlainText => 133,
            Self::PastePosition9PlainText => 134,
            Self::PastePosition10PlainText => 135,
            Self::ExportToWebSearch => 136,
            Self::GenerateGuid => 137,
            Self::PastePosixifyPaths => 138,
            Self::PasteAsImage => 139,
            Self::ShowStarredClips => 140,
        }
    }

    pub const fn default_english(self) -> &'static str {
        match self {
            Self::ShowDescription => "View Full Description",
            Self::NextDescription => "Next Full Description",
            Self::PrevDescription => "Previous Full Description",
            Self::ShowMenu => "Show Context Menu",
            Self::NewGroup => "New Group",
            Self::CloseWindow => "Close Window",
            Self::ShowGroups => "View Groups",
            Self::NewClip => "New Clip",
            Self::EditClip => "Edit Clip",
            Self::CancelFilter => "Cancel Filter",
            Self::ToggleShowPersistent => "Toggle Show Persistent",
            Self::PasteSelected => "Paste Selected",
            Self::DeleteSelected => "Delete Selected",
            Self::ClipProperties => "Clip Properties",
            Self::PasteSelectedPlainText => "Paste Selected Plain Text",
            Self::MoveClipToGroup => "Move Clip To Group",
            Self::ShowInTaskbar => "Option - Show In TaskBar",
            Self::CompareSelectedClips => "Compare Selected Clips",
            Self::SelectLeftSideCompare => "Select Left File For Compare",
            Self::SelectRightSideAndDoCompare => "Select Right File And Do Compare",
            Self::ExportToTextFile => "Export To Text File",
            Self::ExportToQrCode => "Export To QR Code",
            Self::ExportToGoogleTranslate => "Export To Google Translate",
            Self::ExportToImageFile => "Export To Image File",
            Self::SaveCurrentClipboard => "Save Current Clipboard",
            Self::MoveClipUp => "Move Clip Up",
            Self::MoveClipDown => "Move Clip Down",
            Self::MoveClipTop => "Move Clip Top",
            Self::FilterOnSelectedClip => "Filter On Selected Clip",
            Self::PasteUpperCase => "Paste Upper Case",
            Self::PasteLowerCase => "Paste Lower Case",
            Self::PasteCapitalize => "Paste Capitalize",
            Self::PasteSentenceCase => "Paste Sentence Case",
            Self::PasteRemoveLineFeeds => "Paste Remove Line Feeds",
            Self::PasteAddOneLineFeed => "Paste Add One Line Feed",
            Self::PasteAddTwoLineFeeds => "Paste Add Two Line Feeds",
            Self::PasteTypoglycemia => "Paste Typoglycemia",
            Self::PastePosition1 => "Paste Position 1",
            Self::PastePosition2 => "Paste Position 2",
            Self::PastePosition3 => "Paste Position 3",
            Self::PastePosition4 => "Paste Position 4",
            Self::PastePosition5 => "Paste Position 5",
            Self::PastePosition6 => "Paste Position 6",
            Self::PastePosition7 => "Paste Position 7",
            Self::PastePosition8 => "Paste Position 8",
            Self::PastePosition9 => "Paste Position 9",
            Self::PastePosition10 => "Paste Position 10",
            Self::MakeTopSticky => "Make Top Sticky Clip",
            Self::MakeLastSticky => "Make Last Sticky Clip",
            Self::RemoveSticky => "Remove Sticky Setting",
            Self::PasteAddCurrentTime => "Paste Add Current Time",
            Self::GlobalHotKeys => "Global HotKeys",
            Self::DeleteClipData => "Delete Clip Data",
            Self::ImportClip => "Import Clip",
            Self::ReplaceTopStickyClip => "Replace Top Sticky Clip",
            Self::ToggleClipboardConnection => "Toggle clipboard connection",
            Self::MoveSelectionUp => "Move Selection Up",
            Self::MoveSelectionDown => "Move Selection Down",
            Self::ToggleDescriptionWordWrap => "Toggle Description Word Wrap",
            Self::ApplyLastSearch => "Apply Last Search",
            Self::ToggleSearchMethod => "Toggle Search Method",
            Self::TransparencyNone => "Set Transparency None",
            Self::Transparency5 => "Set Transparency 5%",
            Self::Transparency10 => "Set Transparency 10%",
            Self::Transparency15 => "Set Transparency 15%",
            Self::Transparency20 => "Set Transparency 20%",
            Self::Transparency25 => "Set Transparency 25%",
            Self::Transparency30 => "Set Transparency 30%",
            Self::Transparency35 => "Set Transparency 35%",
            Self::Transparency40 => "Set Transparency 40%",
            Self::PasteDontMoveClip => "Paste, Don't Change Clip Order",
            Self::PasteTrimWhiteSpace => "Paste, Trim White Space",
            Self::MoveClipLast => "Move Clip Last",
            Self::TransparencyToggle => "Toggle Transparency Enabled",
            Self::TransparencyIncrease => "Increase Transparency %",
            Self::TransparencyDecrease => "Decrease Transparency %",
            Self::EmailToBody => "EMail, Content In Body",
            Self::Gmail => "Gmail",
            Self::Slugify => "Slugify",
            Self::InvertCase => "Invert Case",
            Self::CopySelection => "Copy Selection",
            Self::ForceCloseWindow => "Force Close Window",
            Self::RefreshList => "Refresh List",
            Self::DeleteAllNonUsedClips => "Delete all non used clips",
            Self::SetDragFileName => "Set Drag File Name",
            Self::PasteCamelCase => "Paste CamelCase",
            Self::PasteMultiImageHorizontal => "Paste Multiple Images Horizontally",
            Self::PasteMultiImageVertical => "Paste Multiple Images Vertically",
            Self::AsciiTextOnly => "Ascii Text Only",
            Self::PastePosition1PlainText => "Paste Position 1 Plain Text Only",
            Self::PastePosition2PlainText => "Paste Position 2 Plain Text Only",
            Self::PastePosition3PlainText => "Paste Position 3 Plain Text Only",
            Self::PastePosition4PlainText => "Paste Position 4 Plain Text Only",
            Self::PastePosition5PlainText => "Paste Position 5 Plain Text Only",
            Self::PastePosition6PlainText => "Paste Position 6 Plain Text Only",
            Self::PastePosition7PlainText => "Paste Position 7 Plain Text Only",
            Self::PastePosition8PlainText => "Paste Position 8 Plain Text Only",
            Self::PastePosition9PlainText => "Paste Position 9 Plain Text Only",
            Self::PastePosition10PlainText => "Paste Position 10 Plain Text Only",
            Self::ExportToWebSearch => "Export To Web Search",
            Self::GenerateGuid => "Generate GUID",
            Self::PastePosixifyPaths => "Paste, Posixify Paths",
            Self::PasteAsImage => "Paste as Image",
            Self::ShowStarredClips => "Show Starred Clips",
        }
    }

    pub const fn position_paste(self) -> Option<(usize, bool)> {
        match self {
            Self::PastePosition1 => Some((0, false)),
            Self::PastePosition2 => Some((1, false)),
            Self::PastePosition3 => Some((2, false)),
            Self::PastePosition4 => Some((3, false)),
            Self::PastePosition5 => Some((4, false)),
            Self::PastePosition6 => Some((5, false)),
            Self::PastePosition7 => Some((6, false)),
            Self::PastePosition8 => Some((7, false)),
            Self::PastePosition9 => Some((8, false)),
            Self::PastePosition10 => Some((9, false)),
            Self::PastePosition1PlainText => Some((0, true)),
            Self::PastePosition2PlainText => Some((1, true)),
            Self::PastePosition3PlainText => Some((2, true)),
            Self::PastePosition4PlainText => Some((3, true)),
            Self::PastePosition5PlainText => Some((4, true)),
            Self::PastePosition6PlainText => Some((5, true)),
            Self::PastePosition7PlainText => Some((6, true)),
            Self::PastePosition8PlainText => Some((7, true)),
            Self::PastePosition9PlainText => Some((8, true)),
            Self::PastePosition10PlainText => Some((9, true)),
            _ => None,
        }
    }

    /// The percent a "Set Transparency" action picks; 0 turns it off.
    pub const fn transparency_percent(self) -> Option<u8> {
        match self {
            Self::TransparencyNone => Some(0),
            Self::Transparency5 => Some(5),
            Self::Transparency10 => Some(10),
            Self::Transparency15 => Some(15),
            Self::Transparency20 => Some(20),
            Self::Transparency25 => Some(25),
            Self::Transparency30 => Some(30),
            Self::Transparency35 => Some(35),
            Self::Transparency40 => Some(40),
            _ => None,
        }
    }

    pub const fn is_description_only(self) -> bool {
        matches!(
            self,
            Self::NextDescription | Self::PrevDescription | Self::ToggleDescriptionWordWrap
        )
    }

    pub fn default_bindings(self) -> Vec<ActionBinding> {
        let single = ActionBinding::single;
        let mods = HotkeyModifiers::default();
        match self {
            Self::ShowDescription => vec![single(ActionInput::key(0x72))], // F3
            Self::NextDescription => vec![single(ActionInput::key(b'N'.into()))],
            Self::PrevDescription => vec![single(ActionInput::key(b'P'.into()))],
            Self::ShowMenu => vec![
                single(ActionInput::mouse(MouseAction::RightClick, mods)),
                single(ActionInput::key(0x5D)), // Apps/Menu
            ],
            Self::NewGroup => vec![single(ActionInput::ctrl_key(0x76))], // Ctrl+F7
            Self::CloseWindow => vec![single(ActionInput::key(0x1B))],   // Esc
            Self::ShowGroups => vec![single(ActionInput::ctrl_key(b'G'.into()))],
            Self::NewClip => vec![single(ActionInput::ctrl_key(b'N'.into()))],
            Self::EditClip => vec![single(ActionInput::ctrl_key(b'E'.into()))],
            Self::CancelFilter => vec![single(ActionInput::alt_key(b'C'.into()))],
            Self::ToggleShowPersistent => vec![single(ActionInput::ctrl_key(0x20))], // Ctrl+Space
            Self::PasteSelected => vec![
                single(ActionInput::key(0x0D)), // Enter
                single(ActionInput::mouse(MouseAction::DoubleClick, mods)),
            ],
            Self::DeleteSelected => vec![single(ActionInput::key(0x2E))], // Delete
            Self::ClipProperties => vec![single(ActionInput::alt_key(0x0D))], // Alt+Enter
            Self::PasteSelectedPlainText => vec![single(ActionInput::shift_key(0x0D))], // Shift+Enter
            Self::PastePosition1 => vec![
                single(ActionInput::ctrl_key(b'1'.into())),
                single(ActionInput::ctrl_key(0x61)),
            ],
            Self::PastePosition2 => vec![
                single(ActionInput::ctrl_key(b'2'.into())),
                single(ActionInput::ctrl_key(0x62)),
            ],
            Self::PastePosition3 => vec![
                single(ActionInput::ctrl_key(b'3'.into())),
                single(ActionInput::ctrl_key(0x63)),
            ],
            Self::PastePosition4 => vec![
                single(ActionInput::ctrl_key(b'4'.into())),
                single(ActionInput::ctrl_key(0x64)),
            ],
            Self::PastePosition5 => vec![
                single(ActionInput::ctrl_key(b'5'.into())),
                single(ActionInput::ctrl_key(0x65)),
            ],
            Self::PastePosition6 => vec![
                single(ActionInput::ctrl_key(b'6'.into())),
                single(ActionInput::ctrl_key(0x66)),
            ],
            Self::PastePosition7 => vec![
                single(ActionInput::ctrl_key(b'7'.into())),
                single(ActionInput::ctrl_key(0x67)),
            ],
            Self::PastePosition8 => vec![
                single(ActionInput::ctrl_key(b'8'.into())),
                single(ActionInput::ctrl_key(0x68)),
            ],
            Self::PastePosition9 => vec![
                single(ActionInput::ctrl_key(b'9'.into())),
                single(ActionInput::ctrl_key(0x69)),
            ],
            Self::PastePosition10 => vec![
                single(ActionInput::ctrl_key(b'0'.into())),
                single(ActionInput::ctrl_key(0x60)),
            ],
            Self::CompareSelectedClips => vec![single(ActionInput::ctrl_key(0x71))], // Ctrl+F2
            Self::MakeTopSticky => vec![single(ActionInput::ctrl_key(b'P'.into()))],
            Self::MoveSelectionUp => vec![single(ActionInput::key(0x26))], // Up
            Self::MoveSelectionDown => vec![single(ActionInput::key(0x28))], // Down
            Self::ToggleDescriptionWordWrap => vec![single(ActionInput::key(b'W'.into()))],
            Self::CopySelection => vec![single(ActionInput::ctrl_key(b'C'.into()))],
            Self::ForceCloseWindow => vec![single(ActionInput::shift_key(0x1B))], // Shift+Esc
            Self::RefreshList => vec![single(ActionInput::key(0x74))],            // F5
            Self::SetDragFileName => vec![single(ActionInput::key(0x73))],        // F4
            _ => Vec::new(),
        }
    }
}

fn default_timeout() -> u32 {
    DEFAULT_DOUBLE_KEY_STROKE_TIMEOUT_MS
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct QuickPasteBindings {
    #[serde(default = "default_timeout")]
    pub double_key_stroke_timeout_ms: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<QuickPasteAction, Vec<ActionBinding>>,
}

impl Default for QuickPasteBindings {
    fn default() -> Self {
        Self {
            double_key_stroke_timeout_ms: DEFAULT_DOUBLE_KEY_STROKE_TIMEOUT_MS,
            overrides: BTreeMap::new(),
        }
    }
}

impl QuickPasteBindings {
    pub fn bindings(&self, action: QuickPasteAction) -> Vec<ActionBinding> {
        self.overrides
            .get(&action)
            .cloned()
            .unwrap_or_else(|| action.default_bindings())
    }

    pub fn set_bindings(&mut self, action: QuickPasteAction, mut bindings: Vec<ActionBinding>) {
        bindings.truncate(MAX_BINDINGS_PER_ACTION);
        if bindings == action.default_bindings() {
            self.overrides.remove(&action);
        } else {
            self.overrides.insert(action, bindings);
        }
    }

    pub fn reset_all(&mut self) {
        self.overrides.clear();
        self.double_key_stroke_timeout_ms = DEFAULT_DOUBLE_KEY_STROKE_TIMEOUT_MS;
    }

    pub fn shortcut_hint(&self, action: QuickPasteAction) -> Option<String> {
        self.bindings(action)
            .into_iter()
            .next()
            .map(|binding| binding.to_string())
    }

    pub fn bindings_summary(&self, action: QuickPasteAction) -> String {
        self.bindings(action)
            .into_iter()
            .map(|binding| binding.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.double_key_stroke_timeout_ms > MAX_DOUBLE_KEY_STROKE_TIMEOUT_MS {
            return Err("Invalid double keystroke timeout.");
        }
        for bindings in self.overrides.values() {
            if bindings.len() > MAX_BINDINGS_PER_ACTION {
                return Err("Too many shortcuts assigned to a single action.");
            }
            if bindings.iter().any(|binding| !binding.is_valid()) {
                return Err("Invalid Quick Paste action shortcut.");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MatchResult {
    None,
    Matched(QuickPasteAction),
    Pending {
        timeout_ms: u32,
        fallback: Option<QuickPasteAction>,
    },
}

#[derive(Default)]
pub struct ActionMatcher {
    pending: Option<(ActionInput, Instant, Option<QuickPasteAction>)>,
}

impl ActionMatcher {
    pub fn clear(&mut self) {
        self.pending = None;
    }

    pub fn take_expired_fallback(
        &mut self,
        bindings: &QuickPasteBindings,
        now: Instant,
    ) -> Option<QuickPasteAction> {
        let (_, started, fallback) = self.pending?;
        if now.saturating_duration_since(started)
            >= Duration::from_millis(bindings.double_key_stroke_timeout_ms.into())
        {
            self.pending = None;
            fallback
        } else {
            None
        }
    }

    pub fn handle(
        &mut self,
        bindings: &QuickPasteBindings,
        input: ActionInput,
        now: Instant,
        mut eligible: impl FnMut(QuickPasteAction) -> bool,
    ) -> MatchResult {
        let timeout = Duration::from_millis(bindings.double_key_stroke_timeout_ms.into());
        if let Some((first, started, _)) = self.pending.take()
            && now.saturating_duration_since(started) < timeout
        {
            for &action in QuickPasteAction::ALL {
                if !eligible(action) {
                    continue;
                }
                if bindings
                    .bindings(action)
                    .into_iter()
                    .any(|binding| binding.first == first && binding.second == Some(input))
                {
                    return MatchResult::Matched(action);
                }
            }
        }

        let mut single_match = None;
        let mut has_chord = false;
        for &action in QuickPasteAction::ALL {
            if !eligible(action) {
                continue;
            }
            for binding in bindings.bindings(action) {
                if binding.first == input {
                    if binding.second.is_some() {
                        has_chord = true;
                    } else if single_match.is_none() {
                        single_match = Some(action);
                    }
                }
            }
        }

        if has_chord && bindings.double_key_stroke_timeout_ms > 0 {
            self.pending = Some((input, now, single_match));
            MatchResult::Pending {
                timeout_ms: bindings.double_key_stroke_timeout_ms,
                fallback: single_match,
            }
        } else if let Some(action) = single_match {
            MatchResult::Matched(action)
        } else {
            MatchResult::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bindings_match_original_ditto_and_format_hints() {
        let bindings = QuickPasteBindings::default();
        assert_eq!(
            bindings
                .shortcut_hint(QuickPasteAction::ShowDescription)
                .as_deref(),
            Some("F3")
        );
        assert_eq!(
            bindings
                .shortcut_hint(QuickPasteAction::PasteSelected)
                .as_deref(),
            Some("Enter")
        );
        assert_eq!(
            bindings.bindings_summary(QuickPasteAction::PasteSelected),
            "Enter, Double Click"
        );
        assert_eq!(
            bindings
                .shortcut_hint(QuickPasteAction::PasteSelectedPlainText)
                .as_deref(),
            Some("Shift+Enter")
        );
        assert_eq!(
            bindings.bindings_summary(QuickPasteAction::PastePosition1),
            "Ctrl+1, Ctrl+Numpad 1"
        );
        assert_eq!(
            bindings.shortcut_hint(QuickPasteAction::PastePosition1PlainText),
            None
        );
    }

    #[test]
    fn actions_keep_original_ids_and_order() {
        let ids: Vec<_> = QuickPasteAction::ALL.iter().map(|a| a.xml_id()).collect();
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
        for (action, id, english) in [
            (QuickPasteAction::MoveClipUp, 38, "Move Clip Up"),
            (QuickPasteAction::MoveClipDown, 39, "Move Clip Down"),
            (QuickPasteAction::MoveClipTop, 40, "Move Clip Top"),
            (
                QuickPasteAction::MakeLastSticky,
                79,
                "Make Last Sticky Clip",
            ),
            (
                QuickPasteAction::ReplaceTopStickyClip,
                85,
                "Replace Top Sticky Clip",
            ),
            (QuickPasteAction::MoveClipLast, 95, "Move Clip Last"),
            (
                QuickPasteAction::SelectLeftSideCompare,
                31,
                "Select Left File For Compare",
            ),
            (
                QuickPasteAction::SelectRightSideAndDoCompare,
                32,
                "Select Right File And Do Compare",
            ),
            (
                QuickPasteAction::ExportToTextFile,
                33,
                "Export To Text File",
            ),
            (
                QuickPasteAction::ExportToImageFile,
                36,
                "Export To Image File",
            ),
            (QuickPasteAction::ImportClip, 82, "Import Clip"),
            (QuickPasteAction::ExportToQrCode, 34, "Export To QR Code"),
            (
                QuickPasteAction::ExportToGoogleTranslate,
                35,
                "Export To Google Translate",
            ),
            (QuickPasteAction::EmailToBody, 110, "EMail, Content In Body"),
            (QuickPasteAction::Gmail, 113, "Gmail"),
            (QuickPasteAction::DeleteClipData, 84, "Delete Clip Data"),
            (
                QuickPasteAction::ExportToWebSearch,
                136,
                "Export To Web Search",
            ),
            (
                QuickPasteAction::FilterOnSelectedClip,
                41,
                "Filter On Selected Clip",
            ),
            (QuickPasteAction::ApplyLastSearch, 92, "Apply Last Search"),
            (
                QuickPasteAction::ToggleSearchMethod,
                93,
                "Toggle Search Method",
            ),
            (
                QuickPasteAction::TransparencyNone,
                98,
                "Set Transparency None",
            ),
            (
                QuickPasteAction::Transparency40,
                106,
                "Set Transparency 40%",
            ),
        ] {
            assert!(QuickPasteAction::ALL.contains(&action));
            assert_eq!(action.xml_id(), id);
            assert_eq!(action.default_english(), english);
            // Original Ditto ships these without a default shortcut.
            assert!(action.default_bindings().is_empty());
        }
    }

    #[test]
    fn transparency_steps_pick_their_percent() {
        let steps: Vec<_> = QuickPasteAction::ALL
            .iter()
            .filter_map(|action| action.transparency_percent())
            .collect();
        assert_eq!(steps, [0, 5, 10, 15, 20, 25, 30, 35, 40]);
        assert_eq!(
            QuickPasteAction::TransparencyToggle.transparency_percent(),
            None
        );
    }

    #[test]
    fn compare_selected_clips_keeps_its_original_shortcut() {
        let action = QuickPasteAction::CompareSelectedClips;
        assert_eq!(action.xml_id(), 30);
        assert_eq!(action.default_english(), "Compare Selected Clips");
        let bindings = action.default_bindings();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].to_string(), "Ctrl+F2");
    }

    #[test]
    fn set_drag_file_name_keeps_its_original_id_and_shortcut() {
        let action = QuickPasteAction::SetDragFileName;
        assert!(QuickPasteAction::ALL.contains(&action));
        assert_eq!(action.xml_id(), 121);
        assert_eq!(action.default_english(), "Set Drag File Name");
        let bindings = action.default_bindings();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].to_string(), "F4");
    }

    #[test]
    fn plain_arrow_keys_move_the_selection_by_default() {
        let bindings = QuickPasteBindings::default();
        for (vk, action) in [
            (0x26, QuickPasteAction::MoveSelectionUp),
            (0x28, QuickPasteAction::MoveSelectionDown),
        ] {
            assert_eq!(
                ActionMatcher::default().handle(
                    &bindings,
                    ActionInput::key(vk),
                    Instant::now(),
                    |_| true
                ),
                MatchResult::Matched(action)
            );
        }
    }

    #[test]
    fn overrides_round_trip_and_reset_restores_defaults() {
        let mut bindings = QuickPasteBindings::default();
        let chord = ActionBinding::chord(
            ActionInput::ctrl_key(b'K'.into()),
            ActionInput::mouse(
                MouseAction::MiddleClick,
                HotkeyModifiers {
                    shift: true,
                    ..Default::default()
                },
            ),
        );
        assert_eq!(chord.to_string(), "Ctrl+K - Shift+Middle Click");
        bindings.set_bindings(QuickPasteAction::GlobalHotKeys, vec![chord]);
        assert_eq!(
            bindings
                .shortcut_hint(QuickPasteAction::GlobalHotKeys)
                .as_deref(),
            Some("Ctrl+K - Shift+Middle Click")
        );
        let json = serde_json::to_string(&bindings).expect("serialize bindings");
        let parsed: QuickPasteBindings = serde_json::from_str(&json).expect("deserialize bindings");
        assert_eq!(parsed, bindings);

        bindings.reset_all();
        assert!(bindings.overrides.is_empty());
        assert_eq!(
            bindings.shortcut_hint(QuickPasteAction::GlobalHotKeys),
            None
        );
    }

    #[test]
    fn matcher_handles_two_stroke_chords_timeout_and_fallback() {
        let mut bindings = QuickPasteBindings {
            double_key_stroke_timeout_ms: 300,
            ..Default::default()
        };
        let first = ActionInput::ctrl_key(b'D'.into());
        let second = ActionInput::ctrl_key(b'F'.into());
        bindings.set_bindings(
            QuickPasteAction::ShowDescription,
            vec![ActionBinding::single(first)],
        );
        bindings.set_bindings(
            QuickPasteAction::GlobalHotKeys,
            vec![ActionBinding::chord(first, second)],
        );

        let mut matcher = ActionMatcher::default();
        let t0 = Instant::now();
        assert_eq!(
            matcher.handle(&bindings, first, t0, |_| true),
            MatchResult::Pending {
                timeout_ms: 300,
                fallback: Some(QuickPasteAction::ShowDescription),
            }
        );
        assert_eq!(
            matcher.handle(&bindings, second, t0 + Duration::from_millis(100), |_| true),
            MatchResult::Matched(QuickPasteAction::GlobalHotKeys)
        );

        // Timeout fires fallback when second stroke does not arrive.
        assert_eq!(
            matcher.handle(&bindings, first, t0 + Duration::from_millis(500), |_| true),
            MatchResult::Pending {
                timeout_ms: 300,
                fallback: Some(QuickPasteAction::ShowDescription),
            }
        );
        assert_eq!(
            matcher.take_expired_fallback(&bindings, t0 + Duration::from_millis(700)),
            None
        );
        assert_eq!(
            matcher.take_expired_fallback(&bindings, t0 + Duration::from_millis(850)),
            Some(QuickPasteAction::ShowDescription)
        );
    }
}
