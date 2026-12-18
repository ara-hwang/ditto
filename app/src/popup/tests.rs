use super::{
    ClipOrder, Group, Hotkey, HotkeyModifiers, MenuAction, PasteDestination, PasteMode,
    QuickPasteAction, ROOT_GROUP_ID, SelectionAction, Settings, ShortcutAction, StickyOrder,
    TextTransform, configured_hotkeys, menu_action_shortcut, next_group, quick_paste_number,
    search_ranges, tree_rows,
};
use ditto_core::keybindings::{ActionBinding, ActionInput, QuickPasteBindings};

#[test]
fn copy_selection_and_quick_paste_use_independent_order_settings() {
    let mut settings = Settings::default();
    let (_, destination, reorder) = SelectionAction::Copy.behavior(&settings);
    assert_eq!(destination, PasteDestination::Clipboard);
    assert!(!reorder);

    let (_, destination, reorder) = SelectionAction::Paste(PasteMode::Normal).behavior(&settings);
    assert_eq!(destination, PasteDestination::Window);
    assert!(reorder);
    assert!(
        !SelectionAction::Paste(PasteMode::KeepOrder)
            .behavior(&settings)
            .2
    );

    settings.send_paste_after_selection = false;
    settings.update_order_on_paste = false;
    settings.update_order_on_ctrl_c = true;
    let (_, destination, reorder) = SelectionAction::Paste(PasteMode::Normal).behavior(&settings);
    assert_eq!(destination, PasteDestination::Clipboard);
    assert!(!reorder);
    assert!(SelectionAction::Copy.behavior(&settings).2);
}

#[test]
fn finds_case_insensitive_highlights_on_original_utf8_boundaries() {
    assert_eq!(search_ranges("İD idé ID", "id"), vec![4..6, 9..11]);
    let expanded = search_ranges("İD", "i\u{307}");
    assert_eq!(expanded.len(), 1);
    assert_eq!(expanded[0], 0..2);
    assert!(search_ranges("text", "").is_empty());
}

#[test]
fn group_tree_preserves_sibling_order_and_indents_descendants() {
    let group = |id, name: &str, parent_id| Group {
        id,
        name: name.into(),
        parent_id,
    };
    let groups = [
        group(3, "Alpha", ROOT_GROUP_ID),
        group(1, "Beta", ROOT_GROUP_ID),
        group(4, "Nested in Beta", 1),
        group(5, "Nested in Alpha", 3),
        group(6, "Deeper", 5),
    ];
    assert_eq!(
        tree_rows(&groups)
            .into_iter()
            .map(|(group, depth)| (group.id, depth))
            .collect::<Vec<_>>(),
        [(3, 1), (5, 2), (6, 3), (1, 1), (4, 2)],
    );
    assert!(tree_rows(&[]).is_empty());
}

#[test]
fn group_tree_keyboard_selection_follows_tree_order() {
    let targets = [ROOT_GROUP_ID, 8, 3, 7];
    assert_eq!(next_group(&targets, Some(8), 1), Some(3));
    assert_eq!(next_group(&targets, Some(3), -1), Some(8));
    assert_eq!(
        next_group(&targets, Some(ROOT_GROUP_ID), -1),
        Some(ROOT_GROUP_ID)
    );
    assert_eq!(next_group(&targets, Some(7), 1), Some(7));
    assert_eq!(next_group(&[], None, 1), None);
}

#[test]
fn numbers_the_first_ten_rows_one_through_zero() {
    assert_eq!(
        (0..11).map(quick_paste_number).collect::<Vec<_>>(),
        [
            Some(1),
            Some(2),
            Some(3),
            Some(4),
            Some(5),
            Some(6),
            Some(7),
            Some(8),
            Some(9),
            Some(0),
            None
        ]
    );
}

#[test]
fn configured_hotkeys_include_extra_activation_and_text_only_paste() {
    let mut settings = Settings::default();
    let alt_show_1 = Hotkey {
        modifiers: HotkeyModifiers {
            ctrl: true,
            alt: true,
            shift: false,
            win: false,
        },
        vk: b'V' as u16,
    };
    let alt_show_2 = Hotkey {
        modifiers: HotkeyModifiers {
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
        },
        vk: b'V' as u16,
    };
    let plain = Hotkey {
        modifiers: HotkeyModifiers {
            ctrl: true,
            alt: true,
            shift: true,
            win: false,
        },
        vk: b'V' as u16,
    };
    settings.activate_hotkeys = [Some(alt_show_1), Some(alt_show_2)];
    settings.text_only_paste_hotkey = Some(plain);
    let keys = configured_hotkeys(&settings);
    assert!(keys.contains(&(settings.hotkey, ShortcutAction::Show)));
    assert!(keys.contains(&(alt_show_1, ShortcutAction::Show)));
    assert!(keys.contains(&(alt_show_2, ShortcutAction::Show)));
    assert!(keys.contains(&(plain, ShortcutAction::TextOnlyPaste)));
}

#[test]
fn menu_shortcut_hints_reflect_configured_quick_paste_bindings() {
    let mut bindings = QuickPasteBindings::default();
    assert_eq!(
        menu_action_shortcut(MenuAction::Description(1), &bindings).as_deref(),
        Some("F3")
    );
    assert_eq!(
        menu_action_shortcut(
            MenuAction::Paste(PasteMode::Text(TextTransform::Plain)),
            &bindings
        )
        .as_deref(),
        Some("Shift+Enter")
    );
    bindings.set_bindings(
        QuickPasteAction::ShowDescription,
        vec![ActionBinding::chord(
            ActionInput::ctrl_key(b'K' as u16),
            ActionInput::key(b'D' as u16),
        )],
    );
    assert_eq!(
        menu_action_shortcut(MenuAction::Description(1), &bindings).as_deref(),
        Some("Ctrl+K - D")
    );
}

#[test]
fn clip_order_menu_hints_follow_their_own_quick_paste_actions() {
    let mut bindings = QuickPasteBindings::default();
    // Only Make Top Sticky has a default (Ctrl+P); the other order and
    // sticky entries must not borrow it.
    assert_eq!(
        menu_action_shortcut(MenuAction::Sticky(StickyOrder::Top), &bindings).as_deref(),
        Some("Ctrl+P")
    );
    for action in [
        MenuAction::Sticky(StickyOrder::Bottom),
        MenuAction::Sticky(StickyOrder::ReplaceTop),
        MenuAction::Sticky(StickyOrder::Remove),
        MenuAction::Order(ClipOrder::Top),
        MenuAction::Order(ClipOrder::Up),
        MenuAction::Order(ClipOrder::Down),
        MenuAction::Order(ClipOrder::Bottom),
    ] {
        assert_eq!(menu_action_shortcut(action, &bindings), None);
    }

    let cases = [
        (
            MenuAction::Order(ClipOrder::Top),
            QuickPasteAction::MoveClipTop,
            0x24,
        ),
        (
            MenuAction::Order(ClipOrder::Up),
            QuickPasteAction::MoveClipUp,
            0x26,
        ),
        (
            MenuAction::Order(ClipOrder::Down),
            QuickPasteAction::MoveClipDown,
            0x28,
        ),
        (
            MenuAction::Order(ClipOrder::Bottom),
            QuickPasteAction::MoveClipLast,
            0x23,
        ),
        (
            MenuAction::Sticky(StickyOrder::Bottom),
            QuickPasteAction::MakeLastSticky,
            b'L' as u16,
        ),
        (
            MenuAction::Sticky(StickyOrder::ReplaceTop),
            QuickPasteAction::ReplaceTopStickyClip,
            b'R' as u16,
        ),
        (
            MenuAction::Sticky(StickyOrder::Remove),
            QuickPasteAction::RemoveSticky,
            b'U' as u16,
        ),
    ];
    for (_, action, vk) in cases {
        bindings.set_bindings(
            action,
            vec![ActionBinding::single(ActionInput::alt_key(vk))],
        );
    }
    for (menu, action, _) in cases {
        assert_eq!(
            menu_action_shortcut(menu, &bindings),
            bindings.shortcut_hint(action),
        );
        assert!(menu_action_shortcut(menu, &bindings).is_some_and(|hint| hint.starts_with("Alt+")));
    }
}
