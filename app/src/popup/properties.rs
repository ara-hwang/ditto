use super::*;

impl QuickPaste {
    pub(super) fn show_properties(&mut self, id: i64, move_to_group: bool, cx: &mut Context<Self>) {
        let result = self.history.borrow().entry_shortcut(id, move_to_group);
        match result {
            Ok(shortcut) => {
                self.panel = Panel::Properties {
                    id,
                    move_to_group,
                    hotkey: shortcut.map(|value| value.hotkey),
                    global: shortcut.is_some_and(|value| value.global),
                    recording: false,
                };
                self.error = None;
                cx.notify();
            }
            Err(error) => {
                let message = self.language.borrow().read_clip_shortcut_error(&error);
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn record_clip_shortcut(
        &mut self,
        key: Hotkey,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Panel::Properties {
            hotkey, recording, ..
        } = &mut self.panel
            && *recording
            && self.shortcut_focus.is_focused(window)
        {
            *hotkey = Some(key);
            *recording = false;
            self.error = None;
            cx.notify();
            return true;
        }
        false
    }

    pub(super) fn begin_clip_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Panel::Properties { recording, .. } = &mut self.panel {
            *recording = true;
            self.shortcut_focus.focus(window, cx);
            self.error = None;
            cx.notify();
        }
    }

    pub(super) fn properties_key_down(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Panel::Properties {
            hotkey, recording, ..
        } = &mut self.panel
        else {
            return;
        };
        if *recording && self.shortcut_focus.is_focused(window) {
            match (key.key.as_str(), key.modifiers.modified()) {
                ("escape", false) => *recording = false,
                ("tab", false) => {
                    *recording = false;
                    cx.notify();
                    return;
                }
                ("backspace" | "delete", false) => {
                    *hotkey = None;
                    *recording = false;
                }
                _ => {
                    if let Some(hotkey) = shortcut_from_key(key) {
                        self.record_clip_shortcut(hotkey, window, cx);
                    }
                }
            }
            cx.notify();
        } else {
            match (key.key.as_str(), key.modifiers.modified()) {
                ("escape", false) => self.close_panel(window, cx),
                ("enter" | "space", false) if self.shortcut_focus.is_focused(window) => {
                    self.begin_clip_shortcut(window, cx)
                }
                _ => return,
            }
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    pub(super) fn save_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Panel::Properties {
            id,
            move_to_group,
            hotkey,
            global,
            ..
        } = self.panel
        else {
            return;
        };
        let result = (|| {
            let lang = self.language.borrow();
            let mut history = self.history.borrow_mut();
            let mut previous = configured_hotkeys(&self.settings.borrow());
            add_entry_hotkeys(&history, &mut previous)?;
            let action = if move_to_group {
                ShortcutAction::MoveToGroup(id)
            } else {
                ShortcutAction::Clip(id)
            };
            let mut next = previous.clone();
            next.retain(|(_, previous)| *previous != action);
            if let Some(hotkey) = hotkey {
                anyhow::ensure!(
                    !next.iter().any(|&(key, _)| key == hotkey)
                        && history
                            .entry_for_local_shortcut(hotkey, move_to_group)?
                            .is_none_or(|other_id| other_id == id)
                        && history
                            .entry_for_local_shortcut(hotkey, !move_to_group)?
                            .is_none(),
                    "{}",
                    lang.shortcut_in_use(hotkey)
                );
                if global {
                    next.push((hotkey, action));
                }
            }
            self.listener.update_hotkeys(&next, &lang)?;
            let saved = history
                .set_entry_shortcut(
                    id,
                    hotkey.map(|hotkey| ClipShortcut { hotkey, global }),
                    move_to_group,
                )
                .map_err(anyhow::Error::from)
                .and_then(|saved| {
                    anyhow::ensure!(saved, "{}", lang.err_clip_not_found());
                    Ok(())
                });
            if saved.is_err() {
                self.listener.update_hotkeys(&previous, &lang)?;
            }
            saved
        })();
        match result {
            Ok(()) => self.close_panel(window, cx),
            Err(error) => self.show_error(format!("{error:#}"), cx),
        }
    }

    pub(super) fn edit_clip(&mut self, new: bool, window: &Window, cx: &mut Context<Self>) {
        let drafts = if new {
            Vec::new()
        } else {
            let result = {
                let history = self.history.borrow();
                self.rows
                    .iter()
                    .filter(|row| !row.is_group && self.selection.contains(row.id))
                    .map(|row| {
                        let mut formats = history.formats(row.id)?;
                        let text = formats.remove(&Format::UnicodeText);
                        let rtf = formats.remove(&Format::Rtf);
                        let html = formats.remove(&Format::Html);
                        Ok(
                            (text.is_some() || rtf.is_some() || html.is_some()).then(|| Draft {
                                id: Some(row.id),
                                label: row.preview.chars().take(30).collect(),
                                text: text.map_or_else(String::new, |text| {
                                    String::from_utf8_lossy(&text).into_owned()
                                }),
                                rtf,
                                html,
                            }),
                        )
                    })
                    .collect::<Result<Vec<_>>>()
            };
            match result {
                Ok(drafts) => {
                    let drafts: Vec<_> = drafts.into_iter().flatten().collect();
                    if drafts.is_empty() {
                        let message = self.language.borrow().no_editable_text();
                        self.show_error(message, cx);
                        return;
                    }
                    drafts
                }
                Err(error) => {
                    let message = self.language.borrow().open_selected_clips_error(&error);
                    self.show_error(message, cx);
                    return;
                }
            }
        };
        self.close_description(cx);
        self.save_window_bounds(window);
        let parent = window.window_handle();
        let task = ClipEditor::open(
            self.history.clone(),
            (self.database_generation.clone(), self.loaded_generation),
            self.listener.clone(),
            self.events.clone(),
            self.group_id(),
            self.palette.get(),
            self.language.clone(),
            drafts,
            cx,
        );
        cx.spawn(async move |view, cx| match task.await {
            Ok((handle, _)) => {
                let _ = parent.update(cx, |_, window, _| window.remove_window());
                if let Ok(Some(hwnd)) = handle.update(cx, |_, window, _| native_window(window)) {
                    win32::focus_window(hwnd);
                }
            }
            Err(error) => {
                let _ = view.update(cx, |view, cx| {
                    let message = view.language.borrow().open_clip_editor_error(&error);
                    view.show_error(message, cx)
                });
            }
        })
        .detach();
    }

    pub(super) fn properties_bar(
        &self,
        group: bool,
        move_to_group: bool,
        hotkey: Option<Hotkey>,
        global: bool,
        recording: bool,
        cx: &Context<Self>,
    ) -> Div {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .bg(rgb(theme.main_bg))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(div().font_weight(FontWeight::BOLD).child(if group {
                lang.group_properties()
            } else {
                lang.clip_properties()
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .gap_y_1()
                    .child(if move_to_group {
                        lang.move_to_group_shortcut()
                    } else if group {
                        lang.group_shortcut()
                    } else {
                        lang.clip_shortcut()
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .max_w_full()
                            .child(
                                shortcut_field(
                                    "clip-shortcut",
                                    &self.shortcut_focus,
                                    hotkey,
                                    recording,
                                    &lang,
                                )
                                .w_auto()
                                .min_w(px(106.))
                                .on_click(cx.listener(
                                    |view, _, window, cx| view.begin_clip_shortcut(window, cx),
                                )),
                            )
                            .child(
                                Checkbox::new("clip-shortcut-global")
                                    .small()
                                    .label(lang.global_clip_shortcut())
                                    .checked(global)
                                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                                        if let Panel::Properties {
                                            global, recording, ..
                                        } = &mut view.panel
                                        {
                                            *global = *checked;
                                            *recording = false;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
            )
            .child(div().text_size(px(12.)).child(lang.shortcut_hint()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button(theme, "save-properties", lang.ok()).on_click(
                        cx.listener(|view, _, window, cx| view.save_properties(window, cx)),
                    ))
                    .child(
                        button(theme, "cancel-properties", lang.cancel()).on_click(
                            cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                        ),
                    ),
            )
    }
}
