use super::*;

impl QuickPaste {
    pub(super) fn handle_action_input(
        &mut self,
        input: ActionInput,
        cursor_position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let bindings = self.settings.borrow().quick_paste_bindings.clone();
        let description_open = self.description.is_some();
        let list_focused = self.list_focus.is_focused(window);
        let allow_delete = list_focused || self.input.read(cx).value().is_empty();
        let allow_copy = list_focused || self.input.read(cx).selected_range().is_empty();
        let now = Instant::now();
        let result = self.action_matcher.handle(&bindings, input, now, |action| {
            if action.is_description_only() {
                return description_open;
            }
            match action {
                QuickPasteAction::DeleteSelected => allow_delete,
                QuickPasteAction::CopySelection => allow_copy,
                _ => true,
            }
        });
        match result {
            MatchResult::None => false,
            MatchResult::Matched(action) => {
                self.chord_generation = self.chord_generation.wrapping_add(1);
                self.dispatch_quick_paste_action(action, cursor_position, window, cx)
            }
            MatchResult::Pending {
                timeout_ms,
                fallback,
            } => {
                self.chord_generation = self.chord_generation.wrapping_add(1);
                let generation = self.chord_generation;
                if fallback.is_some() {
                    let wait = Duration::from_millis(u64::from(timeout_ms));
                    cx.spawn_in(window, async move |view, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = view.update_in(cx, |view, window, cx| {
                            if view.chord_generation != generation {
                                return;
                            }
                            let bindings = view.settings.borrow().quick_paste_bindings.clone();
                            if let Some(action) = view
                                .action_matcher
                                .take_expired_fallback(&bindings, Instant::now())
                            {
                                view.dispatch_quick_paste_action(
                                    action,
                                    cursor_position,
                                    window,
                                    cx,
                                );
                            }
                        });
                    })
                    .detach();
                }
                true
            }
        }
    }

    pub(super) fn dispatch_quick_paste_action(
        &mut self,
        action: QuickPasteAction,
        cursor_position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.finish_search(cx);
        if let Some((index, plain_text)) = action.position_paste() {
            self.paste_position_in_app(index, plain_text, window, cx);
            return true;
        }
        if let Some(mode) = paste_mode_for_action(action) {
            self.transfer_selection(SelectionAction::Paste(mode), window, cx);
            return true;
        }
        match action {
            QuickPasteAction::ShowDescription => {
                let search = !self.input.read(cx).value().is_empty();
                if !(search
                    && self.with_description(cx, |view, window, cx| view.find(false, window, cx)))
                    && !self.close_description(cx)
                    && let Some(id) = self.selected_id()
                {
                    self.show_description(id, window, cx);
                }
            }
            QuickPasteAction::NextDescription => {
                if let Some(content) = self.next_description(false, cx) {
                    self.with_description(cx, |view, window, cx| view.replace(content, window, cx));
                }
            }
            QuickPasteAction::PrevDescription => {
                if let Some(content) = self.next_description(true, cx) {
                    self.with_description(cx, |view, window, cx| view.replace(content, window, cx));
                }
            }
            QuickPasteAction::ToggleDescriptionWordWrap => {
                self.with_description(cx, |view, window, cx| view.toggle_wrap(window, cx));
            }
            QuickPasteAction::ShowMenu => {
                let pos = cursor_position.unwrap_or_else(|| point(px(24.), px(30.)));
                self.open_context(self.selected_id(), pos, cx);
            }
            QuickPasteAction::NewGroup => self.edit_group(GroupEdit::Create, window, cx),
            QuickPasteAction::CloseWindow => {
                if let Some(group) = &self.current_group {
                    self.browse(group.parent_id, window, cx);
                } else {
                    self.dismiss(window, cx, true);
                }
            }
            QuickPasteAction::ForceCloseWindow => self.dismiss(window, cx, true),
            QuickPasteAction::ShowGroups => self.toggle_groups(cx),
            QuickPasteAction::NewClip => self.edit_clip(true, window, cx),
            QuickPasteAction::EditClip => self.edit_clip(false, window, cx),
            QuickPasteAction::CancelFilter => {
                self.remember_search(cx);
                self.starred_only = false;
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.refresh(true, cx);
            }
            QuickPasteAction::ToggleShowPersistent => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.always_on_top = !settings.quick_paste.always_on_top;
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::ShowInTaskbar => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.show_in_taskbar = !settings.quick_paste.show_in_taskbar;
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::DeleteSelected => self.request_delete_entries(window, cx),
            QuickPasteAction::ClipProperties => {
                if let Some(id) = self.selected_id() {
                    self.show_properties(id, false, cx);
                }
            }
            QuickPasteAction::MoveClipToGroup => {
                let ids = self.selected_clip_ids();
                if !ids.is_empty() {
                    self.show_groups(ids, cx);
                }
            }
            QuickPasteAction::SaveCurrentClipboard => {
                let _ = self.events.try_send(Event::SaveCurrent);
            }
            QuickPasteAction::CompareSelectedClips => self.compare_selected(cx),
            QuickPasteAction::SelectLeftSideCompare => self.select_left_compare(cx),
            QuickPasteAction::SelectRightSideAndDoCompare => self.compare_against_left(cx),
            QuickPasteAction::ExportToTextFile => self.export_selection(ClipExport::Text, window),
            QuickPasteAction::ExportToImageFile => self.export_selection(ClipExport::Image, window),
            QuickPasteAction::ImportClip => self.import_clips(window),
            QuickPasteAction::SetDragFileName => {
                self.edit_group(GroupEdit::DragFileName, window, cx)
            }
            QuickPasteAction::MoveClipUp => self.reorder_selection(ClipOrder::Up, cx),
            QuickPasteAction::MoveClipDown => self.reorder_selection(ClipOrder::Down, cx),
            QuickPasteAction::MoveClipTop => self.reorder_selection(ClipOrder::Top, cx),
            QuickPasteAction::MoveClipLast => self.reorder_selection(ClipOrder::Bottom, cx),
            QuickPasteAction::MakeTopSticky => self.change_selection_sticky(StickyOrder::Top, cx),
            QuickPasteAction::MakeLastSticky => {
                self.change_selection_sticky(StickyOrder::Bottom, cx)
            }
            QuickPasteAction::ReplaceTopStickyClip => {
                self.change_selection_sticky(StickyOrder::ReplaceTop, cx)
            }
            QuickPasteAction::RemoveSticky => self.change_selection_sticky(StickyOrder::Remove, cx),
            QuickPasteAction::GlobalHotKeys => {
                let entries = global_hotkey_inventory(
                    &self.settings.borrow(),
                    &self.history.borrow(),
                    &self.listener,
                    &self.language.borrow(),
                );
                let lang = self.language.borrow().clone();
                open_global_hotkeys_dialog(entries, lang, window, cx);
            }
            QuickPasteAction::ToggleClipboardConnection => {
                let _ = self.events.try_send(Event::ToggleCapture);
            }
            QuickPasteAction::MoveSelectionUp => {
                let cursor = self.selection.cursor;
                self.select(cursor.saturating_sub(1), false, false, cx);
            }
            QuickPasteAction::MoveSelectionDown => {
                let cursor = self.selection.cursor;
                if cursor + 1 >= self.rows.len() {
                    self.load_more(cx);
                }
                self.select(
                    (cursor + 1).min(self.rows.len().saturating_sub(1)),
                    false,
                    false,
                    cx,
                );
            }
            QuickPasteAction::TransparencyToggle => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.transparency_enabled =
                        !settings.quick_paste.transparency_enabled;
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::TransparencyIncrease => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.transparency_enabled = true;
                    settings.quick_paste.transparency_percent = settings
                        .quick_paste
                        .transparency_percent
                        .saturating_add(5)
                        .min(ditto_core::QuickPasteSettings::MAX_TRANSPARENCY);
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::TransparencyDecrease => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.quick_paste.transparency_enabled = true;
                    settings.quick_paste.transparency_percent =
                        settings.quick_paste.transparency_percent.saturating_sub(5);
                }
                self.save_quick_paste_settings(window, cx);
            }
            QuickPasteAction::FilterOnSelectedClip => self.filter_on_selected(window, cx),
            QuickPasteAction::ExportToQrCode => self.send_selection(SendTarget::QrCode, window, cx),
            QuickPasteAction::ExportToGoogleTranslate => {
                self.send_selection(SendTarget::Translate, window, cx)
            }
            QuickPasteAction::ExportToWebSearch => {
                self.send_selection(SendTarget::WebSearch, window, cx)
            }
            QuickPasteAction::EmailToBody => self.send_selection(SendTarget::Email, window, cx),
            QuickPasteAction::Gmail => self.send_selection(SendTarget::Gmail, window, cx),
            QuickPasteAction::DeleteClipData => self.show_delete_clip_data(window, cx),
            QuickPasteAction::ApplyLastSearch => self.apply_last_search(window, cx),
            QuickPasteAction::ToggleSearchMethod => self.toggle_search_method(cx),
            action if action.transparency_percent().is_some() => {
                let percent = action.transparency_percent().unwrap_or_default();
                self.set_transparency(percent, window, cx);
            }
            QuickPasteAction::CopySelection => {
                self.transfer_selection(SelectionAction::Copy, window, cx);
            }
            QuickPasteAction::RefreshList => self.refresh(false, cx),
            QuickPasteAction::DeleteAllNonUsedClips => {
                if let Some(owner) = native_window(window) {
                    let _ = self.events.try_send(Event::DatabaseMaintenance(
                        DatabaseAction::DeleteUnusedClips,
                        owner,
                    ));
                }
            }
            QuickPasteAction::ShowStarredClips => {
                self.starred_only = !self.starred_only;
                self.refresh(true, cx);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn key_down(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        if matches!(self.panel, Panel::Properties { .. }) {
            self.properties_key_down(key, window, cx);
            return;
        }
        if !key.modifiers.modified()
            && matches!(&self.panel, Panel::Groups { .. })
            && matches!(key.key.as_str(), "up" | "down" | "enter")
        {
            match key.key.as_str() {
                "up" => self.select_group(-1, cx),
                "down" => self.select_group(1, cx),
                "enter" => {
                    if let Panel::Groups {
                        cursor: Some(id), ..
                    } = self.panel
                    {
                        self.choose_group(id, window, cx);
                    }
                }
                _ => unreachable!(),
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !self.editing()
            && let Some(hotkey) = shortcut_from_key(key)
        {
            let destination = self.history.borrow().entry_for_local_shortcut(hotkey, true);
            if let Ok(Some(id)) = destination {
                self.move_selection_to_group(id, window, cx);
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            let clip = self.history.borrow().clip_for_local_shortcut(hotkey);
            if let Ok(Some(id)) = clip {
                let group = self.history.borrow().group(id);
                if matches!(group, Ok(Some(_))) {
                    self.browse(id, window, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                let result = paste_shortcut(
                    &self.history,
                    &self.listener,
                    self.target,
                    id,
                    PasteDestination::Window,
                    self.settings
                        .borrow()
                        .update_order_on_paste
                        .then_some(ROOT_GROUP_ID),
                    &self.language.borrow(),
                );
                match result {
                    Ok(()) => {
                        if !self.settings.borrow().quick_paste.always_on_top {
                            self.dismiss(window, cx, false);
                        }
                    }
                    Err(error) => {
                        let message = self.language.borrow().shortcut_action_error(&error);
                        self.show_error(message, cx);
                    }
                }
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
        }
        let editing = self.editing();
        let cursor = self.selection.cursor;
        if editing {
            match (
                key.modifiers.control,
                key.modifiers.alt,
                key.modifiers.shift,
                key.key.as_str(),
            ) {
                (false, false, false, "escape") => self.close_panel(window, cx),
                (false, false, false, "enter") => self.submit_name(window, cx),
                _ => return,
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !key.modifiers.modified()
            && key.key.as_str() == "f7"
            && !self.selected_clip_ids().is_empty()
        {
            self.edit_group(GroupEdit::CreateWithSelection, window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !key.modifiers.modified()
            && key.key.as_str() == "backspace"
            && self.list_focus.is_focused(window)
            && let Some(group) = self.current_group.as_ref()
        {
            self.browse(group.parent_id, window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        // Original Ditto's fixed HOMELIST action: Home in the list returns to
        // the top of History. Like Back Group (Backspace) it is not configurable.
        if !key.modifiers.modified()
            && key.key.as_str() == "home"
            && self.list_focus.is_focused(window)
        {
            self.browse(ROOT_GROUP_ID, window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if !key.modifiers.modified() && key.key.as_str() == "escape" {
            self.action_matcher.clear();
            if matches!(self.panel, Panel::Context { menu, .. } if menu != ContextMenu::Main) {
                if let Panel::Context { menu, .. } = &mut self.panel {
                    *menu = ContextMenu::Main;
                }
                cx.notify();
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            if !matches!(self.panel, Panel::Closed) {
                self.close_panel(window, cx);
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            if self.close_description(cx) {
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
        }
        if !key.modifiers.alt && !key.modifiers.platform {
            match (key.modifiers.control, key.modifiers.shift, key.key.as_str()) {
                (false, true, "f3") => {
                    let search = !self.input.read(cx).value().is_empty();
                    if search
                        && self.with_description(cx, |view, window, cx| view.find(true, window, cx))
                    {
                        cx.stop_propagation();
                        window.prevent_default();
                        return;
                    }
                }
                (true, false, "a")
                    if self.list_focus.is_focused(window)
                        || self.input.read(cx).value().is_empty() =>
                {
                    self.select_all(window, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, true, "up") => {
                    self.select(cursor.saturating_sub(1), false, true, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, true, "down") => {
                    if cursor + 1 >= self.rows.len() {
                        self.load_more(cx);
                    }
                    self.select(
                        (cursor + 1).min(self.rows.len().saturating_sub(1)),
                        false,
                        true,
                        cx,
                    );
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, true, "home") => {
                    self.select(0, false, true, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, true, "end") => {
                    self.finish_search(cx);
                    self.load_all(AfterLoad::ExtendToLast, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                (false, false, "menu") => {
                    self.open_context(self.selected_id(), point(px(24.), px(30.)), cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                _ => {}
            }
        }
        let typing_in_search = !self.list_focus.is_focused(window)
            && self.description.is_none()
            && !key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.platform
            && key.key.chars().count() == 1;
        if !typing_in_search
            && let Some(input) = action_input_from_key(key)
            && self.handle_action_input(input, None, window, cx)
        {
            cx.stop_propagation();
            window.prevent_default();
        }
    }
}
