use std::path::PathBuf;

use anyhow::{Context as _, Result, ensure};
use ditto_core::{Hotkey, HotkeyModifiers, Settings};
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectItem, SelectState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use windows::Win32::UI::Input::KeyboardAndMouse::VkKeyScanW;

use crate::theme::{Themes, is_default_name};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Shortcuts,
    Database,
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
    Compact,
    Repair,
}

type DatabaseActionHandler = dyn Fn(DatabaseAction, &Window);

pub struct OptionsWindow {
    draft: Settings,
    tab: Tab,
    maximum: Entity<InputState>,
    expiration: Entity<InputState>,
    separator: Entity<InputState>,
    themes: Entity<SelectState<Vec<ThemeChoice>>>,
    theme_directory: PathBuf,
    clip_size: Entity<InputState>,
    shortcut_focus: FocusHandle,
    recording: bool,
    status: Option<(String, bool)>,
    apply_settings: Box<dyn Fn(Settings) -> Result<()>>,
    import_legacy: Box<dyn Fn(&Window)>,
    database_action: Box<DatabaseActionHandler>,
    _subscriptions: [Subscription; 7],
}

impl OptionsWindow {
    pub fn new(
        settings: Settings,
        theme_catalog: Themes,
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
        let clip_size = numeric_state(settings.max_clip_size_bytes, window, cx);
        let maximum_edits = cx.subscribe_in(&maximum, window, Self::input_changed);
        let expiration_edits = cx.subscribe_in(&expiration, window, Self::input_changed);
        let separator_edits = cx.subscribe_in(&separator, window, Self::input_changed);
        let size_edits = cx.subscribe_in(&clip_size, window, Self::input_changed);
        let mut names = vec!["(Ditto)".to_owned()];
        names.extend(theme_catalog.names());
        let mut choices = vec![ThemeChoice {
            title: "Follow Windows theme".into(),
            name: None,
        }];
        choices.extend(names.into_iter().map(|name| ThemeChoice {
            title: name.clone().into(),
            name: Some(name),
        }));
        let selected = match settings.theme.as_deref() {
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
        let shortcut_focus = cx.focus_handle().tab_stop(true);
        let shortcut_blur = cx.on_blur(&shortcut_focus, window, |view, _, cx| {
            view.recording = false;
            cx.notify();
        });
        let window_id = window.window_handle().window_id();
        let entity = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() == window_id {
                let _ = entity.update(cx, |view, cx| view.key_down(&event.keystroke, window, cx));
            }
        });
        Self {
            draft: Settings {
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
            themes,
            theme_directory: theme_catalog.user_directory,
            clip_size,
            shortcut_focus,
            recording: false,
            status: None,
            apply_settings: Box::new(apply_settings),
            import_legacy: Box::new(import_legacy),
            database_action: Box::new(database_action),
            _subscriptions: [
                maximum_edits,
                expiration_edits,
                separator_edits,
                theme_edits,
                size_edits,
                shortcut_blur,
                keys,
            ],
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

    fn is_recording(&self, window: &Window) -> bool {
        self.tab == Tab::Shortcuts && self.recording && self.shortcut_focus.is_focused(window)
    }

    pub fn capture_registered_shortcut(
        &mut self,
        hotkey: Hotkey,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !window.is_window_active() || !self.is_recording(window) {
            return false;
        }
        self.set_shortcut(hotkey, cx);
        true
    }

    fn begin_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_focus.focus(window, cx);
        self.recording = true;
        self.edited(cx);
    }

    fn set_shortcut(&mut self, hotkey: Hotkey, cx: &mut Context<Self>) {
        self.draft.hotkey = hotkey;
        self.recording = false;
        self.edited(cx);
    }

    fn key_down(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_recording(window) {
            match (key.key.as_str(), key.modifiers.modified()) {
                ("escape", false) => self.set_shortcut(self.draft.hotkey, cx),
                ("tab", false) => {
                    self.recording = false;
                    self.edited(cx);
                    return;
                }
                _ => match shortcut_from_key(key) {
                    Some(hotkey) => self.set_shortcut(hotkey, cx),
                    None => {
                        self.status = Some((
                            "Press a shortcut with Ctrl, Alt, Shift, or Win.".into(),
                            true,
                        ));
                        cx.notify();
                    }
                },
            }
        } else if !key.modifiers.modified() {
            match key.key.as_str() {
                "enter" | "space"
                    if self.tab == Tab::Shortcuts && self.shortcut_focus.is_focused(window) =>
                {
                    self.begin_recording(window, cx);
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
        let mut settings = self.draft.clone();
        settings.multi_paste_separator = self.separator.read(cx).value().to_string();
        if settings.max_saved_copies_enabled {
            settings.max_saved_copies =
                whole_number(&self.maximum.read(cx).value(), "Maximum saved copies")?;
        }
        if settings.expire_after_enabled {
            settings.expire_after_days =
                whole_number(&self.expiration.read(cx).value(), "Expiration days")?;
        }
        settings.max_clip_size_bytes =
            whole_number(&self.clip_size.read(cx).value(), "Maximum clip size")?;
        ensure!(
            settings.hotkey.is_valid(),
            "Choose a modifier and a non-modifier key."
        );
        Ok(settings)
    }

    fn apply(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = false;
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
                    self.status = Some(("Settings saved.".into(), false));
                }
            }
            Err(error) => self.status = Some((format!("{error:#}"), true)),
        }
        cx.notify();
    }

    fn render_tab(
        &self,
        tab: Tab,
        id: &'static str,
        title: &'static str,
        cx: &Context<Self>,
    ) -> Button {
        let selected = self.tab == tab;
        dialog_button(id, title, cx)
            .bg(rgb(if selected { 0xffffff } else { 0xe8e8e8 }))
            .border_color(rgb(0xa0a0a0))
            .when(selected, |button| button.border_b_0())
            .on_click(cx.listener(move |view, _, _, cx| {
                view.tab = tab;
                view.recording = false;
                cx.notify();
            }))
    }

    fn render_general(&self, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                Checkbox::new("start-with-windows")
                    .small()
                    .label("Start Ditto on System Startup")
                    .checked(self.draft.start_with_windows)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.start_with_windows = *checked;
                        view.edited(cx);
                    })),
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
                            .label("Maximum Number of Saved Copies")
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
                            .label("Paste Entries Expire after")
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
                    .child("Days"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .w(px(236.))
                            .child("Multi-paste clip separator ([LF] = line feed)"),
                    )
                    .child(Input::new(&self.separator).small().w(px(116.))),
            )
            .child(
                Checkbox::new("multi-paste-reverse")
                    .small()
                    .label("Multi-paste in reverse order")
                    .checked(self.draft.multi_paste_reverse)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.multi_paste_reverse = *checked;
                        view.edited(cx);
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child("Theme:")
                    .child(Select::new(&self.themes).id("theme").small().w(px(166.)))
                    .child(
                        dialog_button("theme-folder", "Open Themes Folder", cx).on_click(
                            cx.listener(|view, _, _, cx| {
                                let result = std::fs::create_dir_all(&view.theme_directory)
                                    .and_then(|()| {
                                        std::process::Command::new("explorer.exe")
                                            .arg(&view.theme_directory)
                                            .spawn()
                                    });
                                view.status = Some(match result {
                                    Ok(_) => {
                                        ("Copy XML files here, then reopen Options.".into(), false)
                                    }
                                    Err(error) => {
                                        (format!("Could not open Themes folder: {error}"), true)
                                    }
                                });
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div().pt_2().child(
                    dialog_button("import-legacy", "Import Legacy Database...", cx)
                        .on_click(cx.listener(|view, _, window, _| (view.import_legacy)(window))),
                ),
            )
    }

    fn render_shortcuts(&self, window: &Window, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(116.)).child("Activate Ditto"))
            .child(
                div()
                    .id("record-hotkey")
                    .role(Role::Button)
                    .track_focus(&self.shortcut_focus)
                    .flex()
                    .items_center()
                    .w(px(154.))
                    .h(px(25.))
                    .px(px(6.))
                    .border_1()
                    .border_color(rgb(0xa0a0a0))
                    .focus(|style| style.border_color(rgb(0x0078d7)))
                    .bg(rgb(0xffffff))
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, window, cx| view.begin_recording(window, cx)))
                    .child(if self.is_recording(window) {
                        "Press a shortcut…".to_string()
                    } else {
                        self.draft.hotkey.to_string()
                    }),
            )
            .child(
                dialog_button("reset-hotkey", "Reset Default", cx).on_click(
                    cx.listener(|view, _, _, cx| view.set_shortcut(Hotkey::default(), cx)),
                ),
            )
    }

    fn render_database(&self, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .w(px(236.))
                            .child("Maximum clip size in bytes (0 for no limit)"),
                    )
                    .child(numeric_input(&self.clip_size, true)),
            )
            .child(
                Checkbox::new("automatic-backups")
                    .small()
                    .label("Back up the database automatically")
                    .checked(self.draft.automatic_backups)
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.draft.automatic_backups = *checked;
                        view.edited(cx);
                    })),
            )
            .child("Ditto keeps up to 50 daily copies in the Backups folder.")
            .child(
                div().flex().gap(px(8.)).children(
                    [
                        ("backup-database", "Backup Now...", DatabaseAction::Backup),
                        (
                            "compact-database",
                            "Compact Database",
                            DatabaseAction::Compact,
                        ),
                        ("repair-database", "Repair Database", DatabaseAction::Repair),
                    ]
                    .map(|(id, title, action)| {
                        dialog_button(id, title, cx).on_click(cx.listener(
                            move |view, _, window, _| (view.database_action)(action, window),
                        ))
                    }),
                ),
            )
            .child("Repair rebuilds indexes and checks database integrity.")
    }
}

impl Render for OptionsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .child(self.render_tab(Tab::General, "general", "General", cx))
                    .child(self.render_tab(Tab::Shortcuts, "shortcuts", "Keyboard Shortcuts", cx))
                    .child(self.render_tab(Tab::Database, "database", "Database", cx)),
            )
            .child(
                div()
                    .flex_1()
                    .border_1()
                    .border_color(rgb(0xa0a0a0))
                    .bg(rgb(0xffffff))
                    .p(px(12.))
                    .child(match self.tab {
                        Tab::General => self.render_general(cx),
                        Tab::Shortcuts => self.render_shortcuts(window, cx),
                        Tab::Database => self.render_database(cx),
                    }),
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
                        dialog_button("ok", "OK", cx).w(px(72.)).on_click(
                            cx.listener(|view, _, window, cx| view.apply(true, window, cx)),
                        ),
                    )
                    .child(
                        dialog_button("cancel", "Cancel", cx)
                            .w(px(72.))
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(dialog_button("apply", "Apply", cx).w(px(72.)).on_click(
                        cx.listener(|view, _, window, cx| view.apply(false, window, cx)),
                    )),
            )
    }
}

fn dialog_button(id: &'static str, title: &'static str, cx: &App) -> Button {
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

fn whole_number(text: &str, label: &str) -> Result<u32> {
    text.parse::<u32>()
        .with_context(|| format!("{label} must be a whole number from 0 to {}.", u32::MAX))
}

fn shortcut_from_key(key: &Keystroke) -> Option<Hotkey> {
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
    use super::{shortcut_from_key, whole_number};
    use gpui_kit::Keystroke;

    #[test]
    fn validates_history_limits() {
        assert_eq!(whole_number("500", "Maximum").unwrap(), 500);
        assert_eq!(whole_number("0", "Maximum").unwrap(), 0);
        for input in ["", "-1", "1.5", "4294967296"] {
            assert!(whole_number(input, "Maximum").is_err());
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
