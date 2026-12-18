use super::*;

impl QuickPaste {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        state: &OptionsState,
        (target, events): (HWND, async_channel::Sender<Event>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = state.language.borrow().search_placeholder();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe_in(&input, window, |view, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                view.refresh(true, cx);
            }
        });
        let window_id = window.window_handle().window_id();
        let view = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() == window_id {
                let _ = view.update(cx, |view, cx| view.key_down(&event.keystroke, window, cx));
            }
        });
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() && !win32::foreground_target().is_invalid() {
                view.save_window_bounds(window);
                view.close_description(cx);
                if view.settings.borrow().quick_paste.hides_on_deactivate() {
                    view.dismiss(window, cx, false);
                }
            }
            cx.notify();
        });
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |view, cx| view.dismiss(window, cx, true))
                .is_err()
        });
        cx.on_release(|view, cx| {
            if let Some((handle, _)) = view.description.take() {
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
        })
        .detach();
        let mut view = Self {
            history: state.history.clone(),
            compare_left: state.compare_left.clone(),
            drag_start: None,
            drag_file_name: None,
            database_generation: state.database_generation.clone(),
            loaded_generation: state.database_generation.get(),
            listener: state.listener.clone(),
            palette: state.palette.clone(),
            language: state.language.clone(),
            target,
            events,
            input,
            rows: Vec::new(),
            selection: Selection::default(),
            all_loaded: false,
            list_focus: cx.focus_handle(),
            shortcut_focus: cx.focus_handle().tab_stop(true),
            settings: state.settings.clone(),
            settings_path: state.path.clone(),
            starred_only: false,
            scroll: ScrollHandle::new(),
            current_group: None,
            panel: Panel::Closed,
            description: None,
            opening_description: false,
            action_matcher: ActionMatcher::default(),
            chord_generation: 0,
            error: None,
            _input_events: subscription,
            _keys: keys,
            _activation: activation,
            protected_icon: Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../../../res/yellow_star_16_16.png").to_vec(),
            )),
        };
        view.refresh(true, cx);
        window.focus(&view.input.read(cx).focus_handle(cx), cx);
        view
    }

    pub(super) fn save_window_bounds(&self, window: &Window) {
        let Some(bounds) = native_window(window).and_then(win32::quick_paste_bounds) else {
            return;
        };
        let mut settings = self.settings.borrow_mut();
        if settings.quick_paste.bounds != Some(bounds) {
            settings.quick_paste.bounds = Some(bounds);
            if let Err(error) = settings.save(&self.settings_path) {
                eprintln!("Could not save Quick Paste window bounds: {error}");
            }
        }
    }

    pub(super) fn dismiss(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        restore_target: bool,
    ) {
        self.save_window_bounds(window);
        self.close_description(cx);
        if restore_target && !self.target.is_invalid() {
            win32::focus_window(self.target);
        }
        if self.settings.borrow().quick_paste.minimizes_on_close() {
            window.minimize_window();
        } else {
            window.remove_window();
        }
    }

    pub(super) fn sync_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (title, placeholder) = {
            let lang = self.language.borrow();
            (lang.quick_paste_title(), lang.search_placeholder())
        };
        window.set_window_title(&title);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
    }

    pub(super) fn refresh(&mut self, reset: bool, cx: &mut Context<Self>) {
        let database_changed = self.database_generation.get() != self.loaded_generation;
        if database_changed {
            self.loaded_generation = self.database_generation.get();
            self.close_description(cx);
            self.current_group = None;
            self.panel = Panel::Closed;
        }
        let reset = reset || database_changed;
        if reset {
            self.all_loaded = false;
        }
        let limit = if self.all_loaded {
            u32::MAX
        } else {
            MATCH_LIMIT
        };
        let previous = self.row_ids();
        let query = self.input.read(cx).value();
        match self.matching_rows(&query, limit) {
            Ok(rows) => {
                self.rows = rows.into_iter().map(HistoryRow::from).collect();
                self.error = None;
            }
            Err(error) => {
                self.rows.clear();
                self.error = Some(self.language.borrow().err_read_history(&error));
            }
        }
        self.selection.refresh(&previous, &self.row_ids(), reset);
        if reset {
            self.scroll.set_offset(point(px(0.), px(0.)));
        } else {
            self.scroll.scroll_to_item(self.selection.cursor);
        }
        cx.notify();
    }

    pub(super) fn matching_rows(&self, query: &str, limit: u32) -> Result<Vec<Clip>> {
        Ok(self.history.borrow().quick_paste_search(
            self.group_id(),
            query,
            self.settings.borrow().search,
            self.starred_only,
            limit,
        )?)
    }

    pub(super) fn literal_search(&self, cx: &App, description_only: bool) -> String {
        let query = self.input.read(cx).value();
        let (targets, query) = self.settings.borrow().search.targets(&query);
        if targets.mode == SearchMode::Contains
            && (targets.description || (!description_only && targets.full_text))
        {
            query.to_lowercase()
        } else {
            String::new()
        }
    }

    pub(super) fn change_search(&mut self, action: SearchAction, cx: &mut Context<Self>) {
        if matches!(action, SearchAction::Starred) {
            self.starred_only = !self.starred_only;
        } else {
            let mut settings = self.settings.borrow().clone();
            match action {
                SearchAction::Description => {
                    settings.search.description = !settings.search.description
                }
                SearchAction::FullText => settings.search.full_text = !settings.search.full_text,
                SearchAction::QuickPaste => {
                    settings.search.quick_paste = !settings.search.quick_paste
                }
                SearchAction::Mode(mode) => settings.search.mode = mode,
                SearchAction::Starred => unreachable!(),
            }
            if let Err(error) = settings.save(&self.settings_path) {
                let message = self.language.borrow().err_save_search_settings(&error);
                self.show_error(message, cx);
                return;
            }
            self.settings.replace(settings);
        }
        self.refresh(true, cx);
    }

    pub(super) fn save_quick_paste_settings(&mut self, window: &Window, cx: &mut Context<Self>) {
        let settings = self.settings.borrow().clone();
        if let Err(error) = settings.save(&self.settings_path) {
            eprintln!("Could not save Quick Paste settings: {error}");
        }
        if let Some(handle) = native_window(window) {
            win32::style_quick_paste(handle, settings.quick_paste);
        }
        cx.notify();
    }

    pub(super) fn paste_position_in_app(
        &mut self,
        index: usize,
        plain_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.rows.len() {
            return;
        }
        self.select(index, false, false, cx);
        let mode = if plain_text {
            PasteMode::Text(TextTransform::Plain)
        } else {
            PasteMode::Normal
        };
        self.transfer_selection(SelectionAction::Paste(mode), window, cx);
    }
}
