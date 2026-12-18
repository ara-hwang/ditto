use super::*;

impl QuickPaste {
    pub(super) fn editing(&self) -> bool {
        matches!(self.panel, Panel::Name { .. } | Panel::Properties { .. })
    }

    pub(super) fn row_ids(&self) -> Vec<i64> {
        self.rows.iter().map(|row| row.id).collect()
    }

    pub(super) fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value();
        let result = self.matching_rows(&query, u32::MAX);
        match result {
            Ok(rows) => {
                self.all_loaded = true;
                self.rows = rows.into_iter().map(HistoryRow::from).collect();
                self.selection.select_all(self.row_ids());
                window.focus(&self.list_focus, cx);
                cx.notify();
            }
            Err(error) => {
                let message = self.language.borrow().err_select_history(&error);
                self.show_error(message, cx);
            }
        }
    }

    pub(super) fn select(
        &mut self,
        index: usize,
        control: bool,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        self.selection
            .update(&self.row_ids(), index, control, shift);
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    pub(super) fn selected_id(&self) -> Option<i64> {
        self.rows
            .get(self.selection.cursor)
            .filter(|row| self.selection.contains(row.id))
            .map(|row| row.id)
    }

    pub(super) fn selected_clip_ids(&self) -> Vec<i64> {
        self.rows
            .iter()
            .filter(|row| !row.is_group && self.selection.contains(row.id))
            .map(|row| row.id)
            .collect()
    }

    pub(super) fn group_id(&self) -> i64 {
        self.current_group
            .as_ref()
            .map_or(ROOT_GROUP_ID, |group| group.id)
    }

    pub(super) fn transfer_selection(
        &mut self,
        action: SelectionAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mode, destination, move_to_top) = action.behavior(&self.settings.borrow());
        let mut selected = self
            .rows
            .iter()
            .filter(|row| self.selection.contains(row.id));
        if let Some(row) = selected.next()
            && row.is_group
            && selected.next().is_none()
        {
            if matches!(action, SelectionAction::Paste(PasteMode::Normal)) {
                self.browse(row.id, window, cx);
            }
            return;
        }
        let ids = self.selected_clip_ids();
        if ids.is_empty() {
            return;
        }
        let result = (|| -> Result<_> {
            let clips = {
                let history = self.history.borrow();
                ids.iter()
                    .map(|&id| history.formats(id))
                    .collect::<Result<Vec<_>, _>>()
                    .context("Could not read the selected clips")?
            };
            let formats = paste::prepare(clips, mode, &self.settings.borrow())?;
            anyhow::ensure!(
                !formats.is_empty(),
                "{}",
                self.language.borrow().err_no_data_for_paste_mode()
            );
            if destination == PasteDestination::Clipboard {
                self.listener.copy_clip(&formats)?;
                if !self.target.is_invalid() {
                    win32::focus_window(self.target);
                }
            } else {
                self.listener
                    .paste(self.target, &formats, &self.language.borrow())?;
            }
            Ok(formats)
        })();
        match result {
            Ok(formats) => {
                let mut history = self.history.borrow_mut();
                let updated = if move_to_top {
                    history.bump_pasted_clips_in_group(
                        &ids,
                        if self.starred_only {
                            ROOT_GROUP_ID
                        } else {
                            self.group_id()
                        },
                    )
                } else {
                    history.record_paste(&ids)
                };
                crate::stats::record_paste();
                if let Err(error) = updated {
                    eprintln!("Could not update pasted clips: {error}");
                }
                let settings = self.settings.borrow();
                if ids.len() > 1 && settings.save_multi_paste && settings.allows_clip(&formats) {
                    let description = preview::description(&formats);
                    let thumbnail = preview::thumbnail(&formats);
                    if let Err(error) =
                        history.save_combined_clip(&formats, &description, thumbnail.as_deref())
                    {
                        eprintln!("Could not save clipboard history: {error}");
                    }
                    if let Err(error) = prune_history(&mut history, &settings) {
                        eprintln!("Could not prune clipboard history: {error}");
                    }
                }
                let always_on_top = settings.quick_paste.always_on_top;
                drop(settings);
                drop(history);
                if always_on_top {
                    self.refresh(false, cx);
                } else {
                    self.dismiss(window, cx, false);
                }
            }
            Err(error) => self.show_error(format!("{error:#}"), cx),
        }
    }

    pub(super) fn show_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.error = Some(message.into());
        cx.notify();
    }
}
