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
        let (search, search_replies) = match SearchWorker::start() {
            Ok((worker, replies)) => {
                let task = cx.spawn(async move |view, cx| {
                    while let Ok(reply) = replies.recv().await {
                        if view
                            .update(cx, |view, cx| view.search_finished(reply, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                (Some(worker), Some(task))
            }
            Err(error) => {
                crate::log_error!("Could not start the search thread: {error}");
                (None, None)
            }
        };
        let mut view = Self {
            history: state.history.clone(),
            compare_left: state.compare_left.clone(),
            last_search: state.last_search.clone(),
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
            has_more: false,
            search,
            search_generation: 0,
            pending: None,
            list_focus: cx.focus_handle(),
            shortcut_focus: cx.focus_handle().tab_stop(true),
            settings: state.settings.clone(),
            settings_path: state.path.clone(),
            starred_only: false,
            scroll: UniformListScrollHandle::new(),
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
            _search_replies: search_replies,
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
                crate::log_error!("Could not save Quick Paste window bounds: {error}");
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
        self.remember_search(cx);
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
        } else if reset {
            PAGE_SIZE
        } else {
            u32::try_from(self.rows.len())
                .unwrap_or(u32::MAX)
                .max(PAGE_SIZE)
        };
        self.load(0, limit, reset, AfterLoad::Nothing, cx);
    }

    /// Reads the next page when the list nears the end of the rows read so far.
    pub(super) fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.has_more && self.pending.is_none() {
            let offset = u32::try_from(self.rows.len()).unwrap_or(u32::MAX);
            self.load(offset, PAGE_SIZE, false, AfterLoad::Nothing, cx);
        }
    }

    /// Reads every remaining row, then does `after`.
    pub(super) fn load_all(&mut self, after: AfterLoad, cx: &mut Context<Self>) {
        if self.has_more {
            self.load(0, u32::MAX, false, after, cx);
        } else {
            self.after_load(after, cx);
            cx.notify();
        }
    }

    /// Reads rows `offset..offset + limit` of the current search. A search
    /// with text runs on the background thread; the plain list reads from
    /// the database straight away, since it only walks an index.
    pub(super) fn load(
        &mut self,
        offset: u32,
        limit: u32,
        reset: bool,
        after: AfterLoad,
        cx: &mut Context<Self>,
    ) {
        self.search_generation += 1;
        let query = self.input.read(cx).value().to_string();
        let (reset, after) = match self.pending.take() {
            // A newer request replaces one still running; keep what the
            // older one still had to do.
            Some(older) => (
                reset || older.reset,
                if after == AfterLoad::Nothing {
                    older.after
                } else {
                    after
                },
            ),
            None => (reset, after),
        };
        if !query.trim().is_empty()
            && let Some(request) = self.background_request(&query, offset, limit)
        {
            self.pending = Some(PendingSearch {
                request,
                reset,
                after,
            });
            return;
        }
        let result = self
            .matching_page(&query, offset, limit)
            .map_err(|error| error.to_string());
        self.apply_rows(offset, limit, result, reset, after, cx);
    }

    fn background_request(&self, query: &str, offset: u32, limit: u32) -> Option<SearchRequest> {
        let worker = self.search.as_ref()?;
        let database = PathBuf::from(self.history.borrow().database_file()?);
        let request = SearchRequest {
            generation: self.search_generation,
            database,
            database_generation: self.database_generation.get(),
            group_id: self.group_id(),
            query: query.to_owned(),
            options: self.settings.borrow().search,
            starred_only: self.starred_only,
            offset,
            limit,
        };
        worker.send(request.clone()).then_some(request)
    }

    /// Takes rows the background thread read, unless a newer search has
    /// replaced the one they answer.
    pub(super) fn search_finished(&mut self, reply: SearchReply, cx: &mut Context<Self>) {
        let Some(pending) = self
            .pending
            .take_if(|pending| pending.request == reply.request)
        else {
            return;
        };
        let SearchRequest { offset, limit, .. } = reply.request;
        self.apply_rows(
            offset,
            limit,
            reply.result,
            pending.reset,
            pending.after,
            cx,
        );
    }

    /// Finishes a search still running in the background right here, so an
    /// action such as paste acts on the rows the search box asks for, not
    /// on the rows from before the last keystroke.
    pub(super) fn finish_search(&mut self, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending.take() {
            self.search_generation += 1;
            let request = pending.request;
            let result = self
                .matching_page(&request.query, request.offset, request.limit)
                .map_err(|error| error.to_string());
            self.apply_rows(
                request.offset,
                request.limit,
                result,
                pending.reset,
                pending.after,
                cx,
            );
        }
    }

    fn apply_rows(
        &mut self,
        offset: u32,
        limit: u32,
        result: std::result::Result<Vec<Clip>, String>,
        reset: bool,
        after: AfterLoad,
        cx: &mut Context<Self>,
    ) {
        let previous = self.row_ids();
        match result {
            Ok(clips) => {
                self.has_more = limit != u32::MAX && clips.len() >= limit as usize;
                if limit == u32::MAX {
                    self.all_loaded = true;
                }
                let rows = clips.into_iter().map(HistoryRow::from);
                if offset == 0 {
                    self.rows = rows.collect();
                } else {
                    self.rows.truncate(offset as usize);
                    self.rows.extend(rows);
                }
                self.error = None;
            }
            Err(error) => {
                self.has_more = false;
                if offset == 0 {
                    self.rows.clear();
                }
                let language = self.language.borrow();
                self.error = Some(if after == AfterLoad::SelectAll {
                    language.err_select_history(&error)
                } else {
                    language.err_read_history(&error)
                });
            }
        }
        if offset == 0 {
            self.selection.refresh(&previous, &self.row_ids(), reset);
            if reset {
                self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            } else {
                self.scroll
                    .scroll_to_item(self.selection.cursor, ScrollStrategy::Nearest);
            }
        }
        if self.error.is_none() {
            self.after_load(after, cx);
        }
        cx.notify();
    }

    fn after_load(&mut self, after: AfterLoad, cx: &mut Context<Self>) {
        match after {
            AfterLoad::Nothing => {}
            AfterLoad::SelectAll => self.selection.select_all(self.row_ids()),
            AfterLoad::ExtendToLast => {
                let last = self.rows.len().saturating_sub(1);
                self.select(last, false, true, cx);
            }
        }
    }

    pub(super) fn matching_page(&self, query: &str, offset: u32, limit: u32) -> Result<Vec<Clip>> {
        Ok(self.history.borrow().quick_paste_search_page(
            self.group_id(),
            query,
            self.settings.borrow().search,
            self.starred_only,
            offset,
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

    /// Keeps the search box's text for Apply Last Search, as original Ditto
    /// does when the search box loses its text or the window closes.
    pub(super) fn remember_search(&self, cx: &App) {
        let query = self.input.read(cx).value();
        if !query.trim().is_empty() {
            self.last_search.replace(query.to_string());
        }
    }

    /// Puts `text` in the search box and searches for it.
    pub(super) fn set_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_value(text.to_owned(), window, cx);
            input.focus(window, cx);
        });
        self.refresh(true, cx);
    }

    /// Filter On Selected Clip: searches for the selected clip's text.
    pub(super) fn filter_on_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self
            .rows
            .get(self.selection.cursor)
            .filter(|row| self.selection.contains(row.id))
            .map(|row| {
                row.preview
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            })
            .filter(|text| !text.is_empty())
        else {
            return;
        };
        self.remember_search(cx);
        self.set_search(&text, window, cx);
    }

    pub(super) fn apply_last_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.last_search.borrow().clone();
        if !last.is_empty() {
            self.set_search(&last, window, cx);
        }
    }

    pub(super) fn toggle_search_method(&mut self, cx: &mut Context<Self>) {
        let mode = self.settings.borrow().search.mode.toggled();
        self.change_search(SearchAction::Mode(mode), cx);
    }

    /// Set Transparency N%: 0 turns transparency off, as in original Ditto.
    pub(super) fn set_transparency(
        &mut self,
        percent: u8,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        {
            let mut settings = self.settings.borrow_mut();
            settings.quick_paste.transparency_enabled = percent > 0;
            if percent > 0 {
                settings.quick_paste.transparency_percent = percent;
            }
        }
        self.save_quick_paste_settings(window, cx);
    }

    pub(super) fn save_quick_paste_settings(&mut self, window: &Window, cx: &mut Context<Self>) {
        let settings = self.settings.borrow().clone();
        if let Err(error) = settings.save(&self.settings_path) {
            crate::log_error!("Could not save Quick Paste settings: {error}");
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
