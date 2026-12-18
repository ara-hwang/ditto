use super::*;

impl QuickPaste {
    pub(super) fn search_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        let options = self.settings.borrow().search;
        let choices = [
            (
                lang.search_description(),
                options.description,
                SearchAction::Description,
            ),
            (
                lang.search_full_text(),
                options.full_text,
                SearchAction::FullText,
            ),
            (
                lang.search_quick_paste(),
                options.quick_paste,
                SearchAction::QuickPaste,
            ),
            (
                lang.search_contains(),
                options.mode == SearchMode::Contains,
                SearchAction::Mode(SearchMode::Contains),
            ),
            (
                lang.search_regex(),
                options.mode == SearchMode::Regex,
                SearchAction::Mode(SearchMode::Regex),
            ),
            (
                lang.search_wildcard(),
                options.mode == SearchMode::Wildcard,
                SearchAction::Mode(SearchMode::Wildcard),
            ),
            (
                lang.show_starred_clips(),
                self.starred_only,
                SearchAction::Starred,
            ),
        ];
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("dismiss-search-menu")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                    ),
            )
            .child(
                div()
                    .id("search-menu")
                    .absolute()
                    .right(px(32.))
                    .bottom(px(32.))
                    .w(px(218.))
                    .p_1()
                    .occlude()
                    .bg(rgb(theme.main_bg))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .shadow_md()
                    .children(choices.into_iter().enumerate().map(
                        |(index, (label, checked, action))| {
                            div()
                                .when(index == 3 || index == 6, |item| {
                                    item.mt_1()
                                        .pt_1()
                                        .border_t_1()
                                        .border_color(rgb(theme.border))
                                })
                                .child(
                                    button(theme, ("search-option", index), "")
                                        .w_full()
                                        .justify_start()
                                        .gap_1()
                                        .child(div().w(px(16.)).child(if checked {
                                            "✓"
                                        } else {
                                            ""
                                        }))
                                        .child(label)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.change_search(action, cx)
                                        })),
                                )
                        },
                    )),
            )
    }

    pub(super) fn context_menu(
        &self,
        id: Option<i64>,
        position: Point<Pixels>,
        menu: ContextMenu,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let theme = self.palette.get();
        let lang = self.language.borrow();
        let row = id.and_then(|id| self.rows.iter().find(|row| row.id == id));
        let special = menu == ContextMenu::SpecialPaste;
        let mut actions = if special {
            std::iter::once((
                format!("‹ {}", lang.special_paste()),
                MenuAction::Context(ContextMenu::Main),
            ))
            .chain(
                PasteMode::SPECIAL
                    .iter()
                    .map(|&(_, mode)| (lang.special_paste_label(mode), MenuAction::Paste(mode))),
            )
            .collect()
        } else if menu == ContextMenu::QuickProperties {
            vec![
                (
                    format!("‹ {}", lang.quick_properties()),
                    MenuAction::Context(ContextMenu::Main),
                ),
                (
                    lang.never_auto_delete(),
                    MenuAction::ChangeEntries(EntryChange::RetentionProtection(true)),
                ),
                (
                    lang.auto_delete(),
                    MenuAction::ChangeEntries(EntryChange::RetentionProtection(false)),
                ),
                (
                    lang.remove_hot_key(),
                    MenuAction::ChangeEntries(EntryChange::RemoveHotKey),
                ),
                (
                    lang.remove_quick_paste(),
                    MenuAction::ChangeEntries(EntryChange::RemoveQuickPaste),
                ),
            ]
        } else if menu == ContextMenu::ClipOrder {
            let mut actions = vec![(
                format!("‹ {}", lang.clip_order()),
                MenuAction::Context(ContextMenu::Main),
            )];
            actions.extend(
                [
                    ClipOrder::Top,
                    ClipOrder::Up,
                    ClipOrder::Down,
                    ClipOrder::Bottom,
                ]
                .map(|order| (lang.move_clip_order(order), MenuAction::Order(order))),
            );
            actions.extend([
                (lang.make_top_sticky(), MenuAction::Sticky(StickyOrder::Top)),
                (
                    lang.make_bottom_sticky(),
                    MenuAction::Sticky(StickyOrder::Bottom),
                ),
                (
                    lang.replace_top_sticky(),
                    MenuAction::Sticky(StickyOrder::ReplaceTop),
                ),
                (
                    lang.remove_sticky(),
                    MenuAction::Sticky(StickyOrder::Remove),
                ),
            ]);
            actions
        } else if menu == ContextMenu::Compare {
            vec![
                (
                    format!("‹ {}", lang.compare_menu()),
                    MenuAction::Context(ContextMenu::Main),
                ),
                (lang.compare_select_left(), MenuAction::SelectLeftCompare),
                (lang.compare_against_left(), MenuAction::CompareAgainstLeft),
                (lang.compare_selected(), MenuAction::CompareSelected),
            ]
        } else if menu == ContextMenu::ImportExport {
            vec![
                (
                    format!("‹ {}", lang.import_export_menu()),
                    MenuAction::Context(ContextMenu::Main),
                ),
                (lang.import_clips(), MenuAction::ImportClips),
                (lang.export_clips(), MenuAction::Export(ClipExport::Clips)),
                (
                    lang.export_clips_to_text(),
                    MenuAction::Export(ClipExport::Text),
                ),
                (
                    lang.export_clips_to_image(),
                    MenuAction::Export(ClipExport::Image),
                ),
                (lang.set_drag_file_name(), MenuAction::SetDragFileName),
                (lang.view_as_qr_code(), MenuAction::Send(SendTarget::QrCode)),
                (
                    lang.export_to_google_translate(),
                    MenuAction::Send(SendTarget::Translate),
                ),
                (
                    lang.export_to_web_search(),
                    MenuAction::Send(SendTarget::WebSearch),
                ),
                (
                    lang.email_content_in_body(),
                    MenuAction::Send(SendTarget::Email),
                ),
                (
                    lang.gmail_content_in_body(),
                    MenuAction::Send(SendTarget::Gmail),
                ),
            ]
        } else if let Some(row) = row.filter(|row| row.is_group) {
            let id = row.id;
            let mut actions = vec![
                (lang.open_group(), MenuAction::Activate(id)),
                (lang.rename_group(), MenuAction::Edit(GroupEdit::Rename(id))),
                (lang.delete_group(), MenuAction::Delete(id)),
                (lang.group_shortcut(), MenuAction::Properties(id, false)),
                (
                    lang.move_to_group_shortcut(),
                    MenuAction::Properties(id, true),
                ),
                (lang.new_clip(), MenuAction::NewClip),
            ];
            if !self.selected_clip_ids().is_empty() {
                actions.push((lang.move_to_group(), MenuAction::Move));
            }
            actions
        } else if let Some(row) = row {
            let id = row.id;
            let starred = self
                .history
                .borrow()
                .clip_search_metadata(id)
                .ok()
                .flatten()
                .is_some_and(|(starred, _)| starred);
            vec![
                (lang.paste(), MenuAction::Paste(PasteMode::Normal)),
                (lang.copy_selection(), MenuAction::CopySelection),
                (lang.view_full_description(), MenuAction::Description(id)),
                (lang.filter_on_selected_clip(), MenuAction::FilterOnSelected),
                (
                    format!("{}  ›", lang.special_paste()),
                    MenuAction::Context(ContextMenu::SpecialPaste),
                ),
                (
                    format!("{}  ›", lang.compare_menu()),
                    MenuAction::Context(ContextMenu::Compare),
                ),
                (lang.delete_entry(), MenuAction::DeleteEntries),
                (
                    format!("{}  ›", lang.clip_order()),
                    MenuAction::Context(ContextMenu::ClipOrder),
                ),
                (
                    if starred {
                        lang.unstar_clip()
                    } else {
                        lang.star_clip()
                    },
                    MenuAction::Star(id),
                ),
                (
                    lang.quick_paste_text_menu(),
                    MenuAction::Edit(GroupEdit::QuickPasteText(id)),
                ),
                (lang.move_to_group(), MenuAction::Move),
                (lang.new_group_menu(), MenuAction::Edit(GroupEdit::Create)),
                (
                    lang.new_group_selection(),
                    MenuAction::Edit(GroupEdit::CreateWithSelection),
                ),
                (lang.edit_clip(), MenuAction::EditClip),
                (
                    lang.clip_properties_menu(),
                    MenuAction::Properties(id, false),
                ),
                (
                    format!("{}  ›", lang.quick_properties()),
                    MenuAction::Context(ContextMenu::QuickProperties),
                ),
                (lang.new_clip(), MenuAction::NewClip),
                (
                    format!("{}  ›", lang.import_export_menu()),
                    MenuAction::Context(ContextMenu::ImportExport),
                ),
            ]
        } else {
            vec![
                (lang.new_clip(), MenuAction::NewClip),
                (lang.import_clips(), MenuAction::ImportClips),
            ]
        };
        if menu == ContextMenu::Main {
            actions.extend([
                (lang.groups(), MenuAction::ShowGroups),
                (lang.toggle_last_group(), MenuAction::ToggleLastGroup),
                (
                    lang.clipboard_connection(self.settings.borrow().capture.connected),
                    MenuAction::ToggleCapture,
                ),
                (lang.save_current_clipboard(), MenuAction::SaveCurrent),
                (lang.delete_clip_data(), MenuAction::DeleteClipData),
                (lang.tray_options().replace('&', ""), MenuAction::Options),
                (lang.tray_quit().replace('&', ""), MenuAction::Quit),
            ]);
        }
        let width = px(if menu == ContextMenu::Main {
            205.
        } else {
            237.
        });
        let height = px(24. * actions.len() as f32 + 2.).min(viewport.height - px(6.));
        Some(
            div()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .id("dismiss-context")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|view, _, window, cx| view.close_panel(window, cx)),
                        ),
                )
                .child(
                    div()
                        .id(match menu {
                            ContextMenu::SpecialPaste => "special-paste-menu",
                            ContextMenu::QuickProperties => "quick-properties-menu",
                            ContextMenu::ClipOrder => "clip-order-menu",
                            ContextMenu::Compare => "compare-menu",
                            ContextMenu::ImportExport => "import-export-menu",
                            ContextMenu::Main => "context-menu",
                        })
                        .absolute()
                        .left(position.x.min(viewport.width - width - px(26.)).max(px(0.)))
                        .top(
                            position
                                .y
                                .min(viewport.height - height - px(2.))
                                .max(px(0.)),
                        )
                        .w(width)
                        .max_h(height)
                        .overflow_y_scroll()
                        .bg(rgb(theme.main_bg))
                        .border_1()
                        .border_color(rgb(theme.border))
                        .shadow_sm()
                        .occlude()
                        .children(actions.into_iter().enumerate().map(
                            |(index, (label, action))| {
                                button(theme, ("context-action", index), label)
                                    .w_full()
                                    .justify_start()
                                    .rounded_none()
                                    .when(
                                        special && matches!(index, 2 | 11 | 15 | 17 | 18 | 21),
                                        |button| {
                                            button.border_t_1().border_color(rgb(theme.border))
                                        },
                                    )
                                    .when_some(
                                        menu_action_shortcut(
                                            action,
                                            &self.settings.borrow().quick_paste_bindings,
                                        ),
                                        |button, shortcut| button.justify_between().child(shortcut),
                                    )
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.menu_action(action, window, cx)
                                    }))
                            },
                        )),
                ),
        )
    }
}
