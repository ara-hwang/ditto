use super::*;

impl Render for QuickPaste {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.palette.get();
        let lang = self.language.borrow().clone();
        let raw_query = self.input.read(cx).value();
        let has_query = !raw_query.trim().is_empty();
        let query = self.literal_search(cx, true);
        let search_focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let active = window.is_window_active()
            && !matches!(self.panel, Panel::Groups { .. } | Panel::Name { .. });
        let caption_width = px(theme.caption_size.clamp(10, 80) as f32);
        let caption_font = theme.caption_font_size.clamp(8, 64) as f32;
        let connected = self.settings.borrow().capture.connected;
        let (caption_left, caption_right) = if connected {
            (theme.caption_left, theme.caption_right)
        } else {
            (
                theme.caption_left_disconnected,
                theme.caption_right_disconnected,
            )
        };
        let caption_top = rgb(caption_right);
        let close_color =
            if 0.299 * caption_top.r + 0.587 * caption_top.g + 0.114 * caption_top.b > 0.5 {
                rgb(0x333333)
            } else {
                rgb(0xf0f0f0)
            };
        let history = div()
            .id("clipboard-history")
            .track_focus(&self.list_focus)
            .flex_1()
            .min_h_0()
            .bg(rgb(theme.odd_bg))
            .text_color(rgb(theme.odd_text))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    if !view.editing() {
                        view.open_context(None, event.position, cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, window, cx| {
                view.drag_moved(event, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _: &MouseUpEvent, _, _| view.drag_start = None),
            )
            .when(self.rows.is_empty(), |list| {
                list.child(div().p_2().child(if has_query {
                    lang.no_search_results(&raw_query)
                } else if self.starred_only {
                    lang.no_starred_clips()
                } else if self.current_group.is_some() {
                    lang.empty_group()
                } else {
                    lang.empty_history()
                }))
            })
            .when(!self.rows.is_empty(), |list| {
                let lang = lang.clone();
                let query = query.clone();
                list.child(
                    uniform_list(
                        "clipboard-history-rows",
                        self.rows.len(),
                        cx.processor(move |view, range: std::ops::Range<usize>, window, cx| {
                            if range.end + LOAD_AHEAD >= view.rows.len() && view.has_more {
                                cx.defer_in(window, |view, _, cx| view.load_more(cx));
                            }
                            let start = range.start;
                            view.rows[range]
                                .iter()
                                .enumerate()
                                .map(|(offset, clip)| {
                                    let index = start + offset;
                                    let id = clip.id;
                                    let (background, foreground) =
                                        theme.row(index, view.selection.contains(id), active);
                                    let whitespace_label = lang.whitespace_label();
                                    let preview = if clip.preview.trim().is_empty() {
                                        whitespace_label.as_str()
                                    } else {
                                        &clip.preview
                                    };
                                    div()
                                        .id(("clip", id as u64))
                                        .flex()
                                        .h(px(36.))
                                        .bg(rgb(background))
                                        .text_color(rgb(foreground))
                                        .on_click(cx.listener(
                                            move |view, event: &ClickEvent, window, cx| {
                                                if !view.editing() {
                                                    window.focus(&view.list_focus, cx);
                                                    let mods = event.modifiers();
                                                    let mouse_mods = HotkeyModifiers {
                                                        ctrl: mods.control,
                                                        alt: mods.alt,
                                                        shift: mods.shift,
                                                        win: false,
                                                    };
                                                    if event.click_count() == 2 {
                                                        if !view.selection.contains(id) {
                                                            view.select(index, false, false, cx);
                                                        }
                                                        let input = ActionInput::Mouse {
                                                            modifiers: mouse_mods,
                                                            button: MouseAction::DoubleClick,
                                                        };
                                                        view.handle_action_input(
                                                            input,
                                                            Some(event.position()),
                                                            window,
                                                            cx,
                                                        );
                                                    } else {
                                                        view.select(
                                                            index,
                                                            mods.control,
                                                            mods.shift,
                                                            cx,
                                                        );
                                                        let input = ActionInput::Mouse {
                                                            modifiers: mouse_mods,
                                                            button: MouseAction::Click,
                                                        };
                                                        view.handle_action_input(
                                                            input,
                                                            Some(event.position()),
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                }
                                            },
                                        ))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |view, event: &MouseDownEvent, _, _| {
                                                    view.drag_start = (!view.editing())
                                                        .then_some((index, id, event.position));
                                                },
                                            ),
                                        )
                                        .on_mouse_down(
                                            MouseButton::Right,
                                            cx.listener(
                                                move |view, event: &MouseDownEvent, window, cx| {
                                                    if !view.editing() {
                                                        window.focus(&view.list_focus, cx);
                                                        if !view.selection.contains(id) {
                                                            view.select(index, false, false, cx);
                                                        }
                                                        let input = ActionInput::Mouse {
                                                            modifiers: HotkeyModifiers {
                                                                ctrl: event.modifiers.control,
                                                                alt: event.modifiers.alt,
                                                                shift: event.modifiers.shift,
                                                                win: false,
                                                            },
                                                            button: MouseAction::RightClick,
                                                        };
                                                        view.handle_action_input(
                                                            input,
                                                            Some(event.position),
                                                            window,
                                                            cx,
                                                        );
                                                        cx.stop_propagation();
                                                    }
                                                },
                                            ),
                                        )
                                        .on_mouse_down(
                                            MouseButton::Middle,
                                            cx.listener(
                                                move |view, event: &MouseDownEvent, window, cx| {
                                                    if !view.editing() {
                                                        window.focus(&view.list_focus, cx);
                                                        if !view.selection.contains(id) {
                                                            view.select(index, false, false, cx);
                                                        }
                                                        let input = ActionInput::Mouse {
                                                            modifiers: HotkeyModifiers {
                                                                ctrl: event.modifiers.control,
                                                                alt: event.modifiers.alt,
                                                                shift: event.modifiers.shift,
                                                                win: false,
                                                            },
                                                            button: MouseAction::MiddleClick,
                                                        };
                                                        view.handle_action_input(
                                                            input,
                                                            Some(event.position),
                                                            window,
                                                            cx,
                                                        );
                                                        cx.stop_propagation();
                                                    }
                                                },
                                            ),
                                        )
                                        .when(clip.is_sticky, |row| {
                                            row.border_l_2().border_color(rgb(0x2563eb))
                                        })
                                        .when_some(quick_paste_number(index), |row, number| {
                                            row.child(
                                                div()
                                                    .flex()
                                                    .flex_shrink_0()
                                                    .items_end()
                                                    .justify_center()
                                                    .w(px(9.))
                                                    .pb(px(2.))
                                                    .border_r_1()
                                                    .border_color(rgb(QUICK_PASTE_INDEX))
                                                    .text_size(px(8.))
                                                    .line_height(px(9.))
                                                    .text_color(rgb(QUICK_PASTE_INDEX))
                                                    .child(number.to_string()),
                                            )
                                        })
                                        .when(clip.retention_protected, |row| {
                                            row.child(
                                                img(view.protected_icon.clone())
                                                    .ml(px(2.))
                                                    .size(px(16.))
                                                    .self_center()
                                                    .flex_shrink_0(),
                                            )
                                        })
                                        .when_some(clip.thumbnail.clone(), |row, thumbnail| {
                                            row.child(
                                                img(thumbnail)
                                                    .w(px(68.))
                                                    .h(px(34.))
                                                    .flex_shrink_0()
                                                    .object_fit(ObjectFit::Contain),
                                            )
                                        })
                                        .when(clip.is_group, |row| {
                                            row.items_center()
                                                .child(div().pl_1().child(folder_icon()))
                                        })
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .pt(px(1.))
                                                .px(px(5.))
                                                .when(clip.is_group, |name| {
                                                    name.font_weight(FontWeight::BOLD)
                                                })
                                                .line_clamp(2)
                                                .child(
                                                    StyledText::new(preview.to_owned())
                                                        .with_highlights(
                                                            search_ranges(preview, &query)
                                                                .into_iter()
                                                                .map(|range| {
                                                                    (
                                                                    range,
                                                                    HighlightStyle {
                                                                        color: Some(
                                                                            rgb(theme
                                                                                .search_highlight)
                                                                            .into(),
                                                                        ),
                                                                        ..Default::default()
                                                                    },
                                                                )
                                                                }),
                                                        ),
                                                ),
                                        )
                                        .when(clip.is_sticky, |row| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .self_center()
                                                    .px_1()
                                                    .text_size(px(10.))
                                                    .text_color(rgb(0x2563eb))
                                                    .child(lang.pin_badge()),
                                            )
                                        })
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .size_full()
                    .track_scroll(&self.scroll),
                )
            });
        let body = div()
            .relative()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .when_some(self.current_group.as_ref(), |body, group| {
                let parent = group.parent_id;
                body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .h(px(27.))
                        .flex_shrink_0()
                        .bg(rgb(theme.group_bg))
                        .text_color(rgb(theme.group_text))
                        .border_b_1()
                        .border_color(rgb(theme.border))
                        .child(button(theme, "group-back", lang.back_button()).on_click(
                            cx.listener(move |view, _, window, cx| view.browse(parent, window, cx)),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::BOLD)
                                .child(group.name.clone()),
                        ),
                )
            })
            .children(match &self.panel {
                Panel::Name { edit, input } => {
                    Some(self.name_bar(input, *edit, cx).into_any_element())
                }
                Panel::Properties {
                    id,
                    move_to_group,
                    hotkey,
                    global,
                    recording,
                    ..
                } => Some(
                    self.properties_bar(self.rows.iter().any(|row| row.id == *id && row.is_group), *move_to_group, *hotkey, *global, *recording, cx)
                        .into_any_element(),
                ),
                _ => None,
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(history)
                    .child(Scrollbar::vertical(&self.scroll).styles(|styles| {
                        styles
                            .track(|style| style.bg(rgb(theme.scrollbar_track).into()))
                            .thumb(|style| style.bg(rgb(theme.scrollbar_thumb)))
                            .thumb_hover(|style| style.bg(rgb(theme.scrollbar_hover)))
                            .thumb_active(|style| style.bg(rgb(theme.scrollbar_hover)))
                    })),
            )
            .when_some(self.error.clone(), |body, message| {
                body.child(div().px_2().text_color(rgb(0xb91c1c)).child(message))
            })
            .child(
                div()
                    .h(px(33.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_2()
                    .pr(px(34.))
                    .child(
                        button(theme, "toggle-groups", lang.groups())
                            .border_1()
                            .border_color(rgb(theme.border))
                            .when(
                                matches!(&self.panel, Panel::Groups { moving, .. } if moving.is_empty()),
                                |button| {
                                    button
                                        .bg(rgb(theme.selected_bg))
                                        .text_color(rgb(theme.selected_text))
                                },
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                if !view.editing() {
                                    view.toggle_groups(cx);
                                }
                            })),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.input)
                                .w_full()
                                .h(px(25.))
                                .bg(rgb(theme.search_bg))
                                .text_color(rgb(theme.search_text))
                                .when(search_focused, |input| {
                                    input.border_1().border_color(rgb(theme.search_border))
                                })
                                .rounded_none()
                                .appearance(false)
                                .cleanable(true),
                        ),
                    )
                    .child(
                        button(theme, "search-options", "▾")
                            .aria_label(lang.search_options())
                            .border_1()
                            .border_color(rgb(theme.border))
                            .when(
                                matches!(self.panel, Panel::Search) || self.starred_only,
                                |button| {
                                    button
                                        .bg(rgb(theme.selected_bg))
                                        .text_color(rgb(theme.selected_text))
                                },
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                if matches!(view.panel, Panel::Search) {
                                    view.close_panel(window, cx);
                                } else if !view.editing() {
                                    view.panel = Panel::Search;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .when(matches!(self.panel, Panel::Search), |body| {
                body.child(self.search_menu(cx))
            })
            .children(match &self.panel {
                Panel::Context { id, position, menu } => {
                    self.context_menu(*id, *position, *menu, window.viewport_size(), cx)
                }
                _ => None,
            })
            .children(match &self.panel {
                Panel::Groups { moving, groups, cursor } => Some(self.group_tree(moving, groups, *cursor, cx)),
                _ => None,
            });
        div()
            .size_full()
            .flex()
            .font_family("Segoe UI")
            .text_size(px(13.))
            .line_height(px(16.))
            .text_color(rgb(theme.odd_text))
            .bg(rgb(theme.main_bg))
            .border_1()
            .border_color(rgb(if connected {
                theme.border
            } else {
                theme.border_disconnected
            }))
            .child(body)
            .child(
                div()
                    .w(caption_width)
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(rgb(caption_right), 0.),
                        linear_color_stop(rgb(caption_left), 1.),
                    ))
                    .child(
                        div()
                            .id("close-quick-paste")
                            .w_full()
                            .h(caption_width)
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(caption_top)
                            .text_color(close_color)
                            .text_size(px(caption_font))
                            .hover(move |style| {
                                style
                                    .bg(rgb(theme.selected_bg))
                                    .text_color(rgb(theme.selected_text))
                            })
                            .on_click(
                                cx.listener(|view, _, window, cx| view.dismiss(window, cx, true)),
                            )
                            .child("×"),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex_1()
                            .flex()
                            .justify_center()
                            .pt(px(10.))
                            .window_control_area(WindowControlArea::Drag)
                            .child(
                                svg()
                                    .path(CAPTION_ASSET)
                                    .w(px(caption_font * 17. / 19.))
                                    .h(px(caption_font * 41. / 19.))
                                    .text_color(rgb(theme.caption_text)),
                            ),
                    ),
            )
    }
}
