use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result, ensure};
use ditto_core::capture::{
    DuplicatePolicy, MAX_CAPTURE_DELAY_MS, PRIMARY_TYPES, REGEX_EXCLUSION_COUNT, can_save_type,
};
use ditto_core::keybindings::{
    ActionBinding, ActionInput, MAX_BINDINGS_PER_ACTION, MAX_DOUBLE_KEY_STROKE_TIMEOUT_MS,
    MouseAction, QuickPasteAction,
};
use ditto_core::paste_keys::{
    ExecutableKeys, KeySequences, MAX_ACTIVATION_DELAY_MS, MAX_KEY_DOWN_DELAY_MS,
    MAX_RESTORE_DELAY_MS, PasteKeySettings, parse_sequence,
};
use ditto_core::stats::{Counters, days_hours_minutes};
use ditto_core::{
    BUFFER_COUNT, History, Hotkey, HotkeyModifiers, POSITION_COUNT, QuickPastePosition,
    QuickPasteSettings, ROOT_GROUP_ID, Settings,
};
use gpui_kit::component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::{AlertDialog, Cancel, Confirm, DialogAction, DialogClose, DialogFooter},
    input::{Input, InputEvent, InputState},
    radio::Radio,
    scroll::Scrollbar,
    select::{Select, SelectEvent, SelectItem, SelectState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use raw_window_handle::RawWindowHandle;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VkKeyScanW;

use crate::language::{DEFAULT_LANGUAGE, Language, Languages};
use crate::theme::{Themes, is_default_name};
use crate::win32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Advanced,
    Capture,
    SupportedTypes,
    QuickPaste,
    QuickPasteKeyboard,
    Shortcuts,
    CopyBuffers,
    Database,
    Stats,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShortcutField {
    Activate,
    ActivateExtra(usize),
    TextOnlyPaste,
    Position(usize),
    Buffer(usize, usize),
    SaveCurrent,
    CopyAndSave,
}

const SHORTCUT_FIELD_COUNT: usize = 6 + POSITION_COUNT + 3 * BUFFER_COUNT;

impl ShortcutField {
    fn index(self) -> usize {
        match self {
            Self::Activate => 0,
            Self::ActivateExtra(index) => 1 + index,
            Self::TextOnlyPaste => 3,
            Self::Position(index) => 4 + index,
            Self::Buffer(slot, operation) => 4 + POSITION_COUNT + slot * 3 + operation,
            Self::SaveCurrent => 4 + POSITION_COUNT + 3 * BUFFER_COUNT,
            Self::CopyAndSave => 5 + POSITION_COUNT + 3 * BUFFER_COUNT,
        }
    }

    fn optional(self, settings: &mut Settings) -> Option<&mut Option<Hotkey>> {
        match self {
            Self::Activate => None,
            Self::ActivateExtra(index) => Some(&mut settings.activate_hotkeys[index]),
            Self::TextOnlyPaste => Some(&mut settings.text_only_paste_hotkey),
            Self::Position(index) => Some(&mut settings.position_hotkeys[index]),
            Self::SaveCurrent => Some(&mut settings.capture.save_current),
            Self::CopyAndSave => Some(&mut settings.capture.copy_and_save),
            Self::Buffer(slot, operation) => {
                let buffer = &mut settings.copy_buffers[slot];
                Some(match operation {
                    0 => &mut buffer.copy,
                    1 => &mut buffer.paste,
                    _ => &mut buffer.cut,
                })
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QpkStrokeSlot {
    First,
    Second,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StrokeDraft {
    is_mouse: bool,
    keyboard: Option<(HotkeyModifiers, u16)>,
    mouse_button: MouseAction,
    mouse_modifiers: HotkeyModifiers,
}

impl Default for StrokeDraft {
    fn default() -> Self {
        Self {
            is_mouse: false,
            keyboard: None,
            mouse_button: MouseAction::Click,
            mouse_modifiers: HotkeyModifiers::default(),
        }
    }
}

impl StrokeDraft {
    fn from_input(input: ActionInput) -> Self {
        match input {
            ActionInput::Keyboard { modifiers, vk } => Self {
                is_mouse: false,
                keyboard: Some((modifiers, vk)),
                ..Self::default()
            },
            ActionInput::Mouse { modifiers, button } => Self {
                is_mouse: true,
                mouse_button: button,
                mouse_modifiers: modifiers,
                ..Self::default()
            },
        }
    }

    fn to_input(self) -> Option<ActionInput> {
        if self.is_mouse {
            Some(ActionInput::Mouse {
                modifiers: self.mouse_modifiers,
                button: self.mouse_button,
            })
        } else {
            let (modifiers, vk) = self.keyboard?;
            let input = ActionInput::Keyboard { modifiers, vk };
            input.is_valid().then_some(input)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalHotkeyEntry {
    pub description: String,
    pub hotkey: Hotkey,
    pub registered: bool,
}

struct CaptureInputs {
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    delay: Entity<InputState>,
    copy_delay: Entity<InputState>,
    rules: [(Entity<InputState>, Entity<InputState>); REGEX_EXCLUSION_COUNT],
}

struct PasteInputs {
    timings: [Entity<InputState>; 3],
    defaults: [Entity<InputState>; 3],
    executables: Vec<ExecutableInputs>,
    _subscriptions: Vec<Subscription>,
}

struct ExecutableInputs {
    name: Entity<InputState>,
    keys: [Entity<InputState>; 3],
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone)]
struct PopupPositionChoice {
    title: SharedString,
    position: QuickPastePosition,
}

impl SelectItem for PopupPositionChoice {
    type Value = QuickPastePosition;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.position
    }
}

#[derive(Clone)]
struct GroupChoice {
    title: SharedString,
    id: i64,
}

impl SelectItem for GroupChoice {
    type Value = i64;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

#[derive(Clone)]
struct LanguageChoice {
    title: SharedString,
    name: String,
}

impl SelectItem for LanguageChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.name
    }
}

#[derive(Clone)]
struct ThemeChoice {
    title: SharedString,
    name: Option<String>,
}

impl SelectItem for ThemeChoice {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.name
    }
}

#[derive(Clone, Copy)]
pub enum DatabaseAction {
    Backup,
    Restore,
    Compact,
    Repair,
    DeleteUnusedClips,
    RemoveAll,
    ResetClipOrder(i64),
}

/// What the Stats tab shows, read when the tab opens and after changes.
struct StatsView {
    counters: Counters,
    started: i64,
    saved: Result<(i64, i64), String>,
    database_size: Option<u64>,
}

type DatabaseActionHandler = dyn Fn(DatabaseAction, &Window);

/// Where the Add Supported Type panel takes its types from, as in original
/// Ditto's Add Supported Type dialog.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeSource {
    Current,
    Primary,
    Custom,
}

struct AddType {
    source: TypeSource,
    candidates: Vec<String>,
    selected: Vec<String>,
}

/// Original Ditto's custom type box takes at most 50 characters.
const MAX_CUSTOM_TYPE_CHARS: usize = 50;

pub struct OptionsWindow {
    draft: Settings,
    tab: Tab,
    maximum: Entity<InputState>,
    expiration: Entity<InputState>,
    separator: Entity<InputState>,
    slugify_separator: Entity<InputState>,
    languages: Entity<SelectState<Vec<LanguageChoice>>>,
    language_catalog: Languages,
    language: Rc<RefCell<Language>>,
    history: Rc<RefCell<History>>,
    themes: Entity<SelectState<Vec<ThemeChoice>>>,
    theme_catalog: Themes,
    theme_directory: PathBuf,
    clip_size: Entity<InputState>,
    database_path: Entity<InputState>,
    data_directory: PathBuf,
    capture: CaptureInputs,
    paste: PasteInputs,
    popup_position: Entity<SelectState<Vec<PopupPositionChoice>>>,
    popup_transparency: Entity<InputState>,
    diff_app: Entity<InputState>,
    /// Web search, translate and QR code site addresses.
    send_urls: [Entity<InputState>; 3],
    types_selected: Vec<String>,
    add_type: Option<AddType>,
    custom_type: Entity<InputState>,
    types_scroll: ScrollHandle,
    stats: StatsView,
    scroll: ScrollHandle,
    shortcut_focus: [FocusHandle; SHORTCUT_FIELD_COUNT],
    recording: Option<ShortcutField>,
    qpk_action: QuickPasteAction,
    qpk_binding_index: Option<usize>,
    qpk_first: StrokeDraft,
    qpk_second_enabled: bool,
    qpk_second: StrokeDraft,
    qpk_recording: Option<QpkStrokeSlot>,
    qpk_focus: [FocusHandle; 2],
    qpk_timeout: Entity<InputState>,
    qpk_commands_scroll: ScrollHandle,
    status: Option<(String, bool)>,
    apply_settings: Box<dyn Fn(Settings) -> Result<()>>,
    import_legacy: Box<dyn Fn(&Window)>,
    database_action: Box<DatabaseActionHandler>,
    global_hotkeys: Box<dyn Fn() -> Vec<GlobalHotkeyEntry>>,
    _subscriptions: Vec<Subscription>,
    _capture_subscriptions: Vec<Subscription>,
}

impl OptionsWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        settings: Settings,
        theme_catalog: Themes,
        language_catalog: Languages,
        language: Rc<RefCell<Language>>,
        history: Rc<RefCell<History>>,
        data_directory: PathBuf,
        apply_settings: impl Fn(Settings) -> Result<()> + 'static,
        import_legacy: impl Fn(&Window) + 'static,
        database_action: impl Fn(DatabaseAction, &Window) + 'static,
        global_hotkeys: impl Fn() -> Vec<GlobalHotkeyEntry> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let stats = read_stats(&history.borrow());
        let maximum = numeric_state(settings.max_saved_copies, window, cx);
        let expiration = numeric_state(settings.expire_after_days, window, cx);
        let separator = cx.new(|cx| {
            InputState::new(window, cx).default_value(settings.multi_paste_separator.clone())
        });
        let slugify_separator = cx.new(|cx| {
            InputState::new(window, cx).default_value(settings.slugify_separator.clone())
        });
        let clip_size = numeric_state(settings.max_clip_size_bytes, window, cx);
        let database_path = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.database_path.clone().unwrap_or_default())
        });
        let path_edits = cx.subscribe_in(&database_path, window, Self::input_changed);
        let diff_app_placeholder = language.borrow().diff_app_placeholder();
        let diff_app = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(diff_app_placeholder)
                .default_value(settings.diff_app.clone())
        });
        let diff_app_edits = cx.subscribe_in(&diff_app, window, Self::input_changed);
        let qr_code_placeholder = language.borrow().qr_code_url_placeholder();
        let send_urls = [
            &settings.web_search_url,
            &settings.translate_url,
            &settings.qr_code_url,
        ]
        .map(|value| cx.new(|cx| InputState::new(window, cx).default_value(value.clone())));
        send_urls[2].update(cx, |input, cx| {
            input.set_placeholder(qr_code_placeholder, window, cx)
        });
        let send_url_edits: Vec<_> = send_urls
            .iter()
            .map(|input| cx.subscribe_in(input, window, Self::input_changed))
            .collect();
        let custom_type = cx.new(|cx| InputState::new(window, cx));
        let maximum_edits = cx.subscribe_in(&maximum, window, Self::input_changed);
        let expiration_edits = cx.subscribe_in(&expiration, window, Self::input_changed);
        let separator_edits = cx.subscribe_in(&separator, window, Self::input_changed);
        let slugify_edits = cx.subscribe_in(&slugify_separator, window, Self::input_changed);
        let size_edits = cx.subscribe_in(&clip_size, window, Self::input_changed);
        let mut text_input =
            |value: &String| cx.new(|cx| InputState::new(window, cx).default_value(value.clone()));
        let include = text_input(&settings.capture.include);
        let exclude = text_input(&settings.capture.exclude);
        let rules = std::array::from_fn(|index| {
            let rule = &settings.capture.regex_exclusions[index];
            (text_input(&rule.pattern), text_input(&rule.executables))
        });
        let capture = CaptureInputs {
            include,
            exclude,
            delay: numeric_state(settings.capture.delay_ms, window, cx),
            copy_delay: numeric_state(settings.capture.copy_and_save_delay_ms, window, cx),
            rules,
        };
        let capture_subscriptions = [
            &capture.include,
            &capture.exclude,
            &capture.delay,
            &capture.copy_delay,
        ]
        .into_iter()
        .chain(
            capture
                .rules
                .iter()
                .flat_map(|(pattern, executables)| [pattern, executables]),
        )
        .map(|input| cx.subscribe_in(input, window, Self::input_changed))
        .collect();
        let paste = PasteInputs::new(&settings.paste_keys, window, cx);
        let popup_transparency = numeric_state(
            u32::from(settings.quick_paste.transparency_percent),
            window,
            cx,
        );
        let transparency_edits = cx.subscribe_in(&popup_transparency, window, Self::input_changed);
        let (choices, selected_position) =
            popup_position_choices(&language.borrow(), settings.quick_paste.position);
        let popup_position =
            cx.new(|cx| SelectState::new(choices, Some(selected_position), window, cx));
        let position_edits = cx.subscribe(&popup_position, |view, _, event, cx| {
            if let SelectEvent::Confirm(Some(position)) = event {
                view.draft.quick_paste.position = *position;
                view.edited(cx);
            }
        });

        let language_choices: Vec<_> = language_catalog
            .names()
            .into_iter()
            .map(|name| LanguageChoice {
                title: name.clone().into(),
                name,
            })
            .collect();
        let current_language = settings
            .language
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(DEFAULT_LANGUAGE);
        let selected_language = language_choices
            .iter()
            .position(|item| item.name.eq_ignore_ascii_case(current_language))
            .or_else(|| {
                language_choices
                    .iter()
                    .position(|item| item.name.eq_ignore_ascii_case(DEFAULT_LANGUAGE))
            })
            .unwrap_or(0);
        let draft_language = language_choices
            .get(selected_language)
            .map(|item| item.name.clone());
        let languages = cx.new(|cx| {
            SelectState::new(
                language_choices,
                Some(gpui_kit::component::IndexPath::new(selected_language)),
                window,
                cx,
            )
        });
        let language_edits = cx.subscribe(&languages, |view, _, event, cx| {
            if let SelectEvent::Confirm(Some(name)) = event {
                view.draft.language = Some(name.clone());
                view.edited(cx);
            }
        });

        let (choices, selected) = build_theme_choices(
            &theme_catalog,
            &language.borrow(),
            settings.theme.as_deref(),
        );
        let themes = cx.new(|cx| {
            SelectState::new(
                choices,
                Some(gpui_kit::component::IndexPath::new(selected)),
                window,
                cx,
            )
        });
        let theme_edits = cx.subscribe(&themes, |view, _, event, cx| {
            if let SelectEvent::Confirm(Some(theme)) = event {
                view.draft.theme.clone_from(theme);
                view.edited(cx);
            }
        });
        let shortcut_focus = std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
        let qpk_focus = std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
        let qpk_timeout = numeric_state(
            settings.quick_paste_bindings.double_key_stroke_timeout_ms,
            window,
            cx,
        );
        let qpk_timeout_edits = cx.subscribe_in(&qpk_timeout, window, Self::input_changed);
        let initial_qpk_action = QuickPasteAction::ShowDescription;
        let initial_bindings = settings.quick_paste_bindings.bindings(initial_qpk_action);
        let (qpk_binding_index, qpk_first, qpk_second_enabled, qpk_second) =
            if let Some(binding) = initial_bindings.first() {
                (
                    Some(0),
                    StrokeDraft::from_input(binding.first),
                    binding.second.is_some(),
                    binding
                        .second
                        .map(StrokeDraft::from_input)
                        .unwrap_or_default(),
                )
            } else {
                (None, StrokeDraft::default(), false, StrokeDraft::default())
            };
        let window_id = window.window_handle().window_id();
        let entity = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() == window_id {
                let _ = entity.update(cx, |view, cx| view.key_down(&event.keystroke, window, cx));
            }
        });
        let theme_directory = theme_catalog.user_directory.clone();
        Self {
            history,
            draft: Settings {
                language: draft_language,
                theme: if selected == 1 {
                    Some("(Ditto)".into())
                } else {
                    settings.theme
                },
                ..settings
            },
            tab: Tab::General,
            maximum,
            expiration,
            separator,
            slugify_separator,
            languages,
            language_catalog,
            language,
            themes,
            theme_catalog,
            theme_directory,
            clip_size,
            database_path,
            data_directory,
            capture,
            paste,
            popup_position,
            popup_transparency,
            diff_app,
            send_urls,
            types_selected: Vec::new(),
            add_type: None,
            custom_type,
            types_scroll: ScrollHandle::new(),
            stats,
            scroll: ScrollHandle::new(),
            shortcut_focus,
            recording: None,
            qpk_action: initial_qpk_action,
            qpk_binding_index,
            qpk_first,
            qpk_second_enabled,
            qpk_second,
            qpk_recording: None,
            qpk_focus,
            qpk_timeout,
            qpk_commands_scroll: ScrollHandle::new(),
            status: None,
            apply_settings: Box::new(apply_settings),
            import_legacy: Box::new(import_legacy),
            database_action: Box::new(database_action),
            global_hotkeys: Box::new(global_hotkeys),
            _subscriptions: [
                maximum_edits,
                expiration_edits,
                separator_edits,
                slugify_edits,
                language_edits,
                theme_edits,
                size_edits,
                path_edits,
                position_edits,
                transparency_edits,
                qpk_timeout_edits,
                keys,
                diff_app_edits,
            ]
            .into_iter()
            .chain(send_url_edits)
            .collect(),
            _capture_subscriptions: capture_subscriptions,
        }
    }

    fn input_changed(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            self.edited(cx);
        }
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.status = None;
        cx.notify();
    }

    fn recording(&self, window: &Window) -> Option<ShortcutField> {
        self.recording
            .filter(|field| self.shortcut_focus[field.index()].is_focused(window))
    }

    pub fn capture_registered_shortcut(
        &mut self,
        hotkey: Hotkey,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(field) = self.recording(window).filter(|_| window.is_window_active()) else {
            return false;
        };
        self.set_shortcut(field, Some(hotkey), cx);
        true
    }

    fn begin_recording(
        &mut self,
        field: ShortcutField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shortcut_focus[field.index()].focus(window, cx);
        self.recording = Some(field);
        self.edited(cx);
    }

    fn set_shortcut(
        &mut self,
        field: ShortcutField,
        hotkey: Option<Hotkey>,
        cx: &mut Context<Self>,
    ) {
        if let Some(value) = field.optional(&mut self.draft) {
            *value = hotkey;
        } else if let Some(hotkey) = hotkey {
            self.draft.hotkey = hotkey;
        }
        self.recording = None;
        self.edited(cx);
    }

    fn qpk_recording(&self, window: &Window) -> Option<QpkStrokeSlot> {
        self.qpk_recording.filter(|slot| {
            let index = usize::from(*slot == QpkStrokeSlot::Second);
            self.qpk_focus[index].is_focused(window)
        })
    }

    fn begin_qpk_recording(
        &mut self,
        slot: QpkStrokeSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = usize::from(slot == QpkStrokeSlot::Second);
        self.recording = None;
        self.qpk_focus[index].focus(window, cx);
        self.qpk_recording = Some(slot);
        self.edited(cx);
    }

    fn select_qpk_action(&mut self, action: QuickPasteAction, cx: &mut Context<Self>) {
        self.qpk_action = action;
        self.qpk_recording = None;
        let bindings = self.draft.quick_paste_bindings.bindings(action);
        if !bindings.is_empty() {
            self.select_qpk_binding(Some(0), cx);
        } else {
            self.select_qpk_binding(None, cx);
        }
    }

    fn select_qpk_binding(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        self.qpk_recording = None;
        let bindings = self.draft.quick_paste_bindings.bindings(self.qpk_action);
        let binding = index.and_then(|i| bindings.get(i).copied());
        self.qpk_binding_index = binding.and(index);
        if let Some(binding) = binding {
            self.qpk_first = StrokeDraft::from_input(binding.first);
            self.qpk_second_enabled = binding.second.is_some();
            self.qpk_second = binding
                .second
                .map(StrokeDraft::from_input)
                .unwrap_or_default();
        } else {
            self.qpk_first = StrokeDraft::default();
            self.qpk_second_enabled = false;
            self.qpk_second = StrokeDraft::default();
        }
        self.edited(cx);
    }

    fn qpk_draft_binding(&self) -> Option<ActionBinding> {
        let first = self.qpk_first.to_input()?;
        let second = if self.qpk_second_enabled {
            Some(self.qpk_second.to_input()?)
        } else {
            None
        };
        let binding = ActionBinding { first, second };
        binding.is_valid().then_some(binding)
    }

    fn qpk_add_binding(&mut self, cx: &mut Context<Self>) {
        let mut bindings = self.draft.quick_paste_bindings.bindings(self.qpk_action);
        if bindings.len() >= MAX_BINDINGS_PER_ACTION {
            return;
        }
        if let Some(binding) = self.qpk_draft_binding() {
            if let Some(existing) = bindings.iter().position(|item| *item == binding) {
                self.select_qpk_binding(Some(existing), cx);
                return;
            }
            bindings.push(binding);
            let new_index = bindings.len() - 1;
            self.draft
                .quick_paste_bindings
                .set_bindings(self.qpk_action, bindings);
            self.select_qpk_binding(Some(new_index), cx);
        } else {
            self.qpk_binding_index = None;
            self.qpk_first = StrokeDraft::default();
            self.qpk_second_enabled = false;
            self.qpk_second = StrokeDraft::default();
            self.edited(cx);
        }
    }

    fn qpk_assign_binding(&mut self, cx: &mut Context<Self>) {
        let Some(binding) = self.qpk_draft_binding() else {
            self.status = Some((self.language.borrow().invalid_shortcut_status(), true));
            cx.notify();
            return;
        };
        let mut bindings = self.draft.quick_paste_bindings.bindings(self.qpk_action);
        let target_index = if let Some(index) = self.qpk_binding_index
            && index < bindings.len()
        {
            bindings[index] = binding;
            index
        } else if bindings.len() < MAX_BINDINGS_PER_ACTION {
            bindings.push(binding);
            bindings.len() - 1
        } else {
            return;
        };
        self.draft
            .quick_paste_bindings
            .set_bindings(self.qpk_action, bindings);
        self.select_qpk_binding(Some(target_index), cx);
    }

    fn qpk_remove_binding(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.qpk_binding_index else {
            return;
        };
        let mut bindings = self.draft.quick_paste_bindings.bindings(self.qpk_action);
        if index >= bindings.len() {
            return;
        }
        bindings.remove(index);
        let next = (!bindings.is_empty()).then(|| index.min(bindings.len() - 1));
        self.draft
            .quick_paste_bindings
            .set_bindings(self.qpk_action, bindings);
        self.select_qpk_binding(next, cx);
    }

    fn qpk_reset_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.quick_paste_bindings.reset_all();
        let timeout = self
            .draft
            .quick_paste_bindings
            .double_key_stroke_timeout_ms
            .to_string();
        self.qpk_timeout.update(cx, |state, cx| {
            state.set_value(timeout, window, cx);
        });
        let action = self.qpk_action;
        self.select_qpk_action(action, cx);
    }

    fn key_down(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        if let Some(slot) = self.qpk_recording(window) {
            match (key.key.as_str(), key.modifiers.modified()) {
                ("escape", false) => {
                    self.qpk_recording = None;
                    self.edited(cx);
                }
                ("tab", false) => {
                    self.qpk_recording = None;
                    self.edited(cx);
                    return;
                }
                _ => match action_input_from_key(key) {
                    Some(ActionInput::Keyboard { modifiers, vk }) => {
                        let target = match slot {
                            QpkStrokeSlot::First => &mut self.qpk_first,
                            QpkStrokeSlot::Second => &mut self.qpk_second,
                        };
                        target.is_mouse = false;
                        target.keyboard = Some((modifiers, vk));
                        self.qpk_recording = None;
                        self.edited(cx);
                    }
                    _ => {
                        self.status =
                            Some((self.language.borrow().invalid_shortcut_status(), true));
                        cx.notify();
                    }
                },
            }
        } else if let Some(field) = self.recording(window) {
            match (key.key.as_str(), key.modifiers.modified()) {
                ("escape", false) => {
                    self.recording = None;
                    self.edited(cx);
                }
                ("backspace" | "delete", false) if field != ShortcutField::Activate => {
                    self.set_shortcut(field, None, cx);
                }
                ("tab", false) => {
                    self.recording = None;
                    self.edited(cx);
                    return;
                }
                _ => match shortcut_from_key(key) {
                    Some(hotkey) => self.set_shortcut(field, Some(hotkey), cx),
                    None => {
                        self.status =
                            Some((self.language.borrow().invalid_shortcut_status(), true));
                        cx.notify();
                    }
                },
            }
        } else if !key.modifiers.modified() {
            match key.key.as_str() {
                "enter" | "space" => {
                    let fields = match self.tab {
                        Tab::Shortcuts => [
                            ShortcutField::Activate,
                            ShortcutField::ActivateExtra(0),
                            ShortcutField::ActivateExtra(1),
                            ShortcutField::TextOnlyPaste,
                            ShortcutField::SaveCurrent,
                            ShortcutField::CopyAndSave,
                        ]
                        .into_iter()
                        .chain((0..POSITION_COUNT).map(ShortcutField::Position))
                        .collect::<Vec<_>>(),
                        Tab::CopyBuffers => (0..BUFFER_COUNT)
                            .flat_map(|slot| (0..3).map(move |op| ShortcutField::Buffer(slot, op)))
                            .collect(),
                        _ => return,
                    };
                    let Some(field) = fields
                        .into_iter()
                        .find(|field| self.shortcut_focus[field.index()].is_focused(window))
                    else {
                        return;
                    };
                    self.begin_recording(field, window, cx);
                }
                "escape" => window.remove_window(),
                _ => return,
            }
        } else {
            return;
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn candidate(&self, cx: &App) -> Result<Settings> {
        let lang = self.language.borrow();
        let mut settings = self.draft.clone();
        self.paste.read_into(&mut settings.paste_keys, &lang, cx)?;
        settings.database_path = match self.database_path.read(cx).value().trim() {
            "" => None,
            path => Some(path.to_owned()),
        };
        settings.multi_paste_separator = self.separator.read(cx).value().to_string();
        settings.slugify_separator = self.slugify_separator.read(cx).value().to_string();
        settings.diff_app = self.diff_app.read(cx).value().trim().to_owned();
        let [web_search_url, translate_url, qr_code_url] = self
            .send_urls
            .each_ref()
            .map(|input| input.read(cx).value().trim().to_owned());
        settings.web_search_url = if web_search_url.is_empty() {
            ditto_core::share::DEFAULT_WEB_SEARCH_URL.to_owned()
        } else {
            web_search_url
        };
        settings.translate_url = if translate_url.is_empty() {
            ditto_core::share::DEFAULT_TRANSLATE_URL.to_owned()
        } else {
            translate_url
        };
        settings.qr_code_url = qr_code_url;
        if settings.max_saved_copies_enabled {
            settings.max_saved_copies = whole_number(
                &self.maximum.read(cx).value(),
                &lang.max_saved_copies(),
                &lang,
            )?;
        }
        if settings.expire_after_enabled {
            settings.expire_after_days = whole_number(
                &self.expiration.read(cx).value(),
                &lang.expire_after(),
                &lang,
            )?;
        }
        settings.max_clip_size_bytes = whole_number(
            &self.clip_size.read(cx).value(),
            &lang.max_clip_size_label(),
            &lang,
        )?;
        settings.capture.include = self.capture.include.read(cx).value().to_string();
        settings.capture.exclude = self.capture.exclude.read(cx).value().to_string();
        let delay = |input: &Entity<InputState>, label: String| -> Result<u32> {
            let value = whole_number(&input.read(cx).value(), &label, &lang)?;
            ensure!(
                value <= MAX_CAPTURE_DELAY_MS,
                "{}",
                lang.capture_delay_error(&label, MAX_CAPTURE_DELAY_MS)
            );
            Ok(value)
        };
        settings.capture.delay_ms = delay(&self.capture.delay, lang.capture_delay())?;
        settings.capture.copy_and_save_delay_ms =
            delay(&self.capture.copy_delay, lang.copy_and_save_delay())?;
        for (index, (rule, (pattern, executables))) in settings
            .capture
            .regex_exclusions
            .iter_mut()
            .zip(&self.capture.rules)
            .enumerate()
        {
            rule.pattern = pattern.read(cx).value().to_string();
            rule.executables = executables.read(cx).value().to_string();
            ensure!(
                rule.pattern.is_empty() || rule.compile().is_ok(),
                "{}",
                lang.capture_regex_error(index + 1)
            );
        }
        if settings.quick_paste.transparency_enabled {
            settings.quick_paste.transparency_percent = self
                .popup_transparency
                .read(cx)
                .value()
                .parse::<u8>()
                .ok()
                .filter(|&percent| percent <= QuickPasteSettings::MAX_TRANSPARENCY)
                .with_context(|| lang.invalid_transparency(QuickPasteSettings::MAX_TRANSPARENCY))?;
        }
        let timeout = whole_number(
            &self.qpk_timeout.read(cx).value(),
            &lang.qpk_double_stroke_timeout(),
            &lang,
        )?;
        ensure!(
            timeout <= MAX_DOUBLE_KEY_STROKE_TIMEOUT_MS,
            "{}",
            lang.capture_delay_error(
                &lang.qpk_double_stroke_timeout(),
                MAX_DOUBLE_KEY_STROKE_TIMEOUT_MS,
            )
        );
        settings.quick_paste_bindings.double_key_stroke_timeout_ms = timeout;
        ensure!(
            settings.hotkey.is_valid(),
            "{}",
            lang.invalid_hotkey_error()
        );
        Ok(settings)
    }

    fn apply(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = None;
        self.qpk_recording = None;
        let result = self.candidate(cx).and_then(|settings| {
            (self.apply_settings)(settings.clone())?;
            Ok(settings)
        });
        match result {
            Ok(settings) => {
                self.draft = settings;
                if close {
                    window.remove_window();
                } else {
                    let lang = self.language.borrow().clone();
                    window.set_window_title(&lang.options_title());
                    let (choices, selected) = build_theme_choices(
                        &self.theme_catalog,
                        &lang,
                        self.draft.theme.as_deref(),
                    );
                    self.themes.update(cx, |state, cx| {
                        state.set_items(choices, window, cx);
                        state.set_selected_index(
                            Some(gpui_kit::component::IndexPath::new(selected)),
                            window,
                            cx,
                        );
                    });
                    let (choices, selected) =
                        popup_position_choices(&lang, self.draft.quick_paste.position);
                    self.popup_position.update(cx, |state, cx| {
                        state.set_items(choices, window, cx);
                        state.set_selected_index(Some(selected), window, cx);
                    });
                    self.status = Some((lang.settings_saved(), false));
                }
            }
            Err(error) => self.status = Some((format!("{error:#}"), true)),
        }
        cx.notify();
    }

    fn show_about_language(&mut self, window: &Window, cx: &mut Context<Self>) {
        let owner = native_window(window);
        match self.language_catalog.load(self.draft.language.as_deref()) {
            Ok(selected) => {
                let message = self
                    .language
                    .borrow()
                    .about_language_message(&selected.header);
                win32::report_message(owner, &message, false);
            }
            Err(error) => {
                self.status = Some((format!("{error:#}"), true));
                cx.notify();
            }
        }
    }

    fn render_tab(
        &self,
        tab: Tab,
        id: &'static str,
        title: impl Into<SharedString>,
        cx: &Context<Self>,
    ) -> Button {
        let selected = self.tab == tab || (tab == Tab::General && self.tab == Tab::Advanced);
        dialog_button(id, title, cx)
            .bg(rgb(if selected { 0xffffff } else { 0xe8e8e8 }))
            .border_color(rgb(0xa0a0a0))
            .when(selected, |button| button.border_b_0())
            .on_click(cx.listener(move |view, _, _, cx| {
                view.tab = tab;
                view.recording = None;
                if tab == Tab::Stats {
                    view.stats = read_stats(&view.history.borrow());
                }
                view.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }))
    }

    fn render_general(&self, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        Checkbox::new("start-with-windows")
                            .small()
                            .label(lang.start_with_windows())
                            .checked(self.draft.start_with_windows)
                            .on_change(cx.listener(|view, checked: &bool, _, cx| {
                                view.draft.start_with_windows = *checked;
                                view.edited(cx);
                            })),
                    )
                    .child(
                        dialog_button("advanced", lang.advanced_options(), cx).on_click(
                            cx.listener(|view, _, _, cx| {
                                view.tab = Tab::Advanced;
                                view.scroll.set_offset(point(px(0.), px(0.)));
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Checkbox::new("maximum-enabled")
                            .small()
                            .w(px(236.))
                            .label(lang.max_saved_copies())
                            .checked(self.draft.max_saved_copies_enabled)
                            .on_change(cx.listener(|view, checked: &bool, _, cx| {
                                view.draft.max_saved_copies_enabled = *checked;
                                view.edited(cx);
                            })),
                    )
                    .child(numeric_input(
                        &self.maximum,
                        self.draft.max_saved_copies_enabled,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Checkbox::new("expiration-enabled")
                            .small()
                            .w(px(236.))
                            .label(lang.expire_after())
                            .checked(self.draft.expire_after_enabled)
                            .on_change(cx.listener(|view, checked: &bool, _, cx| {
                                view.draft.expire_after_enabled = *checked;
                                view.edited(cx);
                            })),
                    )
                    .child(numeric_input(
                        &self.expiration,
                        self.draft.expire_after_enabled,
                    ))
                    .child(lang.days()),
            )
            .child(
                Checkbox::new("prompt-on-delete")
                    .small()
                    .label(lang.prompt_when_deleting_clips())
                    .checked(self.draft.prompt_when_deleting_clips)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.prompt_when_deleting_clips = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(236.)).child(lang.multi_paste_separator()))
                    .child(Input::new(&self.separator).small().w(px(116.))),
            )
            .child(
                Checkbox::new("multi-paste-reverse")
                    .small()
                    .label(lang.multi_paste_reverse())
                    .checked(self.draft.multi_paste_reverse)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.multi_paste_reverse = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                Checkbox::new("save-multi-paste")
                    .small()
                    .label(lang.save_multi_paste())
                    .checked(self.draft.save_multi_paste)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.save_multi_paste = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                Checkbox::new("send-paste-after-selection")
                    .small()
                    .label(lang.send_paste_after_selection())
                    .checked(self.draft.send_paste_after_selection)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.send_paste_after_selection = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                Checkbox::new("update-order-on-paste")
                    .small()
                    .label(lang.update_order_on_paste())
                    .checked(self.draft.update_order_on_paste)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.update_order_on_paste = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                Checkbox::new("update-order-on-ctrl-c")
                    .small()
                    .label(lang.update_order_on_ctrl_c())
                    .checked(self.draft.update_order_on_ctrl_c)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.update_order_on_ctrl_c = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(236.)).child(lang.slugify_separator()))
                    .child(Input::new(&self.slugify_separator).small().w(px(116.))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(64.)).child(lang.language_label()))
                    .child(
                        Select::new(&self.languages)
                            .id("language")
                            .small()
                            .w(px(180.)),
                    )
                    .child(
                        dialog_button("about-language", lang.about_language(), cx).on_click(
                            cx.listener(|view, _, window, cx| {
                                view.show_about_language(window, cx);
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(64.)).child(lang.theme_label()))
                    .child(Select::new(&self.themes).id("theme").small().w(px(180.)))
                    .child(
                        dialog_button("theme-folder", lang.open_themes_folder(), cx).on_click(
                            cx.listener(|view, _, _, cx| {
                                let result = std::fs::create_dir_all(&view.theme_directory)
                                    .and_then(|()| {
                                        std::process::Command::new("explorer.exe")
                                            .arg(&view.theme_directory)
                                            .spawn()
                                    });
                                let lang = view.language.borrow();
                                view.status = Some(match result {
                                    Ok(_) => (lang.copy_xml_hint(), false),
                                    Err(error) => (lang.open_themes_folder_error(&error), true),
                                });
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div().pt_2().child(
                    dialog_button("import-legacy", lang.import_legacy_database(), cx)
                        .on_click(cx.listener(|view, _, window, _| (view.import_legacy)(window))),
                ),
            )
    }

    fn render_advanced(&self, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        let [copy, cut, paste] = &self.paste.defaults;
        let columns = |name: String, keys: [String; 3]| {
            div()
                .flex()
                .gap(px(6.))
                .child(div().w(px(132.)).child(name))
                .children(keys.map(|label| div().w(px(90.)).child(label)))
        };
        let timings = [
            lang.activation_delay(),
            lang.key_down_delay(),
            lang.clipboard_restore_delay(),
        ];
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(lang.advanced_options()),
            )
            .child(
                Checkbox::new("elevated-paste")
                    .small()
                    .label(lang.elevated_paste())
                    .checked(self.draft.paste_keys.elevated)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.paste_keys.elevated = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                div()
                    .text_color(rgb(0x555555))
                    .child(lang.elevated_paste_hint()),
            )
            .child(
                Checkbox::new("check-for-updates")
                    .small()
                    .label(lang.check_for_updates())
                    .checked(self.draft.check_for_updates)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.check_for_updates = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                Checkbox::new("file-drop-on-drag")
                    .small()
                    .label(lang.file_drop_on_drag())
                    .checked(self.draft.file_drop_on_drag)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.file_drop_on_drag = *checked;
                        view.edited(cx);
                    })),
            )
            .children(
                self.paste
                    .timings
                    .iter()
                    .zip(timings)
                    .map(|(input, label)| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().w(px(280.)).child(label))
                            .child(numeric_input(input, true))
                    }),
            )
            .child(
                div()
                    .pt_2()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(lang.paste_key_sequences()),
            )
            .child(
                div()
                    .text_color(rgb(0x555555))
                    .child(lang.paste_key_syntax()),
            )
            .child(columns(
                lang.paste_key_executable(),
                [
                    lang.copy_buffer_copy(),
                    lang.copy_buffer_cut(),
                    lang.copy_buffer_paste(),
                ],
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().w(px(132.)).child(lang.default_paste_keys()))
                    .children([copy, cut, paste].map(paste_key_input)),
            )
            .children(
                self.paste
                    .executables
                    .iter()
                    .enumerate()
                    .map(|(index, row)| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(Input::new(&row.name).small().w(px(132.)))
                            .children(row.keys.each_ref().map(paste_key_input))
                            .child(
                                dialog_button(
                                    "remove-paste-executable",
                                    lang.remove_paste_executable(),
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        view.paste.executables.remove(index);
                                        view.edited(cx);
                                    },
                                )),
                            )
                            .id(("paste-executable", index))
                    }),
            )
            .child(
                div()
                    .text_color(rgb(0x555555))
                    .child(lang.paste_executable_hint()),
            )
            .child(div().child(
                dialog_button("add-paste-executable", lang.add_paste_executable(), cx).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.paste.executables.push(ExecutableInputs::new(
                            "",
                            &KeySequences::default(),
                            window,
                            cx,
                        ));
                        view.edited(cx);
                    }),
                ),
            ))
            .when_some(crate::log::path(), |tab, log| {
                tab.child(
                    div()
                        .pt_2()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(lang.error_log()),
                )
                .child(div().flex().items_center().gap(px(8.)).child(
                    dialog_button("error-log", lang.open_error_log(), cx).on_click(cx.listener(
                        |view, _, _, cx| {
                            let result = crate::log::path()
                                .ok_or_else(|| std::io::Error::other("no log"))
                                .and_then(|log| {
                                    let mut select = std::ffi::OsString::from("/select,");
                                    select.push(&log);
                                    let target = if log.exists() {
                                        select
                                    } else {
                                        log.parent().unwrap_or(&log).as_os_str().to_owned()
                                    };
                                    std::process::Command::new("explorer.exe")
                                        .arg(target)
                                        .spawn()
                                });
                            if let Err(error) = result {
                                let lang = view.language.borrow();
                                view.status = Some((lang.open_error_log_error(&error), true));
                                cx.notify();
                            }
                        },
                    )),
                ))
                .child(
                    div()
                        .text_color(rgb(0x555555))
                        .child(lang.error_log_hint(&log)),
                )
            })
    }

    fn select_supported_type(&mut self, name: &str, extend: bool, cx: &mut Context<Self>) {
        if extend {
            if let Some(index) = self.types_selected.iter().position(|n| n == name) {
                self.types_selected.remove(index);
            } else {
                self.types_selected.push(name.to_owned());
            }
        } else {
            self.types_selected = vec![name.to_owned()];
        }
        cx.notify();
    }

    fn delete_supported_types(&mut self, cx: &mut Context<Self>) {
        if self.types_selected.is_empty() {
            return;
        }
        let selected = std::mem::take(&mut self.types_selected);
        self.draft
            .capture
            .supported_types
            .retain(|name| !selected.contains(name));
        self.edited(cx);
    }

    fn open_add_type(&mut self, cx: &mut Context<Self>) {
        self.add_type = Some(AddType {
            source: TypeSource::Current,
            candidates: win32::current_clipboard_types(),
            selected: Vec::new(),
        });
        cx.notify();
    }

    fn set_type_source(&mut self, source: TypeSource, window: &mut Window, cx: &mut Context<Self>) {
        let Some(add) = self.add_type.as_mut() else {
            return;
        };
        add.source = source;
        add.selected.clear();
        add.candidates = match source {
            TypeSource::Current => win32::current_clipboard_types(),
            TypeSource::Primary => PRIMARY_TYPES.iter().map(|&name| name.to_owned()).collect(),
            TypeSource::Custom => Vec::new(),
        };
        if source == TypeSource::Custom {
            self.custom_type.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn toggle_type_candidate(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(add) = self.add_type.as_mut() {
            if let Some(index) = add.selected.iter().position(|n| n == name) {
                add.selected.remove(index);
            } else {
                add.selected.push(name.to_owned());
            }
            cx.notify();
        }
    }

    fn confirm_add_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(add) = self.add_type.take() else {
            return;
        };
        let names = if add.source == TypeSource::Custom {
            let custom: String = self
                .custom_type
                .read(cx)
                .value()
                .trim()
                .chars()
                .take(MAX_CUSTOM_TYPE_CHARS)
                .collect();
            self.custom_type
                .update(cx, |input, cx| input.set_value("", window, cx));
            vec![custom]
        } else {
            add.selected
        };
        let types = &mut self.draft.capture.supported_types;
        for name in names {
            if can_save_type(&name) && !types.contains(&name) {
                types.push(name);
            }
        }
        self.edited(cx);
    }

    fn cancel_add_type(&mut self, cx: &mut Context<Self>) {
        self.add_type = None;
        cx.notify();
    }

    fn render_supported_types(&self, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        let mut types = self.draft.capture.supported_types.clone();
        types.sort_by_key(|name| name.to_lowercase());
        let list = div()
            .relative()
            .flex_1()
            .h(px(230.))
            .border_1()
            .border_color(rgb(0xa0a0a0))
            .bg(rgb(0xffffff))
            .child(
                div()
                    .id("supported-types")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.types_scroll)
                    .children(types.into_iter().enumerate().map(|(index, name)| {
                        let selected = self.types_selected.contains(&name);
                        let row_name = name.clone();
                        div()
                            .id(("supported-type", index))
                            .flex()
                            .items_center()
                            .h(px(21.))
                            .px(px(6.))
                            .cursor_pointer()
                            .bg(rgb(if selected { 0x0078d7 } else { 0xffffff }))
                            .text_color(rgb(if selected { 0xffffff } else { 0x000000 }))
                            .when(!selected, |row| row.hover(|s| s.bg(rgb(0xe8f3fc))))
                            .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                                let modifiers = event.modifiers();
                                view.select_supported_type(
                                    &row_name,
                                    modifiers.control || modifiers.shift,
                                    cx,
                                );
                            }))
                            .child(div().truncate().child(name))
                    })),
            )
            .child(Scrollbar::vertical(&self.types_scroll));
        let buttons = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                dialog_button("supported-types-add", lang.supported_types_add(), cx)
                    .disabled(self.add_type.is_some())
                    .on_click(cx.listener(|view, _, _, cx| view.open_add_type(cx))),
            )
            .child(
                dialog_button("supported-types-delete", lang.supported_types_delete(), cx)
                    .disabled(self.types_selected.is_empty())
                    .on_click(cx.listener(|view, _, _, cx| view.delete_supported_types(cx))),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().flex().gap(px(8.)).child(list).child(buttons))
            .child(
                div()
                    .text_color(rgb(0x555555))
                    .child(lang.supported_types_hint()),
            )
            .when_some(self.add_type.as_ref(), |this, add| {
                this.child(self.render_add_type(add, &lang, cx))
            })
    }

    fn render_add_type(&self, add: &AddType, lang: &Language, cx: &Context<Self>) -> Div {
        let source_radio = |id: &'static str, source: TypeSource, label: String| {
            Radio::new(id)
                .label(label)
                .checked(add.source == source)
                .on_click(cx.listener(move |view, _: &bool, window, cx| {
                    view.set_type_source(source, window, cx);
                }))
        };
        let body = if add.source == TypeSource::Custom {
            div()
                .child(Input::new(&self.custom_type).small().w_full())
                .into_any_element()
        } else if add.candidates.is_empty() {
            div()
                .text_color(rgb(0x555555))
                .child(lang.supported_types_clipboard_empty())
                .into_any_element()
        } else {
            div()
                .id("type-candidates")
                .h(px(130.))
                .border_1()
                .border_color(rgb(0xa0a0a0))
                .bg(rgb(0xffffff))
                .overflow_y_scroll()
                .children(add.candidates.iter().enumerate().map(|(index, name)| {
                    let saved = self.draft.capture.supported_types.contains(name);
                    let selected = add.selected.contains(name);
                    let row_name = name.clone();
                    div()
                        .id(("type-candidate", index))
                        .flex()
                        .items_center()
                        .h(px(21.))
                        .px(px(6.))
                        .cursor_pointer()
                        .bg(rgb(if selected { 0x0078d7 } else { 0xffffff }))
                        .text_color(rgb(match (selected, saved) {
                            (true, _) => 0xffffff,
                            (false, true) => 0x808080,
                            (false, false) => 0x000000,
                        }))
                        .when(!selected, |row| row.hover(|s| s.bg(rgb(0xe8f3fc))))
                        .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                            view.toggle_type_candidate(&row_name, cx);
                            if event.click_count() == 2 {
                                view.confirm_add_type(window, cx);
                            }
                        }))
                        .child(div().truncate().child(name.clone()))
                }))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .border_1()
            .border_color(rgb(0xd0d0d0))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(lang.supported_types_add_title()),
            )
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .child(source_radio(
                        "type-source-current",
                        TypeSource::Current,
                        lang.supported_types_current(),
                    ))
                    .child(source_radio(
                        "type-source-primary",
                        TypeSource::Primary,
                        lang.supported_types_primary(),
                    ))
                    .child(source_radio(
                        "type-source-custom",
                        TypeSource::Custom,
                        lang.supported_types_custom(),
                    )),
            )
            .child(body)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        dialog_button("type-add-ok", lang.supported_types_add(), cx).on_click(
                            cx.listener(|view, _, window, cx| view.confirm_add_type(window, cx)),
                        ),
                    )
                    .child(
                        dialog_button("type-add-cancel", lang.cancel(), cx)
                            .on_click(cx.listener(|view, _, _, cx| view.cancel_add_type(cx))),
                    ),
            )
    }

    fn render_capture(&self, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        let duplicates = self.draft.capture.duplicates;
        let row = |label: String, input: Input| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(165.)).flex_shrink_0().child(label))
                .child(input)
        };
        let contents = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(row(
                lang.capture_include(),
                Input::new(&self.capture.include).small().w_full(),
            ))
            .child(row(
                lang.capture_exclude(),
                Input::new(&self.capture.exclude).small().w_full(),
            ))
            .child(
                div()
                    .text_color(rgb(0x555555))
                    .child(lang.capture_executable_hint()),
            )
            .child(row(
                lang.capture_delay(),
                numeric_input(&self.capture.delay, true),
            ))
            .child(row(
                lang.copy_and_save_delay(),
                numeric_input(&self.capture.copy_delay, true),
            ))
            .child(
                Checkbox::new("allow-duplicates")
                    .small()
                    .label(lang.allow_duplicates())
                    .checked(duplicates != DuplicatePolicy::MoveToTop)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.capture.duplicates = if *checked {
                            DuplicatePolicy::AllowExceptConsecutive
                        } else {
                            DuplicatePolicy::MoveToTop
                        };
                        view.edited(cx);
                    })),
            )
            .child(
                Checkbox::new("allow-consecutive-duplicates")
                    .small()
                    .label(lang.allow_consecutive_duplicates())
                    .disabled(duplicates == DuplicatePolicy::MoveToTop)
                    .checked(duplicates == DuplicatePolicy::AllowAll)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.capture.duplicates = if *checked {
                            DuplicatePolicy::AllowAll
                        } else {
                            DuplicatePolicy::AllowExceptConsecutive
                        };
                        view.edited(cx);
                    })),
            )
            .child(div().pt_2().child(lang.capture_regex_exclusions()))
            .child(
                div()
                    .text_color(rgb(0x555555))
                    .child(lang.capture_regex_hint()),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(div().w(px(22.)))
                    .child(div().w(px(185.)).child(lang.capture_regex_pattern()))
                    .child(lang.capture_regex_executables()),
            )
            .children(self.capture.rules.iter().enumerate().map(
                |(index, (pattern, executables))| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().w(px(22.)).child((index + 1).to_string()))
                        .child(Input::new(pattern).small().w(px(185.)))
                        .child(Input::new(executables).small().w(px(185.)))
                },
            ));
        div().h_full().child(
            div()
                .id("capture-options")
                .h_full()
                .overflow_y_scroll()
                .child(contents),
        )
    }

    fn render_quick_paste(&self, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        let popup = self.draft.quick_paste;
        let checkbox = |id, label, field: fn(&mut QuickPasteSettings) -> &mut bool| {
            let mut copy = popup;
            Checkbox::new(id)
                .small()
                .label(label)
                .checked(*field(&mut copy))
                .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                    *field(&mut view.draft.quick_paste) = *checked;
                    view.edited(cx);
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(lang.popup_position_label())
                    .child(Select::new(&self.popup_position).small().w(px(180.))),
            )
            .child(checkbox(
                "always-on-top",
                lang.popup_always_on_top(),
                |popup| &mut popup.always_on_top,
            ))
            .child(checkbox(
                "keep-on-deactivate",
                lang.popup_keep_on_deactivate(),
                |popup| &mut popup.keep_on_deactivate,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(checkbox(
                        "enable-transparency",
                        lang.popup_transparency(),
                        |popup| &mut popup.transparency_enabled,
                    ))
                    .child(numeric_input(
                        &self.popup_transparency,
                        popup.transparency_enabled,
                    ))
                    .child("%"),
            )
            .child(checkbox("show-tray-icon", lang.show_tray_icon(), |popup| {
                &mut popup.show_tray_icon
            }))
            .child(checkbox(
                "show-in-taskbar",
                lang.popup_show_in_taskbar(),
                |popup| &mut popup.show_in_taskbar,
            ))
            .child(
                checkbox(
                    "hide-taskbar-icon-on-close",
                    lang.popup_hide_taskbar_icon_on_close(),
                    |popup| &mut popup.hide_taskbar_icon_on_close,
                )
                .disabled(!popup.show_in_taskbar),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(120.)).child(lang.diff_app_label()))
                    .child(Input::new(&self.diff_app).small().w(px(360.))),
            )
            .children(
                [
                    lang.web_search_url_label(),
                    lang.translate_url_label(),
                    lang.qr_code_url_label(),
                ]
                .into_iter()
                .zip(&self.send_urls)
                .map(|(label, input)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().w(px(120.)).child(label))
                        .child(Input::new(input).small().w(px(360.)))
                }),
            )
            .child(div().text_color(rgb(0x555555)).child(lang.send_url_hint()))
    }

    fn render_shortcuts(&self, window: &Window, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(180.)).child(lang.activate_ditto()))
                    .child(self.render_shortcut(
                        ShortcutField::Activate,
                        Some(self.draft.hotkey),
                        window,
                        cx,
                    ))
                    .child(
                        dialog_button("reset-hotkey", lang.reset_default(), cx).on_click(
                            cx.listener(|view, _, _, cx| {
                                view.set_shortcut(
                                    ShortcutField::Activate,
                                    Some(Hotkey::default()),
                                    cx,
                                )
                            }),
                        ),
                    )
                    .child(
                        dialog_button("global-hotkeys", lang.global_hotkeys(), cx).on_click(
                            cx.listener(|view, _, window, cx| {
                                let entries = (view.global_hotkeys)();
                                let lang = view.language.borrow().clone();
                                open_global_hotkeys_dialog(entries, lang, window, cx);
                            }),
                        ),
                    ),
            )
            .children(
                [
                    (
                        ShortcutField::ActivateExtra(0),
                        self.draft.activate_hotkeys[0],
                        lang.activate_ditto_extra(0),
                    ),
                    (
                        ShortcutField::ActivateExtra(1),
                        self.draft.activate_hotkeys[1],
                        lang.activate_ditto_extra(1),
                    ),
                    (
                        ShortcutField::TextOnlyPaste,
                        self.draft.text_only_paste_hotkey,
                        lang.text_only_paste(),
                    ),
                    (
                        ShortcutField::SaveCurrent,
                        self.draft.capture.save_current,
                        lang.save_current_clipboard(),
                    ),
                    (
                        ShortcutField::CopyAndSave,
                        self.draft.capture.copy_and_save,
                        lang.copy_and_save_clipboard(),
                    ),
                ]
                .map(|(field, key, label)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().w(px(180.)).child(label))
                        .child(self.render_shortcut(field, key, window, cx))
                }),
            )
            .child(div().pt_2().child(lang.paste_position()))
            .children((0..POSITION_COUNT / 2).map(|row| {
                div()
                    .flex()
                    .gap(px(12.))
                    .children([row, row + POSITION_COUNT / 2].map(|index| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().w(px(20.)).child((index + 1).to_string()))
                            .child(self.render_shortcut(
                                ShortcutField::Position(index),
                                self.draft.position_hotkeys[index],
                                window,
                                cx,
                            ))
                    }))
            }))
            .child(
                Checkbox::new("position-move")
                    .small()
                    .label(lang.move_position_clip_to_top())
                    .checked(self.draft.move_position_clip_to_top)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.move_position_clip_to_top = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                Checkbox::new("position-group")
                    .small()
                    .label(lang.position_hotkeys_use_current_group())
                    .checked(self.draft.position_hotkeys_use_current_group)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.position_hotkeys_use_current_group = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                Checkbox::new("send-paste-on-position-hotkeys")
                    .small()
                    .label(lang.send_paste_on_position_hotkeys())
                    .checked(self.draft.send_paste_on_position_hotkeys)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.send_paste_on_position_hotkeys = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                div()
                    .text_color(rgb(0x555555))
                    .child(lang.position_shortcut_hint()),
            )
    }

    fn render_quick_paste_keyboard(&self, window: &Window, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        let selected_bindings = self.draft.quick_paste_bindings.bindings(self.qpk_action);
        let can_add = selected_bindings.len() < MAX_BINDINGS_PER_ACTION;
        let can_remove = self.qpk_binding_index.is_some();

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .relative()
                    .h(px(176.))
                    .border_1()
                    .border_color(rgb(0xa0a0a0))
                    .bg(rgb(0xffffff))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(22.))
                            .px(px(6.))
                            .bg(rgb(0xf0f0f0))
                            .border_b_1()
                            .border_color(rgb(0xd0d0d0))
                            .text_size(px(12.))
                            .child(div().flex_1().child(lang.qpk_command_column()))
                            .child(div().w(px(220.)).child(lang.qpk_shortcut_column())),
                    )
                    .child(
                        div()
                            .id("qpk-commands")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.qpk_commands_scroll)
                            .children(QuickPasteAction::ALL.iter().copied().enumerate().map(
                                |(row_index, action)| {
                                    let selected = action == self.qpk_action;
                                    let summary =
                                        self.draft.quick_paste_bindings.bindings_summary(action);
                                    div()
                                        .id(("qpk-cmd", row_index))
                                        .flex()
                                        .items_center()
                                        .h(px(21.))
                                        .px(px(6.))
                                        .cursor_pointer()
                                        .bg(rgb(if selected { 0x0078d7 } else { 0xffffff }))
                                        .text_color(rgb(if selected { 0xffffff } else { 0x000000 }))
                                        .when(!selected, |row| row.hover(|s| s.bg(rgb(0xe8f3fc))))
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.select_qpk_action(action, cx);
                                        }))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .child(lang.qpk_action_label(action)),
                                        )
                                        .child(div().w(px(220.)).truncate().child(summary))
                                },
                            )),
                    )
                    .child(Scrollbar::vertical(&self.qpk_commands_scroll)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .child(
                        div()
                            .w(px(195.))
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(lang.qpk_shortcuts_for_command())
                            .child(
                                div()
                                    .id("qpk-assigned")
                                    .h(px(124.))
                                    .border_1()
                                    .border_color(rgb(0xa0a0a0))
                                    .bg(rgb(0xffffff))
                                    .overflow_y_scroll()
                                    .children(selected_bindings.iter().enumerate().map(
                                        |(index, binding)| {
                                            let selected = self.qpk_binding_index == Some(index);
                                            div()
                                                .id(("qpk-binding", index))
                                                .h(px(21.))
                                                .px(px(6.))
                                                .flex()
                                                .items_center()
                                                .cursor_pointer()
                                                .bg(rgb(if selected { 0x0078d7 } else { 0xffffff }))
                                                .text_color(rgb(if selected {
                                                    0xffffff
                                                } else {
                                                    0x000000
                                                }))
                                                .when(!selected, |row| {
                                                    row.hover(|s| s.bg(rgb(0xe8f3fc)))
                                                })
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.select_qpk_binding(Some(index), cx);
                                                }))
                                                .child(binding.to_string())
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.))
                                    .child(
                                        dialog_button("qpk-add", lang.qpk_add(), cx)
                                            .disabled(!can_add)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.qpk_add_binding(cx);
                                            })),
                                    )
                                    .child(
                                        dialog_button("qpk-remove", lang.qpk_remove(), cx)
                                            .disabled(!can_remove)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.qpk_remove_binding(cx);
                                            })),
                                    )
                                    .child(
                                        dialog_button("qpk-reset", lang.qpk_reset(), cx).on_click(
                                            cx.listener(|view, _, window, cx| {
                                                view.qpk_reset_all(window, cx);
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(self.render_qpk_stroke_editor(
                                QpkStrokeSlot::First,
                                true,
                                &lang,
                                window,
                                cx,
                            ))
                            .child(
                                Checkbox::new("qpk-enable-second")
                                    .small()
                                    .label(lang.qpk_enable_second_keypress())
                                    .checked(self.qpk_second_enabled)
                                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                                        view.qpk_second_enabled = *checked;
                                        if !*checked
                                            && view.qpk_recording == Some(QpkStrokeSlot::Second)
                                        {
                                            view.qpk_recording = None;
                                        }
                                        view.edited(cx);
                                    })),
                            )
                            .child(self.render_qpk_stroke_editor(
                                QpkStrokeSlot::Second,
                                self.qpk_second_enabled,
                                &lang,
                                window,
                                cx,
                            ))
                            .child(div().flex().justify_end().child(
                                dialog_button("qpk-assign", lang.qpk_assign(), cx).on_click(
                                    cx.listener(|view, _, _, cx| view.qpk_assign_binding(cx)),
                                ),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pt(px(2.))
                    .child(lang.qpk_double_stroke_timeout())
                    .child(numeric_input(&self.qpk_timeout, true)),
            )
    }

    fn render_qpk_stroke_editor(
        &self,
        slot: QpkStrokeSlot,
        enabled: bool,
        lang: &Language,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let (draft, title, prefix, focus_index) = match slot {
            QpkStrokeSlot::First => (self.qpk_first, lang.qpk_first_keypress(), "qpk-1", 0),
            QpkStrokeSlot::Second => (self.qpk_second, lang.qpk_second_keypress(), "qpk-2", 1),
        };
        let recording = self.qpk_recording(window) == Some(slot);
        let key_text = if recording {
            lang.qpk_press_key()
        } else {
            draft
                .keyboard
                .map(|(modifiers, vk)| ActionInput::Keyboard { modifiers, vk }.to_string())
                .unwrap_or_else(|| lang.unassigned_shortcut())
        };

        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .p(px(6.))
            .border_1()
            .border_color(rgb(0xd0d0d0))
            .bg(rgb(if enabled { 0xfafafa } else { 0xf2f2f2 }))
            .child(div().text_size(px(12.)).child(title))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        Checkbox::new(format!("{prefix}-kbd"))
                            .small()
                            .label(lang.qpk_keyboard_shortcut())
                            .checked(!draft.is_mouse)
                            .disabled(!enabled)
                            .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                                if *checked {
                                    let target = match slot {
                                        QpkStrokeSlot::First => &mut view.qpk_first,
                                        QpkStrokeSlot::Second => &mut view.qpk_second,
                                    };
                                    target.is_mouse = false;
                                    view.edited(cx);
                                }
                            })),
                    )
                    .child(
                        Checkbox::new(format!("{prefix}-mouse"))
                            .small()
                            .label(lang.qpk_mouse_click())
                            .checked(draft.is_mouse)
                            .disabled(!enabled)
                            .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                                if *checked {
                                    let target = match slot {
                                        QpkStrokeSlot::First => &mut view.qpk_first,
                                        QpkStrokeSlot::Second => &mut view.qpk_second,
                                    };
                                    target.is_mouse = true;
                                    if view.qpk_recording == Some(slot) {
                                        view.qpk_recording = None;
                                    }
                                    view.edited(cx);
                                }
                            })),
                    ),
            )
            .child(if !draft.is_mouse {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id(format!("{prefix}-key-box"))
                            .role(Role::Button)
                            .track_focus(&self.qpk_focus[focus_index])
                            .flex()
                            .items_center()
                            .flex_1()
                            .h(px(24.))
                            .px(px(6.))
                            .border_1()
                            .border_color(rgb(if recording { 0x0078d7 } else { 0xa0a0a0 }))
                            .bg(rgb(if enabled { 0xffffff } else { 0xf0f0f0 }))
                            .text_color(rgb(if enabled { 0x000000 } else { 0x777777 }))
                            .when(enabled, |box_div| {
                                box_div.cursor_pointer().on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        view.begin_qpk_recording(slot, window, cx);
                                    }),
                                )
                            })
                            .child(key_text),
                    )
                    .child(
                        dialog_button(
                            if slot == QpkStrokeSlot::First {
                                "qpk-1-enter"
                            } else {
                                "qpk-2-enter"
                            },
                            lang.qpk_enter_key(),
                            cx,
                        )
                        .disabled(!enabled)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let target = match slot {
                                QpkStrokeSlot::First => &mut view.qpk_first,
                                QpkStrokeSlot::Second => &mut view.qpk_second,
                            };
                            target.is_mouse = false;
                            target.keyboard = Some((HotkeyModifiers::default(), 0x0D));
                            view.qpk_recording = None;
                            view.edited(cx);
                        })),
                    )
            } else {
                let buttons = [
                    MouseAction::Click,
                    MouseAction::DoubleClick,
                    MouseAction::RightClick,
                    MouseAction::MiddleClick,
                ];
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(div().flex().flex_wrap().gap(px(4.)).children(
                        buttons.into_iter().enumerate().map(|(index, button)| {
                            let selected = draft.mouse_button == button;
                            div()
                                .id((prefix, index))
                                .px(px(6.))
                                .py(px(2.))
                                .border_1()
                                .border_color(rgb(if selected { 0x0078d7 } else { 0xadadad }))
                                .bg(rgb(if selected { 0xd8ecfc } else { 0xe9e9e9 }))
                                .text_size(px(12.))
                                .when(enabled, |chip| {
                                    chip.cursor_pointer().on_click(cx.listener(
                                        move |view, _, _, cx| {
                                            let target = match slot {
                                                QpkStrokeSlot::First => &mut view.qpk_first,
                                                QpkStrokeSlot::Second => &mut view.qpk_second,
                                            };
                                            target.mouse_button = button;
                                            view.edited(cx);
                                        },
                                    ))
                                })
                                .child(lang.qpk_mouse_action(button))
                        }),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                Checkbox::new(format!("{prefix}-shift"))
                                    .small()
                                    .label(lang.qpk_shift())
                                    .checked(draft.mouse_modifiers.shift)
                                    .disabled(!enabled)
                                    .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                                        let target = match slot {
                                            QpkStrokeSlot::First => &mut view.qpk_first,
                                            QpkStrokeSlot::Second => &mut view.qpk_second,
                                        };
                                        target.mouse_modifiers.shift = *checked;
                                        view.edited(cx);
                                    })),
                            )
                            .child(
                                Checkbox::new(format!("{prefix}-ctrl"))
                                    .small()
                                    .label(lang.qpk_control())
                                    .checked(draft.mouse_modifiers.ctrl)
                                    .disabled(!enabled)
                                    .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                                        let target = match slot {
                                            QpkStrokeSlot::First => &mut view.qpk_first,
                                            QpkStrokeSlot::Second => &mut view.qpk_second,
                                        };
                                        target.mouse_modifiers.ctrl = *checked;
                                        view.edited(cx);
                                    })),
                            )
                            .child(
                                Checkbox::new(format!("{prefix}-alt"))
                                    .small()
                                    .label(lang.qpk_alt())
                                    .checked(draft.mouse_modifiers.alt)
                                    .disabled(!enabled)
                                    .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                                        let target = match slot {
                                            QpkStrokeSlot::First => &mut view.qpk_first,
                                            QpkStrokeSlot::Second => &mut view.qpk_second,
                                        };
                                        target.mouse_modifiers.alt = *checked;
                                        view.edited(cx);
                                    })),
                            ),
                    )
            })
    }

    fn render_copy_buffers(&self, window: &Window, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(
                self.draft
                    .copy_buffers
                    .iter()
                    .enumerate()
                    .map(|(slot, buffer)| {
                        let field = |operation, label, hotkey| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(div().w(px(53.)).child(label))
                                .child(self.render_shortcut(
                                    ShortcutField::Buffer(slot, operation),
                                    hotkey,
                                    window,
                                    cx,
                                ))
                        };
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .mt(px(6.))
                            .pt(px(8.))
                            .pb(px(4.))
                            .px(px(10.))
                            .border_1()
                            .border_color(rgb(0xc0c0c0))
                            .child(
                                div()
                                    .absolute()
                                    .top(px(-8.))
                                    .left(px(8.))
                                    .px(px(4.))
                                    .bg(rgb(0xffffff))
                                    .child(lang.copy_buffer_title(slot + 1)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(16.))
                                    .child(field(0, lang.copy_buffer_copy(), buffer.copy))
                                    .child(
                                        Checkbox::new(("copy-sound", slot))
                                            .small()
                                            .label(lang.copy_buffer_sound())
                                            .checked(buffer.play_sound)
                                            .on_change(cx.listener(
                                                move |view, checked: &bool, _, cx| {
                                                    view.draft.copy_buffers[slot].play_sound =
                                                        *checked;
                                                    view.edited(cx);
                                                },
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(16.))
                                    .child(field(1, lang.copy_buffer_paste(), buffer.paste))
                                    .child(field(2, lang.copy_buffer_cut(), buffer.cut)),
                            )
                    }),
            )
            .child(
                div()
                    .pt_2()
                    .text_color(rgb(0x555555))
                    .child(lang.shortcut_hint()),
            )
    }

    fn render_shortcut(
        &self,
        field: ShortcutField,
        hotkey: Option<Hotkey>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        shortcut_field(
            ("record-hotkey", field.index()),
            &self.shortcut_focus[field.index()],
            hotkey,
            self.recording(window) == Some(field),
            &self.language.borrow(),
        )
        .on_click(cx.listener(move |view, _, window, cx| view.begin_recording(field, window, cx)))
    }

    fn render_database(&self, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(lang.database_path())
            .child(database_path_row(
                &self.database_path,
                &self.data_directory,
                &lang,
                cx,
            ))
            .child(div().text_sm().child(lang.database_path_hint()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(236.)).child(lang.max_clip_size_bytes()))
                    .child(numeric_input(&self.clip_size, true)),
            )
            .child(
                Checkbox::new("automatic-backups")
                    .small()
                    .label(lang.automatic_backups())
                    .checked(self.draft.automatic_backups)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.automatic_backups = *checked;
                        view.edited(cx);
                    })),
            )
            .child(lang.automatic_backups_hint())
            .child(
                Checkbox::new("encrypt-history")
                    .small()
                    .label(lang.encrypt_history())
                    .checked(self.draft.encrypt_history)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.encrypt_history = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                div()
                    .text_color(rgb(0x555555))
                    .child(lang.encrypt_history_hint()),
            )
            .child(
                div().flex().gap(px(8.)).children(
                    [
                        ("backup-database", lang.backup_now(), DatabaseAction::Backup),
                        (
                            "compact-database",
                            lang.compact_database(),
                            DatabaseAction::Compact,
                        ),
                        (
                            "repair-database",
                            lang.repair_database(),
                            DatabaseAction::Repair,
                        ),
                    ]
                    .map(|(id, title, action)| {
                        dialog_button(id, title, cx).on_click(cx.listener(
                            move |view, _, window, _| (view.database_action)(action, window),
                        ))
                    }),
                ),
            )
            .child(div().child(
                dialog_button("restore-database", lang.restore_database(), cx).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.confirm_database_action(DatabaseAction::Restore, window, cx)
                    }),
                ),
            ))
            .child(lang.repair_database_hint())
            .child(div().child(
                dialog_button("delete-unused-clips", lang.delete_unused_clips(), cx).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.confirm_database_action(DatabaseAction::DeleteUnusedClips, window, cx)
                    }),
                ),
            ))
            .child(div().child(
                dialog_button("reset-clip-order", lang.reset_clip_order(), cx).on_click(
                    cx.listener(|view, _, window, cx| view.choose_reset_order_group(window, cx)),
                ),
            ))
    }

    /// Reads the counters and database figures again, such as after Remove All.
    pub fn refresh_stats(&mut self, cx: &mut Context<Self>) {
        self.stats = read_stats(&self.history.borrow());
        cx.notify();
    }

    fn render_stats(&self, cx: &Context<Self>) -> Div {
        let lang = self.language.borrow();
        let stats = &self.stats;
        let counters = &stats.counters;
        let since = |time: Option<i64>| {
            time.map_or_else(|| lang.stats_not_started(), crate::stats::format_time)
        };
        let value = |text: String| {
            div()
                .min_w(px(60.))
                .px(px(6.))
                .py(px(2.))
                .border_1()
                .border_color(rgb(0xc8c8c8))
                .bg(rgb(0xffffff))
                .child(text)
        };
        let labeled = |label: String, text: String| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(label)
                .child(value(text))
        };
        let odometer = |title: String, date: String, copies: u64, pastes: u64| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(8.))
                .border_1()
                .border_color(rgb(0xd0d0d0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                        .child(value(date)),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(16.))
                        .child(labeled(lang.stats_copies(), copies.to_string()))
                        .child(labeled(lang.stats_pastes(), pastes.to_string())),
                )
        };
        let (saved_copies, saved_data) = match &stats.saved {
            Ok((copies, data)) => (copies.to_string(), data.to_string()),
            Err(error) => (lang.err_read_stats(error), String::new()),
        };
        let (days, hours, minutes) = days_hours_minutes(crate::stats::now() - stats.started);
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(odometer(
                lang.stats_odometer(),
                since(counters.total_since),
                counters.total_copies,
                counters.total_pastes,
            ))
            .child(
                odometer(
                    lang.stats_trip_odometer(),
                    since(counters.trip_since),
                    counters.trip_copies,
                    counters.trip_pastes,
                )
                .child(div().child(
                    dialog_button("reset-trip", lang.stats_reset(), cx).on_click(cx.listener(
                        |view, _, _, cx| {
                            crate::stats::reset_trip();
                            view.refresh_stats(cx);
                        },
                    )),
                )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(labeled(lang.stats_saved_copies(), saved_copies))
                    .child(labeled(lang.stats_saved_copy_data(), saved_data))
                    .child(
                        dialog_button("remove-all-clips", lang.stats_remove_all(), cx).on_click(
                            cx.listener(|view, _, window, cx| {
                                view.confirm_database_action(DatabaseAction::RemoveAll, window, cx)
                            }),
                        ),
                    ),
            )
            .child(labeled(
                lang.stats_last_started(),
                crate::stats::format_time(stats.started),
            ))
            .child(labeled(
                lang.stats_since_last_start(),
                lang.stats_days_hours_minutes(days, hours, minutes),
            ))
            .child(labeled(
                lang.stats_database_size(),
                stats
                    .database_size
                    .map(crate::stats::format_size)
                    .unwrap_or_default(),
            ))
    }

    fn choose_reset_order_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.language.borrow().clone();
        let groups = match self.history.borrow().list_groups() {
            Ok(groups) => groups,
            Err(error) => {
                self.status = Some((lang.err_list_groups(&error), true));
                cx.notify();
                return;
            }
        };
        let mut choices = vec![GroupChoice {
            title: lang.no_group_root().into(),
            id: ROOT_GROUP_ID,
        }];
        choices.extend(
            crate::popup::tree_rows(&groups)
                .into_iter()
                .map(|(group, depth)| GroupChoice {
                    title: format!("{}{}", "　".repeat(depth), group.name).into(),
                    id: group.id,
                }),
        );
        let select = cx.new(|cx| {
            SelectState::new(
                choices,
                Some(gpui_kit::component::IndexPath::new(0)),
                window,
                cx,
            )
        });
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let view = view.clone();
            let selected = select.clone();
            dialog
                .title(lang.choose_reset_order_group())
                .child(Select::new(&select).id("reset-order-group").w_full())
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().child(dialog_button(
                            "cancel-reset-clip-order",
                            lang.cancel(),
                            cx,
                        )))
                        .child(DialogAction::new().child(dialog_button(
                            "confirm-reset-clip-order",
                            lang.ok(),
                            cx,
                        ))),
                )
                .on_ok(move |_, window, cx| {
                    let group = selected
                        .read(cx)
                        .selected_value()
                        .copied()
                        .unwrap_or(ROOT_GROUP_ID);
                    let _ = view.update(cx, |view, _| {
                        (view.database_action)(DatabaseAction::ResetClipOrder(group), window);
                    });
                    true
                })
        });
    }

    fn confirm_database_action(
        &self,
        action: DatabaseAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.language.borrow().clone();
        let (title, prompt) = match action {
            DatabaseAction::Restore => (lang.restore_database(), lang.restore_database_prompt()),
            DatabaseAction::DeleteUnusedClips => (
                lang.delete_unused_clips(),
                lang.delete_unused_clips_prompt(),
            ),
            DatabaseAction::RemoveAll => (lang.stats_remove_all(), lang.remove_all_prompt()),
            _ => return,
        };
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .confirm()
                .centered()
                .title(title.clone())
                .description(prompt.clone())
                .ok_text(lang.ok())
                .cancel_text(lang.cancel())
                .on_ok(move |_, window, cx| {
                    let _ = view.update(cx, |view, _| {
                        (view.database_action)(action, window);
                    });
                    true
                })
        });
    }
}

impl Render for OptionsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.language.borrow().clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .p(px(12.))
            .font_family("Segoe UI")
            .text_size(px(13.))
            .line_height(px(16.))
            .text_color(rgb(0x000000))
            .bg(rgb(0xf0f0f0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap(px(2.))
                    .child(self.render_tab(Tab::General, "general", lang.tab_general(), cx))
                    .child(self.render_tab(Tab::Capture, "capture", lang.capture_tab(), cx))
                    .child(self.render_tab(
                        Tab::SupportedTypes,
                        "supported-types",
                        lang.supported_types_tab(),
                        cx,
                    ))
                    .child(self.render_tab(
                        Tab::QuickPaste,
                        "quick-paste",
                        lang.tab_quick_paste(),
                        cx,
                    ))
                    .child(self.render_tab(
                        Tab::QuickPasteKeyboard,
                        "quick-paste-keyboard",
                        lang.tab_quick_paste_keyboard(),
                        cx,
                    ))
                    .child(self.render_tab(Tab::Shortcuts, "shortcuts", lang.tab_shortcuts(), cx))
                    .child(self.render_tab(
                        Tab::CopyBuffers,
                        "copy-buffers",
                        lang.tab_copy_buffers(),
                        cx,
                    ))
                    .child(self.render_tab(Tab::Database, "database", lang.tab_database(), cx))
                    .child(self.render_tab(Tab::Stats, "stats", lang.stats_tab(), cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(rgb(0xa0a0a0))
                    .bg(rgb(0xffffff))
                    .child(
                        div()
                            .id("options-tab-body")
                            .flex_1()
                            .min_h_0()
                            .p(px(12.))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(match self.tab {
                                Tab::General => self.render_general(cx),
                                Tab::Advanced => self.render_advanced(cx),
                                Tab::Capture => self.render_capture(cx),
                                Tab::SupportedTypes => self.render_supported_types(cx),
                                Tab::QuickPaste => self.render_quick_paste(cx),
                                Tab::QuickPasteKeyboard => {
                                    self.render_quick_paste_keyboard(window, cx)
                                }
                                Tab::Shortcuts => self.render_shortcuts(window, cx),
                                Tab::CopyBuffers => self.render_copy_buffers(window, cx),
                                Tab::Database => self.render_database(cx),
                                Tab::Stats => self.render_stats(cx),
                            }),
                    )
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pt(px(10.))
                    .child(div().flex_1().min_w_0().when_some(
                        self.status.clone(),
                        |label, (message, error)| {
                            label
                                .text_color(rgb(if error { 0x9d1616 } else { 0x235d2c }))
                                .child(message)
                        },
                    ))
                    .child(
                        dialog_button("ok", lang.ok(), cx).w(px(72.)).on_click(
                            cx.listener(|view, _, window, cx| view.apply(true, window, cx)),
                        ),
                    )
                    .child(
                        dialog_button("cancel", lang.cancel(), cx)
                            .w(px(72.))
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        dialog_button("apply", lang.apply(), cx)
                            .w(px(72.))
                            .on_click(
                                cx.listener(|view, _, window, cx| view.apply(false, window, cx)),
                            ),
                    ),
            )
    }
}

impl PasteInputs {
    fn new(
        settings: &PasteKeySettings,
        window: &mut Window,
        cx: &mut Context<OptionsWindow>,
    ) -> Self {
        let timings = [
            settings.activation_delay_ms,
            settings.key_down_delay_ms,
            settings.clipboard_restore_delay_ms,
        ]
        .map(|value| numeric_state(value, window, cx));
        let defaults = sequence_states(&settings.defaults, window, cx);
        let subscriptions = timings
            .iter()
            .chain(&defaults)
            .map(|input| cx.subscribe_in(input, window, OptionsWindow::input_changed))
            .collect();
        let executables = settings
            .executables
            .iter()
            .map(|entry| ExecutableInputs::new(&entry.executable, &entry.keys, window, cx))
            .collect();
        Self {
            timings,
            defaults,
            executables,
            _subscriptions: subscriptions,
        }
    }

    fn read_into(&self, settings: &mut PasteKeySettings, lang: &Language, cx: &App) -> Result<()> {
        let [activation, hold, restore] = &self.timings;
        let delay = |input: &Entity<InputState>, label: String, max| -> Result<u32> {
            let value = whole_number(&input.read(cx).value(), &label, lang)?;
            ensure!(value <= max, "{}", lang.capture_delay_error(&label, max));
            Ok(value)
        };
        settings.activation_delay_ms =
            delay(activation, lang.activation_delay(), MAX_ACTIVATION_DELAY_MS)?;
        settings.key_down_delay_ms = delay(hold, lang.key_down_delay(), MAX_KEY_DOWN_DELAY_MS)?;
        settings.clipboard_restore_delay_ms = delay(
            restore,
            lang.clipboard_restore_delay(),
            MAX_RESTORE_DELAY_MS,
        )?;
        settings.defaults = read_sequences(&self.defaults, cx);
        let validate = |keys: &KeySequences, label: &str, allow_blank| -> Result<()> {
            for (sequence, action) in keys.iter().zip([
                lang.copy_buffer_copy(),
                lang.copy_buffer_cut(),
                lang.copy_buffer_paste(),
            ]) {
                ensure!(
                    (allow_blank && sequence.is_empty()) || parse_sequence(sequence).is_some(),
                    "{}",
                    lang.paste_sequence_error(label, &action)
                );
            }
            Ok(())
        };
        validate(&settings.defaults, &lang.default_paste_keys(), false)?;
        settings.executables = self
            .executables
            .iter()
            .map(|row| ExecutableKeys {
                executable: row.name.read(cx).value().trim().to_owned(),
                keys: read_sequences(&row.keys, cx),
            })
            .collect();
        for (index, entry) in settings.executables.iter().enumerate() {
            ensure!(
                settings.valid_executable(index),
                "{}",
                lang.paste_executable_error(index + 1)
            );
            validate(&entry.keys, &entry.executable, true)?;
        }
        Ok(())
    }
}

impl ExecutableInputs {
    fn new(
        name: &str,
        sequences: &KeySequences,
        window: &mut Window,
        cx: &mut Context<OptionsWindow>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name.to_owned()));
        let keys = sequence_states(sequences, window, cx);
        let subscriptions = std::iter::once(&name)
            .chain(&keys)
            .map(|input| cx.subscribe_in(input, window, OptionsWindow::input_changed))
            .collect();
        Self {
            name,
            keys,
            _subscriptions: subscriptions,
        }
    }
}

fn sequence_states(
    sequences: &KeySequences,
    window: &mut Window,
    cx: &mut Context<OptionsWindow>,
) -> [Entity<InputState>; 3] {
    [&sequences.copy, &sequences.cut, &sequences.paste]
        .map(|sequence| cx.new(|cx| InputState::new(window, cx).default_value(sequence.clone())))
}

fn read_sequences(inputs: &[Entity<InputState>; 3], cx: &App) -> KeySequences {
    let [copy, cut, paste] = inputs
        .each_ref()
        .map(|input| input.read(cx).value().trim().to_owned());
    KeySequences { copy, cut, paste }
}

fn paste_key_input(input: &Entity<InputState>) -> Input {
    Input::new(input).small().w(px(90.))
}

fn popup_position_choices(
    language: &Language,
    selected: QuickPastePosition,
) -> (Vec<PopupPositionChoice>, gpui_kit::component::IndexPath) {
    let positions = [
        QuickPastePosition::Caret,
        QuickPastePosition::Cursor,
        QuickPastePosition::Previous,
    ];
    let choices = positions
        .into_iter()
        .map(|position| PopupPositionChoice {
            title: language.popup_position(position).into(),
            position,
        })
        .collect();
    let index = positions
        .iter()
        .position(|&position| position == selected)
        .unwrap_or(0);
    (choices, gpui_kit::component::IndexPath::new(index))
}

fn build_theme_choices(
    theme_catalog: &Themes,
    language: &Language,
    current: Option<&str>,
) -> (Vec<ThemeChoice>, usize) {
    let mut names = vec!["(Ditto)".to_owned()];
    names.extend(theme_catalog.names());
    let mut choices = vec![ThemeChoice {
        title: language.follow_windows_theme().into(),
        name: None,
    }];
    choices.extend(names.into_iter().map(|name| ThemeChoice {
        title: name.clone().into(),
        name: Some(name),
    }));
    let selected = match current {
        None | Some("") => 0,
        Some(name) if is_default_name(name) => 1,
        Some(name) => choices
            .iter()
            .position(|item| {
                item.name
                    .as_deref()
                    .is_some_and(|item| item.eq_ignore_ascii_case(name))
            })
            .unwrap_or(1),
    };
    (choices, selected)
}

fn native_window(window: &Window) -> Option<HWND> {
    match raw_window_handle::HasWindowHandle::window_handle(window)
        .ok()?
        .as_raw()
    {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as _)),
        _ => None,
    }
}

pub(crate) fn shortcut_field(
    id: impl Into<ElementId>,
    focus: &FocusHandle,
    hotkey: Option<Hotkey>,
    recording: bool,
    lang: &Language,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .track_focus(focus)
        .flex()
        .items_center()
        .w(px(106.))
        .h(px(25.))
        .px(px(6.))
        .border_1()
        .border_color(rgb(0xa0a0a0))
        .focus(|style| style.border_color(rgb(0x0078d7)))
        .bg(rgb(0xffffff))
        .text_color(rgb(0x000000))
        .cursor_pointer()
        .child(if recording {
            lang.press_shortcut()
        } else {
            hotkey.map_or_else(|| lang.unassigned_shortcut(), |key| key.to_string())
        })
}

pub(crate) fn database_path_row(
    input: &Entity<InputState>,
    directory: &Path,
    lang: &Language,
    cx: &App,
) -> Div {
    let browse = input.clone();
    let use_default = input.clone();
    let directory = directory.to_path_buf();
    let default_label = lang.use_default_database();
    let lang = lang.clone();
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(div().flex_1().min_w_0().child(Input::new(input).small()))
        .child(
            dialog_button("browse-database", lang.database_browse(), cx).on_click(
                move |_, window, cx| {
                    let Some(owner) = native_window(window) else {
                        return;
                    };
                    let value = browse.read(cx).value();
                    let path = crate::data_directory::database_path(&directory, Some(&value));
                    let result = win32::choose_database_file(
                        owner,
                        path.parent()
                            .filter(|path| path.is_dir())
                            .or(Some(&directory)),
                        &lang.choose_working_database(),
                        (&lang.working_database_filter(), "*.sqlite3;*.db"),
                        &lang.file_filter_all(),
                    );
                    match result {
                        Ok(Some(path)) => browse.update(cx, |input, cx| {
                            input.set_value(path.to_string_lossy().into_owned(), window, cx);
                        }),
                        Ok(None) => {}
                        Err(error) => {
                            win32::report_message(
                                Some(owner),
                                &format!("{}: {error:#}", lang.database_picker_error()),
                                true,
                            );
                        }
                    }
                },
            ),
        )
        .child(
            dialog_button("default-database", default_label, cx).on_click(move |_, window, cx| {
                use_default.update(cx, |input, cx| input.set_value("", window, cx));
            }),
        )
}

/// Gives `alert` Cancel and OK buttons, and runs `accept` only from OK.
///
/// The dialog confirms on Enter whichever button has the focus, and it opens
/// with the focus on Cancel. Here Enter counts as OK only while OK has the
/// focus, and closes the dialog otherwise. `buttons` are the focus handles of
/// Cancel and OK; create them once per dialog, outside its builder.
pub(crate) fn confirm_with_ok_only(
    alert: AlertDialog,
    buttons: &[FocusHandle; 2],
    lang: &Language,
    accept: impl Fn(&mut Window, &mut App) + 'static,
) -> AlertDialog {
    let [cancel, ok] = buttons.clone();
    let focused_ok = ok.clone();
    alert
        .footer(
            DialogFooter::new()
                .child(
                    Button::new("cancel")
                        .label(lang.cancel())
                        .track_focus(&cancel)
                        .on_click(move |_, window, cx| {
                            cancel.dispatch_action(&Cancel, window, cx);
                        }),
                )
                .child(
                    Button::new("ok")
                        .primary()
                        .label(lang.ok())
                        .track_focus(&ok)
                        .on_click(move |_, window, cx| {
                            ok.focus(window, cx);
                            ok.dispatch_action(&Confirm { secondary: false }, window, cx);
                        }),
                ),
        )
        .on_ok(move |_, window, cx| {
            if focused_ok.is_focused(window) {
                accept(window, cx);
            }
            true
        })
}

pub(crate) fn dialog_button(id: &'static str, title: impl Into<SharedString>, cx: &App) -> Button {
    Button::new(id)
        .small()
        .h(px(25.))
        .px(px(11.))
        .text_size(px(13.))
        .rounded(px(2.))
        .custom(
            ButtonCustomVariant::new(cx)
                .color(rgb(0xe9e9e9).into())
                .foreground(rgb(0x000000).into())
                .hover(rgb(0xe2f1fc).into())
                .active(rgb(0xcce4f7).into()),
        )
        .border_1()
        .border_color(rgb(0xadadad))
        .label(title)
}

fn numeric_state(
    value: u32,
    window: &mut Window,
    cx: &mut Context<OptionsWindow>,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(value.to_string())
            .validate(|text, _| text.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

fn numeric_input(state: &Entity<InputState>, enabled: bool) -> Input {
    Input::new(state)
        .small()
        .w(px(66.))
        .h(px(23.))
        .rounded_none()
        .appearance(false)
        .border_1()
        .border_color(rgb(0xa0a0a0))
        .bg(rgb(if enabled { 0xffffff } else { 0xf0f0f0 }))
        .disabled(!enabled)
}

fn whole_number(text: &str, label: &str, language: &Language) -> Result<u32> {
    text.parse::<u32>()
        .with_context(|| language.whole_number_error(label))
}

pub(crate) fn open_global_hotkeys_dialog(
    entries: Vec<GlobalHotkeyEntry>,
    lang: Language,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let content = div()
            .w_full()
            .min_w(px(340.))
            .flex()
            .flex_col()
            .border_1()
            .border_color(rgb(0xa0a0a0))
            .bg(rgb(0xffffff))
            .text_size(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(24.))
                    .px(px(6.))
                    .bg(rgb(0xf0f0f0))
                    .border_b_1()
                    .border_color(rgb(0xd0d0d0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(lang.global_hotkeys_description()),
                    )
                    .child(div().w(px(105.)).child(lang.global_hotkeys_hotkey()))
                    .child(div().w(px(72.)).child(lang.global_hotkeys_registered())),
            )
            .child(if entries.is_empty() {
                div()
                    .p(px(10.))
                    .text_color(rgb(0x555555))
                    .child(lang.global_hotkeys_empty())
                    .into_any_element()
            } else {
                div()
                    .id("global-hotkeys-list")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .children(entries.iter().enumerate().map(|(index, entry)| {
                        div()
                            .id(("global-hk", index))
                            .flex()
                            .items_center()
                            .h(px(22.))
                            .px(px(6.))
                            .border_b_1()
                            .border_color(rgb(0xeeeeee))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(entry.description.clone()),
                            )
                            .child(div().w(px(105.)).truncate().child(entry.hotkey.to_string()))
                            .child(
                                div()
                                    .w(px(72.))
                                    .text_color(rgb(if entry.registered {
                                        0x235d2c
                                    } else {
                                        0x9d1616
                                    }))
                                    .child(if entry.registered {
                                        lang.global_hotkeys_yes()
                                    } else {
                                        lang.global_hotkeys_error()
                                    }),
                            )
                    }))
                    .into_any_element()
            });
        alert
            .centered()
            .title(lang.global_hotkeys())
            .ok_text(lang.editor_close())
            .child(content)
    });
}

pub(crate) fn vk_from_keystroke(key: &Keystroke) -> Option<(HotkeyModifiers, u16)> {
    let mut modifiers = HotkeyModifiers {
        ctrl: key.modifiers.control,
        alt: key.modifiers.alt,
        shift: key.modifiers.shift,
        win: key.modifiers.platform,
    };
    let vk = match key.key.as_str() {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" => 0x0D,
        "escape" => 0x1B,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "insert" => 0x2D,
        "delete" => 0x2E,
        "numpad0" => 0x60,
        "numpad1" => 0x61,
        "numpad2" => 0x62,
        "numpad3" => 0x63,
        "numpad4" => 0x64,
        "numpad5" => 0x65,
        "numpad6" => 0x66,
        "numpad7" => 0x67,
        "numpad8" => 0x68,
        "numpad9" => 0x69,
        name => {
            if let Some(number) = name
                .strip_prefix('f')
                .and_then(|suffix| suffix.parse::<u16>().ok())
                && (1..=24).contains(&number)
            {
                0x70 + number - 1
            } else {
                let mut units = name.encode_utf16();
                let unit = units.next()?;
                if units.next().is_some() {
                    return None;
                }
                let scan = unsafe { VkKeyScanW(unit) };
                if scan == -1 {
                    return None;
                }
                modifiers.shift |= scan & 0x100 != 0;
                (scan & 0xff) as u16
            }
        }
    };
    Some((modifiers, vk))
}

pub(crate) fn shortcut_from_key(key: &Keystroke) -> Option<Hotkey> {
    let (modifiers, vk) = vk_from_keystroke(key)?;
    let hotkey = Hotkey { modifiers, vk };
    hotkey.is_valid().then_some(hotkey)
}

pub(crate) fn action_input_from_key(key: &Keystroke) -> Option<ActionInput> {
    let (modifiers, vk) = vk_from_keystroke(key)?;
    let input = ActionInput::Keyboard { modifiers, vk };
    input.is_valid().then_some(input)
}

fn read_stats(history: &History) -> StatsView {
    let (counters, started) = crate::stats::snapshot();
    StatsView {
        counters,
        started,
        saved: history.saved_counts().map_err(|error| error.to_string()),
        database_size: history
            .database_file()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|metadata| metadata.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Language, action_input_from_key, shortcut_from_key, whole_number};
    use gpui_kit::Keystroke;

    #[test]
    fn validates_history_limits() {
        let language = Language::default();
        assert_eq!(whole_number("500", "Maximum", &language).unwrap(), 500);
        assert_eq!(whole_number("0", "Maximum", &language).unwrap(), 0);
        for input in ["", "-1", "1.5", "4294967296"] {
            assert!(whole_number(input, "Maximum", &language).is_err());
        }
    }

    #[test]
    fn records_key_combinations_but_not_an_unmodified_or_unknown_key() {
        for (input, expected) in [("ctrl-shift-v", "Ctrl+Shift+V"), ("alt-f1", "Alt+F1")] {
            let key = Keystroke::parse(input).unwrap();
            assert_eq!(shortcut_from_key(&key).unwrap().to_string(), expected);
        }
        for input in ["", "v", "ctrl-shift-unknown"] {
            assert!(
                Keystroke::parse(input)
                    .ok()
                    .and_then(|key| shortcut_from_key(&key))
                    .is_none()
            );
        }
    }

    #[test]
    fn action_input_accepts_unmodified_and_modified_keys() {
        for (input, expected) in [
            ("f3", "F3"),
            ("enter", "Enter"),
            ("shift-enter", "Shift+Enter"),
            ("ctrl-1", "Ctrl+1"),
            ("delete", "Delete"),
        ] {
            let key = Keystroke::parse(input).unwrap();
            assert_eq!(action_input_from_key(&key).unwrap().to_string(), expected);
        }
    }
}
