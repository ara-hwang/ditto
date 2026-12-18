use super::*;

impl QuickPaste {
    pub(super) fn description_content(
        &mut self,
        id: i64,
        cx: &mut Context<Self>,
    ) -> Option<preview::FullContent> {
        let row = self.rows.iter().find(|row| row.id == id && !row.is_group)?;
        let result = self
            .history
            .borrow()
            .formats(id)
            .map(|formats| preview::full_content(&formats, &row.preview));
        match result {
            Ok(content) => Some(content),
            Err(error) => {
                let message = self.language.borrow().read_clip_description_error(&error);
                self.show_error(message, cx);
                None
            }
        }
    }

    pub(super) fn show_description(&mut self, id: i64, window: &Window, cx: &mut Context<Self>) {
        if self.opening_description {
            return;
        }
        let Some(content) = self.description_content(id, cx) else {
            return;
        };
        self.close_description(cx);
        let parent = window.window_handle();
        let view = cx.weak_entity();
        let navigate = Box::new(move |previous, cx: &mut App| {
            parent
                .update(cx, |_, _, cx| {
                    view.update(cx, |view, cx| view.next_description(previous, cx))
                        .ok()
                        .flatten()
                })
                .ok()
                .flatten()
        });
        let row_y = px(36. * (self.selection.cursor + 1) as f32)
            + self.scroll.0.borrow().base_handle.offset().y
            + if self.current_group.is_some() {
                px(27.)
            } else {
                px(0.)
            };
        let anchor = window.bounds().origin
            + point(px(0.), row_y.clamp(px(0.), window.viewport_size().height));
        let query = self.literal_search(cx, false);
        self.opening_description = true;
        let task = DescriptionWindow::open(
            content,
            self.palette.get(),
            self.language.clone(),
            query,
            anchor,
            navigate,
            window,
            cx,
        );
        cx.spawn(async move |view, cx| match task.await {
            Ok((handle, description)) => {
                if view
                    .update(cx, |view, _| {
                        view.opening_description = false;
                        view.description = Some((handle, description.downgrade()));
                    })
                    .is_err()
                {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            }
            Err(error) => {
                let _ = view.update(cx, |view, cx| {
                    view.opening_description = false;
                    let message = view.language.borrow().open_description_window_error(&error);
                    view.show_error(message, cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn next_description(
        &mut self,
        previous: bool,
        cx: &mut Context<Self>,
    ) -> Option<preview::FullContent> {
        let selected: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.is_group && self.selection.contains(row.id))
            .map(|(index, _)| index)
            .collect();
        let cursor = self.selection.cursor;
        let index = if selected.len() > 1 {
            let offset = selected
                .iter()
                .position(|&index| index == cursor)
                .unwrap_or(0);
            let next = if previous {
                offset + selected.len() - 1
            } else {
                offset + 1
            };
            let index = selected[next % selected.len()];
            self.selection.cursor = index;
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
            index
        } else {
            let index = if previous {
                (0..cursor).rev().find(|&index| !self.rows[index].is_group)
            } else {
                (cursor + 1..self.rows.len()).find(|&index| !self.rows[index].is_group)
            }?;
            self.select(index, false, false, cx);
            index
        };
        self.description_content(self.rows[index].id, cx)
    }

    pub(super) fn with_description(
        &mut self,
        cx: &mut App,
        f: impl FnOnce(&mut DescriptionWindow, &mut Window, &mut Context<DescriptionWindow>),
    ) -> bool {
        if let Some((handle, view)) = &self.description
            && handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| f(view, window, cx))
                })
                .is_ok_and(|result| result.is_ok())
        {
            true
        } else {
            self.description = None;
            false
        }
    }

    pub(super) fn close_description(&mut self, cx: &mut App) -> bool {
        self.description.take().is_some_and(|(handle, _)| {
            handle
                .update(cx, |_, window, _| window.remove_window())
                .is_ok()
        })
    }

    pub(super) fn browse(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.close_description(cx);
        let group = if id == ROOT_GROUP_ID {
            Ok(None)
        } else {
            self.history.borrow().group(id)
        };
        match group {
            Ok(None) if id != ROOT_GROUP_ID => {
                let message = self.language.borrow().err_group_not_found();
                self.show_error(message, cx);
            }
            Ok(group) => {
                self.current_group = group;
                self.starred_only = false;
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.close_panel(window, cx);
                self.refresh(true, cx);
            }
            Err(error) => {
                let message = self.language.borrow().err_open_group(&error);
                self.show_error(message, cx);
            }
        }
    }
}
