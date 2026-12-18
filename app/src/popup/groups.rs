use super::*;

impl QuickPaste {
    pub(super) fn close_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.panel, Panel::Search) {
            self.error = None;
        }
        self.panel = Panel::Closed;
        window.focus(&self.input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn toggle_groups(&mut self, cx: &mut Context<Self>) {
        if matches!(&self.panel, Panel::Groups { moving, .. } if moving.is_empty()) {
            self.panel = Panel::Closed;
            cx.notify();
        } else {
            self.show_groups(Vec::new(), cx);
        }
    }

    pub(super) fn show_groups(&mut self, moving: Vec<i64>, cx: &mut Context<Self>) {
        let result = self.history.borrow().list_groups();
        match result {
            Ok(groups) => {
                let current = self.group_id();
                let targets = group_targets(&groups, self.group_root_available(&moving));
                let cursor = targets
                    .iter()
                    .copied()
                    .find(|&id| id == current)
                    .or_else(|| targets.first().copied());
                self.panel = Panel::Groups {
                    moving,
                    groups,
                    cursor,
                };
                self.error = None;
                cx.notify();
            }
            Err(error) => {
                let message = self.language.borrow().err_list_groups(&error);
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn group_root_available(&self, moving: &[i64]) -> bool {
        moving.is_empty()
            || self
                .rows
                .iter()
                .any(|row| moving.contains(&row.id) && row.parent_id != ROOT_GROUP_ID)
    }

    pub(super) fn select_group(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Panel::Groups {
            moving,
            groups,
            cursor,
        } = &self.panel
        else {
            return;
        };
        let selected = next_group(
            &group_targets(groups, self.group_root_available(moving)),
            *cursor,
            delta,
        );
        if let Panel::Groups { cursor, .. } = &mut self.panel {
            *cursor = selected;
        }
        cx.notify();
    }

    pub(super) fn order_scope(&self) -> i64 {
        if self.starred_only {
            ROOT_GROUP_ID
        } else {
            self.group_id()
        }
    }

    pub(super) fn toggle_last_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.settings.borrow().last_toggled_group;
        if let Some(group) = &self.current_group {
            let mut settings = self.settings.borrow_mut();
            settings.last_toggled_group = Some(group.id);
            let result = settings.save(&self.settings_path);
            drop(settings);
            self.browse(ROOT_GROUP_ID, window, cx);
            if let Err(error) = result {
                let message = self.language.borrow().err_save_last_group(&error);
                self.show_error(message, cx);
            }
        } else if let Some(id) = last {
            self.browse(id, window, cx);
        }
    }

    pub(super) fn choose_group(
        &mut self,
        target: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Panel::Groups { moving, .. } = &self.panel else {
            return;
        };
        if moving.is_empty() {
            self.browse(target, window, cx);
            return;
        }
        let ids = moving.clone();
        self.move_entries_to_group(&ids, target, window, cx);
    }

    pub(super) fn move_selection_to_group(
        &mut self,
        target: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self.selected_clip_ids();
        if !ids.is_empty() {
            self.move_entries_to_group(&ids, target, window, cx);
        }
    }

    pub(super) fn move_entries_to_group(
        &mut self,
        ids: &[i64],
        target: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self.history.borrow_mut().move_entries_to_group(ids, target);
        self.close_panel(window, cx);
        match result {
            Ok(true) => self.refresh(false, cx),
            Ok(false) => {
                let message = self.language.borrow().err_move_missing();
                self.show_error(message, cx);
            }
            Err(error) => {
                let message = self.language.borrow().err_move_clip(&error);
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn edit_group(
        &mut self,
        edit: GroupEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = match edit {
            GroupEdit::Create | GroupEdit::CreateWithSelection => String::new(),
            GroupEdit::DragFileName => self.current_drag_file_name().unwrap_or_default(),
            GroupEdit::Rename(id) => {
                let result = self.history.borrow().group(id);
                match result {
                    Ok(Some(group)) => group.name,
                    Ok(None) => {
                        let message = self.language.borrow().err_group_not_found();
                        return self.show_error(message, cx);
                    }
                    Err(error) => {
                        let message = self.language.borrow().err_open_group(&error);
                        return self.show_error(message, cx);
                    }
                }
            }
            GroupEdit::QuickPasteText(id) => {
                let result = self.history.borrow().clip_search_metadata(id);
                match result {
                    Ok(Some((_, text))) => text.unwrap_or_default(),
                    Ok(None) => {
                        let message = self.language.borrow().err_clip_not_found();
                        return self.show_error(message, cx);
                    }
                    Err(error) => {
                        let message = self.language.borrow().err_read_quick_paste_text(&error);
                        return self.show_error(message, cx);
                    }
                }
            }
        };
        let placeholder = {
            let lang = self.language.borrow();
            match edit {
                GroupEdit::QuickPasteText(_) => lang.quick_paste_text(),
                GroupEdit::DragFileName => lang.drag_file_name_placeholder(),
                _ => lang.group_name_placeholder(),
            }
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(name)
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.panel = Panel::Name { edit, input };
        self.error = None;
        cx.notify();
    }

    pub(super) fn submit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Panel::Name { edit, input } = &self.panel else {
            return;
        };
        let name = input.read(cx).value();
        let name = name.trim();
        if matches!(edit, GroupEdit::DragFileName) {
            let name = transfer::drag_file_name(name);
            self.drag_file_name = (!name.is_empty()).then(|| (name, Instant::now()));
            self.close_panel(window, cx);
            return;
        }
        if name.is_empty() && !matches!(edit, GroupEdit::QuickPasteText(_)) {
            let message = self.language.borrow().err_enter_group_name();
            self.show_error(message, cx);
            return;
        }
        let edit = *edit;
        if matches!(edit, GroupEdit::CreateWithSelection) {
            let result = self.history.borrow_mut().create_group_with_entries(
                name,
                self.group_id(),
                &self.selected_clip_ids(),
            );
            match result {
                Ok(id) => self.browse(id, window, cx),
                Err(error) => {
                    let message = self.language.borrow().err_save_group(&error);
                    self.show_error(message, cx);
                }
            }
            return;
        }
        let result = match edit {
            GroupEdit::Create => self
                .history
                .borrow_mut()
                .create_group(name, self.group_id())
                .map(|_| true),
            GroupEdit::CreateWithSelection | GroupEdit::DragFileName => unreachable!(),
            GroupEdit::Rename(id) => self.history.borrow_mut().rename_group(id, name),
            GroupEdit::QuickPasteText(id) => self
                .history
                .borrow()
                .set_quick_paste_text(id, name)
                .map(|_| true),
        };
        match result {
            Ok(true) => {
                if let GroupEdit::Rename(id) = edit
                    && let Some(group) = &mut self.current_group
                    && group.id == id
                {
                    group.name = name.into();
                }
                self.close_panel(window, cx);
                self.refresh(false, cx);
            }
            Ok(false) => {
                let message = self.language.borrow().err_group_not_found();
                self.show_error(message, cx);
            }
            Err(error) => {
                let message = {
                    let lang = self.language.borrow();
                    if matches!(edit, GroupEdit::QuickPasteText(_)) {
                        lang.err_save_quick_paste_text(&error)
                    } else {
                        lang.err_save_group(&error)
                    }
                };
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn delete_group(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.history.borrow_mut().delete_group(id);
        self.close_panel(window, cx);
        match result {
            Ok(true) => {
                let forgotten = {
                    let mut settings = self.settings.borrow_mut();
                    if settings.last_toggled_group == Some(id) {
                        settings.last_toggled_group = None;
                        settings.save(&self.settings_path)
                    } else {
                        Ok(())
                    }
                };
                let shortcuts = update_hotkeys(
                    &self.listener,
                    &self.history.borrow(),
                    &self.settings.borrow(),
                    &self.language.borrow(),
                );
                let current = self.history.borrow().group(self.group_id());
                match current {
                    Ok(None) if self.current_group.is_some() => {
                        self.browse(ROOT_GROUP_ID, window, cx)
                    }
                    Ok(group) => {
                        self.current_group = group;
                        self.refresh(false, cx);
                    }
                    Err(error) => {
                        let message = self.language.borrow().err_read_current_group(&error);
                        self.show_error(message, cx);
                    }
                }
                if let Err(error) = shortcuts {
                    let message = self.language.borrow().shortcut_action_error(&error);
                    self.show_error(message, cx);
                } else if let Err(error) = forgotten {
                    let message = self.language.borrow().err_save_last_group(&error);
                    self.show_error(message, cx);
                }
            }
            Ok(false) => {
                let message = self.language.borrow().err_group_not_found();
                self.show_error(message, cx);
            }
            Err(error) => {
                let message = self.language.borrow().err_delete_group(&error);
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn group_tree(
        &self,
        moving: &[i64],
        groups: &[Group],
        cursor: Option<i64>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        let root_available = self.group_root_available(moving);
        div()
            .id("group-tree")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom(px(33.))
            .flex()
            .flex_col()
            .bg(rgb(theme.group_bg))
            .text_color(rgb(theme.group_text))
            .border_1()
            .border_color(rgb(theme.border))
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(px(30.))
                    .flex_shrink_0()
                    .bg(rgb(theme.group_bg))
                    .border_b_1()
                    .border_color(rgb(theme.border))
                    .child(div().flex_1().font_weight(FontWeight::BOLD).child(
                        if !moving.is_empty() {
                            lang.move_to_group()
                        } else {
                            lang.groups()
                        },
                    ))
                    .when(moving.is_empty(), |header| {
                        header.child(button(theme, "tree-new", lang.new_group_button()).on_click(
                            cx.listener(|view, _, window, cx| {
                                view.edit_group(GroupEdit::Create, window, cx);
                            }),
                        ))
                    })
                    .child(
                        button(theme, "tree-close", "×").on_click(
                            cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                        ),
                    ),
            )
            .child(
                div()
                    .id("group-tree-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_1()
                    .when(root_available, |list| {
                        list.child(
                            button(theme, "tree-root", lang.no_group_root())
                                .w_full()
                                .justify_start()
                                .when(cursor == Some(ROOT_GROUP_ID), |row| {
                                    row.bg(rgb(theme.selected_bg))
                                        .text_color(rgb(theme.selected_text))
                                })
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.choose_group(ROOT_GROUP_ID, window, cx)
                                })),
                        )
                    })
                    .when(!root_available && groups.is_empty(), |list| {
                        list.child(div().p_2().child(lang.no_groups_yet()))
                    })
                    .children(tree_rows(groups).into_iter().map(|(group, depth)| {
                        let id = group.id;
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl(px((depth.min(8) * 10) as f32))
                            .when(cursor == Some(id), |row| {
                                row.bg(rgb(theme.selected_bg))
                                    .text_color(rgb(theme.selected_text))
                            })
                            .child(
                                button(theme, ("tree-group", id as u64), "")
                                    .flex_1()
                                    .min_w_0()
                                    .justify_start()
                                    .gap_1()
                                    .child(folder_icon())
                                    .child(div().min_w_0().truncate().child(group.name.clone()))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.choose_group(id, window, cx)
                                    })),
                            )
                            .when(moving.is_empty(), |row| {
                                row.child(
                                    button(theme, ("tree-rename", id as u64), lang.rename())
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.edit_group(GroupEdit::Rename(id), window, cx)
                                        })),
                                )
                                .child(
                                    button(theme, ("tree-delete", id as u64), lang.delete())
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.delete_group(id, window, cx)
                                        })),
                                )
                            })
                    })),
            )
    }

    pub(super) fn name_bar(
        &self,
        input: &Entity<InputState>,
        edit: GroupEdit,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        div()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .bg(rgb(theme.main_bg))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(input)
                        .w_full()
                        .h(px(25.))
                        .bg(rgb(theme.search_bg))
                        .text_color(rgb(theme.search_text))
                        .rounded_none()
                        .appearance(false),
                ),
            )
            .child(
                button(
                    theme,
                    "submit-group-name",
                    match edit {
                        GroupEdit::Create | GroupEdit::CreateWithSelection => lang.create(),
                        GroupEdit::Rename(_) => lang.rename(),
                        GroupEdit::QuickPasteText(_) => lang.editor_save(),
                        GroupEdit::DragFileName => lang.ok(),
                    },
                )
                .on_click(cx.listener(|view, _, window, cx| view.submit_name(window, cx))),
            )
            .child(
                button(theme, "cancel-group-name", lang.cancel())
                    .on_click(cx.listener(|view, _, window, cx| view.close_panel(window, cx))),
            )
    }
}
