use super::*;

pub(super) fn update_hotkeys(
    listener: &Listener,
    history: &History,
    settings: &Settings,
    lang: &Language,
) -> Result<()> {
    let mut keys = configured_hotkeys(settings);
    for (key, _) in &keys {
        anyhow::ensure!(
            history.clip_for_local_shortcut(*key)?.is_none()
                && history.entry_for_local_shortcut(*key, true)?.is_none(),
            "{}",
            lang.shortcut_in_use(*key)
        );
    }
    add_entry_hotkeys(history, &mut keys)?;
    listener.update_hotkeys(&keys, lang)
}

pub(super) fn add_entry_hotkeys(
    history: &History,
    keys: &mut Vec<(Hotkey, ShortcutAction)>,
) -> Result<()> {
    keys.extend(
        history
            .clip_shortcuts(true)?
            .into_iter()
            .map(|(id, key)| (key, ShortcutAction::Clip(id))),
    );
    keys.extend(
        history
            .entry_shortcuts(true, true)?
            .into_iter()
            .map(|(id, key)| (key, ShortcutAction::MoveToGroup(id))),
    );
    Ok(())
}

pub(super) fn prune_history(history: &mut History, settings: &Settings) -> Result<usize> {
    Ok(history.prune(
        settings
            .max_saved_copies_enabled
            .then_some(settings.max_saved_copies),
        settings
            .expire_after_enabled
            .then_some(settings.expire_after_days),
    )?)
}

pub(super) fn configured_hotkeys(settings: &Settings) -> Vec<(ditto_core::Hotkey, ShortcutAction)> {
    let mut keys = vec![(settings.hotkey, ShortcutAction::Show)];
    for key in settings.activate_hotkeys.into_iter().flatten() {
        keys.push((key, ShortcutAction::Show));
    }
    if let Some(key) = settings.text_only_paste_hotkey {
        keys.push((key, ShortcutAction::TextOnlyPaste));
    }
    keys.extend(
        [
            (settings.capture.save_current, ShortcutAction::SaveCurrent),
            (settings.capture.copy_and_save, ShortcutAction::CopyAndSave),
        ]
        .into_iter()
        .filter_map(|(key, action)| key.map(|key| (key, action))),
    );
    keys.extend(
        settings
            .position_hotkeys
            .iter()
            .enumerate()
            .filter_map(|(index, key)| key.map(|key| (key, ShortcutAction::Position(index)))),
    );
    for (slot, buffer) in settings.copy_buffers.iter().enumerate() {
        for (key, action) in [
            (buffer.copy, ShortcutAction::Copy(slot)),
            (buffer.paste, ShortcutAction::Paste(slot)),
            (buffer.cut, ShortcutAction::Cut(slot)),
        ] {
            if let Some(key) = key {
                keys.push((key, action));
            }
        }
    }
    keys
}

pub(super) fn global_hotkey_inventory(
    settings: &Settings,
    history: &History,
    listener: &Listener,
    lang: &Language,
) -> Vec<GlobalHotkeyEntry> {
    let registered = listener.registered_hotkeys();
    let is_registered = |hotkey: Hotkey, action: ShortcutAction| {
        registered
            .iter()
            .any(|&(reg_key, reg_action)| reg_key == hotkey && reg_action == action)
    };
    let mut entries = Vec::new();
    entries.push(GlobalHotkeyEntry {
        description: lang.activate_ditto(),
        hotkey: settings.hotkey,
        registered: is_registered(settings.hotkey, ShortcutAction::Show),
    });
    for (index, key) in settings.activate_hotkeys.into_iter().enumerate() {
        if let Some(hotkey) = key {
            entries.push(GlobalHotkeyEntry {
                description: lang.activate_ditto_extra(index),
                hotkey,
                registered: is_registered(hotkey, ShortcutAction::Show),
            });
        }
    }
    if let Some(hotkey) = settings.text_only_paste_hotkey {
        entries.push(GlobalHotkeyEntry {
            description: lang.text_only_paste(),
            hotkey,
            registered: is_registered(hotkey, ShortcutAction::TextOnlyPaste),
        });
    }
    if let Some(hotkey) = settings.capture.save_current {
        entries.push(GlobalHotkeyEntry {
            description: lang.save_current_clipboard(),
            hotkey,
            registered: is_registered(hotkey, ShortcutAction::SaveCurrent),
        });
    }
    if let Some(hotkey) = settings.capture.copy_and_save {
        entries.push(GlobalHotkeyEntry {
            description: lang.copy_and_save_clipboard(),
            hotkey,
            registered: is_registered(hotkey, ShortcutAction::CopyAndSave),
        });
    }
    for (index, key) in settings.position_hotkeys.into_iter().enumerate() {
        if let Some(hotkey) = key {
            entries.push(GlobalHotkeyEntry {
                description: format!("{} {}", lang.paste_position(), index + 1),
                hotkey,
                registered: is_registered(hotkey, ShortcutAction::Position(index)),
            });
        }
    }
    for (slot, buffer) in settings.copy_buffers.iter().enumerate() {
        for (key, op_label, action) in [
            (
                buffer.copy,
                lang.copy_buffer_copy(),
                ShortcutAction::Copy(slot),
            ),
            (
                buffer.paste,
                lang.copy_buffer_paste(),
                ShortcutAction::Paste(slot),
            ),
            (
                buffer.cut,
                lang.copy_buffer_cut(),
                ShortcutAction::Cut(slot),
            ),
        ] {
            if let Some(hotkey) = key {
                entries.push(GlobalHotkeyEntry {
                    description: format!("{} - {op_label}", lang.copy_buffer_title(slot + 1)),
                    hotkey,
                    registered: is_registered(hotkey, action),
                });
            }
        }
    }
    if let Ok(clip_shortcuts) = history.clip_shortcuts(true) {
        let prefix = lang.global_hotkeys_clip_prefix();
        for (id, hotkey) in clip_shortcuts {
            let clip_name = history
                .formats(id)
                .ok()
                .filter(|formats| !formats.is_empty())
                .map(|formats| preview::description(&formats))
                .unwrap_or_else(|| format!("#{id}"));
            entries.push(GlobalHotkeyEntry {
                description: format!("{prefix}{clip_name}"),
                hotkey,
                registered: is_registered(hotkey, ShortcutAction::Clip(id)),
            });
        }
    }
    entries
}

pub(super) fn paste_shortcut(
    history: &Rc<RefCell<History>>,
    listener: &Listener,
    target: HWND,
    id: i64,
    destination: PasteDestination,
    order_scope: Option<i64>,
    lang: &Language,
) -> Result<()> {
    let formats = history.borrow().formats(id)?;
    if !formats.is_empty() {
        match destination {
            PasteDestination::Buffer => listener.paste_buffer(target, &formats, lang)?,
            PasteDestination::Window => listener.paste(target, &formats, lang)?,
            PasteDestination::Clipboard => listener.copy_clip(&formats)?,
        }
        let updated = if let Some(group) = order_scope {
            history
                .borrow_mut()
                .bump_pasted_clips_in_group(&[id], group)
        } else {
            history.borrow_mut().record_paste(&[id])
        };
        crate::stats::record_paste();
        if let Err(error) = updated {
            crate::log_error!("Could not update pasted clip: {error}");
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PasteDestination {
    Window,
    Clipboard,
    Buffer,
}

impl PasteDestination {
    pub(super) fn for_send_paste(send_paste: bool) -> Self {
        if send_paste {
            Self::Window
        } else {
            Self::Clipboard
        }
    }
}

pub(super) fn dispatch_shortcut(
    state: &OptionsState,
    target: HWND,
    group: i64,
    action: ShortcutAction,
) -> Result<()> {
    let lang = state.language.borrow();
    let settings = state.settings.borrow();
    let (clip, destination, order_scope) = match action {
        ShortcutAction::Show => return Ok(()),
        ShortcutAction::TextOnlyPaste => {
            if target.is_invalid() {
                return Ok(());
            }
            return state
                .listener
                .paste_current_clipboard_plain_text(target, &lang);
        }
        ShortcutAction::SaveCurrent => {
            state.listener.save_current();
            return Ok(());
        }
        ShortcutAction::CopyAndSave => {
            if target.is_invalid() {
                return Ok(());
            }
            return state.listener.copy_and_save(target, &lang);
        }
        ShortcutAction::MoveToGroup(id) => {
            if target.is_invalid() || state.history.borrow().group(id)?.is_none() {
                return Ok(());
            }
            return state.listener.copy_and_save_to_group(
                target,
                Some(GroupCaptureTarget {
                    id,
                    database_generation: state.database_generation.get(),
                }),
                &lang,
            );
        }
        ShortcutAction::Copy(slot) | ShortcutAction::Cut(slot) => {
            if target.is_invalid() {
                return Ok(());
            }
            return state.listener.capture_buffer(
                target,
                slot,
                action == ShortcutAction::Cut(slot),
                &lang,
            );
        }
        ShortcutAction::Position(index) => {
            let group = if settings.position_hotkeys_use_current_group {
                group
            } else {
                ROOT_GROUP_ID
            };
            (
                state.history.borrow().clip_at_position(group, index)?,
                PasteDestination::for_send_paste(settings.send_paste_on_position_hotkeys),
                (settings.move_position_clip_to_top && settings.update_order_on_paste)
                    .then_some(group),
            )
        }
        ShortcutAction::Clip(id) => (
            Some(id),
            PasteDestination::Window,
            settings.update_order_on_paste.then_some(ROOT_GROUP_ID),
        ),
        ShortcutAction::Paste(slot) => (
            state.history.borrow().buffer_clip(slot)?,
            PasteDestination::Buffer,
            None,
        ),
    };
    if let Some(id) = clip
        && (destination == PasteDestination::Clipboard || !target.is_invalid())
    {
        paste_shortcut(
            &state.history,
            &state.listener,
            target,
            id,
            destination,
            order_scope,
            &lang,
        )?;
    }
    Ok(())
}
