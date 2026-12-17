use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result, ensure};
use ditto_core::capture::{DuplicatePolicy, MAX_CAPTURE_DELAY_MS, REGEX_EXCLUSION_COUNT};
use ditto_core::paste_keys::{
    ExecutableKeys, KeySequences, MAX_ACTIVATION_DELAY_MS, MAX_KEY_DOWN_DELAY_MS,
    MAX_RESTORE_DELAY_MS, PasteKeySettings, parse_sequence,
};
use ditto_core::{
    BUFFER_COUNT, History, Hotkey, HotkeyModifiers, POSITION_COUNT, QuickPastePosition,
    QuickPasteSettings, ROOT_GROUP_ID, Settings,
};
use gpui_kit::component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::{DialogAction, DialogClose, DialogFooter},
    input::{Input, InputEvent, InputState},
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
    QuickPaste,
    Shortcuts,
    CopyBuffers,
    Database,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShortcutField {
    Activate,
    Position(usize),
    Buffer(usize, usize),
    SaveCurrent,
    CopyAndSave,
}

impl ShortcutField {
    fn index(self) -> usize {
        match self {
            Self::Activate => 0,
            Self::Position(index) => 1 + index,
            Self::Buffer(slot, operation) => 1 + POSITION_COUNT + slot * 3 + operation,
            Self::SaveCurrent => 1 + POSITION_COUNT + 3 * BUFFER_COUNT,
            Self::CopyAndSave => 2 + POSITION_COUNT + 3 * BUFFER_COUNT,
        }
    }

    fn optional(self, settings: &mut Settings) -> Option<&mut Option<Hotkey>> {
        match self {
            Self::Activate => None,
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
    ResetClipOrder(i64),
}

type DatabaseActionHandler = dyn Fn(DatabaseAction, &Window);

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
    scroll: ScrollHandle,
    shortcut_focus: [FocusHandle; 3 + POSITION_COUNT + 3 * BUFFER_COUNT],
    recording: Option<ShortcutField>,
    status: Option<(String, bool)>,
    apply_settings: Box<dyn Fn(Settings) -> Result<()>>,
    import_legacy: Box<dyn Fn(&Window)>,
    database_action: Box<DatabaseActionHandler>,
    _subscriptions: [Subscription; 11],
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
            scroll: ScrollHandle::new(),
            shortcut_focus,
            recording: None,
            status: None,
            apply_settings: Box::new(apply_settings),
            import_legacy: Box::new(import_legacy),
            database_action: Box::new(database_action),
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
                keys,
            ],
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

    fn key_down(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        if let Some(field) = self.recording(window) {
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
                        Tab::Shortcuts => std::iter::once(ShortcutField::Activate)
                            .chain([ShortcutField::SaveCurrent, ShortcutField::CopyAndSave])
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
        ensure!(
            settings.hotkey.is_valid(),
            "{}",
            lang.invalid_hotkey_error()
        );
        Ok(settings)
    }

    fn apply(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = None;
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
                    .child(div().w(px(116.)).child(lang.activate_ditto()))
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
                    ),
            )
            .children(
                [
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
                    .items_end()
                    .gap(px(2.))
                    .child(self.render_tab(Tab::General, "general", lang.tab_general(), cx))
                    .child(self.render_tab(Tab::Capture, "capture", lang.capture_tab(), cx))
                    .child(self.render_tab(
                        Tab::QuickPaste,
                        "quick-paste",
                        lang.tab_quick_paste(),
                        cx,
                    ))
                    .child(self.render_tab(Tab::Shortcuts, "shortcuts", lang.tab_shortcuts(), cx))
                    .child(self.render_tab(
                        Tab::CopyBuffers,
                        "copy-buffers",
                        lang.tab_copy_buffers(),
                        cx,
                    ))
                    .child(self.render_tab(Tab::Database, "database", lang.tab_database(), cx)),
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
                                Tab::QuickPaste => self.render_quick_paste(cx),
                                Tab::Shortcuts => self.render_shortcuts(window, cx),
                                Tab::CopyBuffers => self.render_copy_buffers(window, cx),
                                Tab::Database => self.render_database(cx),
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

pub(crate) fn shortcut_from_key(key: &Keystroke) -> Option<Hotkey> {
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
    let hotkey = Hotkey { modifiers, vk };
    hotkey.is_valid().then_some(hotkey)
}

#[cfg(test)]
mod tests {
    use super::{Language, shortcut_from_key, whole_number};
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
}
