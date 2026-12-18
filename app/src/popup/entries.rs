use super::*;

impl QuickPaste {
    pub(super) fn request_delete_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        self.close_panel(window, cx);
        window.focus(&self.list_focus, cx);
        if !self.settings.borrow().prompt_when_deleting_clips {
            self.change_entries(&ids, EntryChange::Delete, cx);
            return;
        }

        let lang = self.language.borrow().clone();
        let view = cx.weak_entity();
        let ids: Rc<[i64]> = ids.into();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let ids = ids.clone();
            alert
                .confirm()
                .centered()
                .width(px(268.))
                .title(lang.delete_selected_clips_prompt())
                .ok_text(lang.ok())
                .cancel_text(lang.cancel())
                .on_ok(move |_, _, cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.change_entries(&ids, EntryChange::Delete, cx);
                    });
                    true
                })
        });
    }

    pub(super) fn change_entries(
        &mut self,
        ids: &[i64],
        action: EntryChange,
        cx: &mut Context<Self>,
    ) {
        let result = {
            let mut history = self.history.borrow_mut();
            match action {
                EntryChange::Delete => history.delete_clips(ids),
                EntryChange::RetentionProtection(protected) => {
                    history.set_retention_protection(ids, protected)
                }
                EntryChange::RemoveHotKey => history.remove_clip_shortcuts(ids),
                EntryChange::RemoveQuickPaste => history.remove_quick_paste_text(ids),
            }
        };
        match result {
            Ok(_) => {
                self.refresh(false, cx);
                if matches!(action, EntryChange::Delete | EntryChange::RemoveHotKey) {
                    let result = update_hotkeys(
                        &self.listener,
                        &self.history.borrow(),
                        &self.settings.borrow(),
                        &self.language.borrow(),
                    );
                    if let Err(error) = result {
                        let message = self.language.borrow().shortcut_action_error(&error);
                        self.show_error(message, cx);
                    }
                }
            }
            Err(error) => {
                let message = self.language.borrow().err_change_clip_entries(&error);
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn menu_action(
        &mut self,
        action: MenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_search(cx);
        if let MenuAction::Context(next) = action {
            if let Panel::Context { menu, .. } = &mut self.panel {
                *menu = next;
                cx.notify();
            }
            return;
        }
        if !matches!(action, MenuAction::Delete(_) | MenuAction::DeleteEntries) {
            self.close_panel(window, cx);
        }
        match action {
            MenuAction::Activate(id) => self.browse(id, window, cx),
            MenuAction::Paste(mode) => {
                self.transfer_selection(SelectionAction::Paste(mode), window, cx)
            }
            MenuAction::CopySelection => self.transfer_selection(SelectionAction::Copy, window, cx),
            MenuAction::Context(_) => unreachable!(),
            MenuAction::Order(order) => self.reorder_selection(order, cx),
            MenuAction::Sticky(order) => self.change_selection_sticky(order, cx),
            MenuAction::Star(id) => {
                let result = self.history.borrow().toggle_starred(id);
                match result {
                    Ok(()) => self.refresh(false, cx),
                    Err(error) => {
                        let message = self.language.borrow().err_change_starred(&error);
                        self.show_error(message, cx)
                    }
                }
            }
            MenuAction::Move => {
                let ids = self.selected_clip_ids();
                if !ids.is_empty() {
                    self.show_groups(ids, cx);
                }
            }
            MenuAction::ShowGroups => self.toggle_groups(cx),
            MenuAction::ToggleLastGroup => self.toggle_last_group(window, cx),
            MenuAction::Edit(edit) => self.edit_group(edit, window, cx),
            MenuAction::Delete(id) => self.delete_group(id, window, cx),
            MenuAction::DeleteEntries => self.request_delete_entries(window, cx),
            MenuAction::ChangeEntries(action) => {
                self.change_entries(&self.selected_clip_ids(), action, cx);
            }
            MenuAction::NewClip => self.edit_clip(true, window, cx),
            MenuAction::EditClip => self.edit_clip(false, window, cx),
            MenuAction::Properties(id, move_to_group) => {
                self.show_properties(id, move_to_group, cx)
            }
            MenuAction::Description(id) => self.show_description(id, window, cx),
            MenuAction::ToggleCapture => {
                let _ = self.events.try_send(Event::ToggleCapture);
            }
            MenuAction::SaveCurrent => {
                let _ = self.events.try_send(Event::SaveCurrent);
            }
            MenuAction::SelectLeftCompare => self.select_left_compare(cx),
            MenuAction::CompareAgainstLeft => self.compare_against_left(cx),
            MenuAction::CompareSelected => self.compare_selected(cx),
            MenuAction::ImportClips => self.import_clips(window),
            MenuAction::Export(kind) => self.export_selection(kind, window),
            MenuAction::SetDragFileName => self.edit_group(GroupEdit::DragFileName, window, cx),
            MenuAction::FilterOnSelected => self.filter_on_selected(window, cx),
            MenuAction::Send(target) => self.send_selection(target, window, cx),
            MenuAction::DeleteClipData => self.show_delete_clip_data(window, cx),
            MenuAction::Options => {
                let _ = self.events.try_send(Event::OpenOptions);
            }
            MenuAction::Quit => {
                let _ = self.events.try_send(Event::Quit);
            }
        }
    }

    pub(super) fn select_left_compare(&mut self, cx: &mut Context<Self>) {
        if let Some(&id) = self.selected_clip_ids().first() {
            self.compare_left.set(Some(id));
        } else {
            let message = self.language.borrow().compare_needs_two_clips();
            self.show_error(message, cx);
        }
    }

    pub(super) fn compare_against_left(&mut self, cx: &mut Context<Self>) {
        let right = self.selected_clip_ids().first().copied();
        match (self.compare_left.get(), right) {
            (Some(left), Some(right)) => self.compare(left, right, cx),
            (None, _) => {
                let message = self.language.borrow().compare_needs_left();
                self.show_error(message, cx);
            }
            (Some(_), None) => {
                let message = self.language.borrow().compare_needs_two_clips();
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn compare_selected(&mut self, cx: &mut Context<Self>) {
        let ids = self.selected_clip_ids();
        if let [left, right, ..] = ids[..] {
            self.compare(left, right, cx);
        } else {
            let message = self.language.borrow().compare_needs_two_clips();
            self.show_error(message, cx);
        }
    }

    pub(super) fn compare(&mut self, left: i64, right: i64, cx: &mut Context<Self>) {
        let diff_app = self.settings.borrow().diff_app.clone();
        let result = clip_transfer::compare_clips(&self.history.borrow(), left, right, &diff_app);
        let lang = self.language.borrow();
        let message = match result {
            Ok(()) => return,
            Err(CompareError::NoText) => lang.compare_needs_text(),
            Err(CompareError::NoApp) => lang.compare_no_app(),
            Err(CompareError::Failed(error)) => lang.err_compare(&format!("{error:#}")),
        };
        drop(lang);
        self.show_error(message, cx);
    }

    /// The name set with Set Drag File Name; original Ditto uses it for two
    /// minutes.
    pub(super) fn current_drag_file_name(&self) -> Option<String> {
        self.drag_file_name
            .as_ref()
            .filter(|(_, set)| set.elapsed() < DRAG_FILE_NAME_LIFETIME)
            .map(|(name, _)| name.clone())
    }

    pub(super) fn drag_moved(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((index, id, start)) = self.drag_start else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) || self.editing() {
            self.drag_start = None;
            return;
        }
        let distance = event.position - start;
        if distance.x.abs() < DRAG_THRESHOLD && distance.y.abs() < DRAG_THRESHOLD {
            return;
        }
        self.drag_start = None;
        if !self.selection.contains(id) {
            self.select(index, false, false, cx);
        }
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        if let Some(owner) = native_window(window) {
            let _ = self.events.try_send(Event::DragClips(DragClips {
                window: owner,
                ids,
                files_only: event.modifiers.control,
                file_name: self.current_drag_file_name(),
            }));
        }
    }

    /// Marks dropped clips as pasted, as original Ditto does, and brings the
    /// window back or closes it if the drag hid it.
    pub(super) fn finish_drag(
        &mut self,
        ids: &[i64],
        outcome: DragOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if outcome.dropped {
            let move_to_top = self.settings.borrow().update_order_on_paste;
            let scope = if self.starred_only {
                ROOT_GROUP_ID
            } else {
                self.group_id()
            };
            let result = if move_to_top {
                self.history
                    .borrow_mut()
                    .bump_pasted_clips_in_group(ids, scope)
            } else {
                self.history.borrow_mut().record_paste(ids)
            };
            crate::stats::record_paste();
            if let Err(error) = result {
                crate::log_error!("Could not update dragged clips: {error}");
            }
        }
        if outcome.hidden && !self.settings.borrow().quick_paste.always_on_top {
            self.dismiss(window, cx, false);
            return;
        }
        if outcome.hidden
            && let Some(hwnd) = native_window(window)
        {
            win32::show_quick_paste(hwnd, None);
        }
        self.refresh(false, cx);
    }

    pub(super) fn import_clips(&self, window: &Window) {
        if let Some(owner) = native_window(window) {
            let _ = self.events.try_send(Event::ImportClips(owner));
        }
    }

    pub(super) fn export_selection(&self, kind: ClipExport, window: &Window) {
        let ids = self.selected_clip_ids();
        if !ids.is_empty()
            && let Some(owner) = native_window(window)
        {
            let _ = self.events.try_send(Event::ExportClips(owner, ids, kind));
        }
    }

    pub(super) fn reorder_selection(&mut self, order: ClipOrder, cx: &mut Context<Self>) {
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        let result = self
            .history
            .borrow_mut()
            .reorder_clips(&ids, self.order_scope(), order);
        self.change_order(result, cx);
    }

    pub(super) fn change_selection_sticky(&mut self, order: StickyOrder, cx: &mut Context<Self>) {
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        let result = self
            .history
            .borrow_mut()
            .change_sticky(&ids, self.order_scope(), order);
        match result {
            Ok(_) => self.refresh(false, cx),
            Err(error) => {
                let message = self.language.borrow().err_toggle_sticky(&error);
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn change_order(
        &mut self,
        result: Result<(), impl std::fmt::Display>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => self.refresh(false, cx),
            Err(error) => {
                let message = self.language.borrow().err_change_clip_entries(&error);
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn open_context(
        &mut self,
        id: Option<i64>,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.panel = Panel::Context {
            id,
            position,
            menu: ContextMenu::Main,
        };
        cx.notify();
    }
}
