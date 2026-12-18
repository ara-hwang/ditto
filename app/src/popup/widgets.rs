use super::*;

pub(crate) fn button(
    theme: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .h(px(24.))
        .px_2()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .rounded_sm()
        .hover(move |style| {
            style
                .bg(rgb(theme.selected_bg))
                .text_color(rgb(theme.selected_text))
        })
        .child(label.into())
}

pub(super) fn folder_icon() -> Svg {
    svg()
        .path(FOLDER_ASSET)
        .size(px(15.))
        .flex_shrink_0()
        .text_color(rgb(0x826322))
}

pub(crate) fn tree_rows(groups: &[Group]) -> Vec<(&Group, usize)> {
    let mut children: BTreeMap<i64, Vec<&Group>> = BTreeMap::new();
    for group in groups {
        children.entry(group.parent_id).or_default().push(group);
    }
    let mut stack = Vec::new();
    let mut rows = Vec::with_capacity(groups.len());
    if let Some(roots) = children.remove(&ROOT_GROUP_ID) {
        stack.extend(roots.into_iter().rev().map(|root| (root, 1)));
    }
    while let Some((group, depth)) = stack.pop() {
        rows.push((group, depth));
        if let Some(nested) = children.remove(&group.id) {
            stack.extend(nested.into_iter().rev().map(|child| (child, depth + 1)));
        }
    }
    rows
}

pub(super) fn group_targets(groups: &[Group], root_available: bool) -> Vec<i64> {
    root_available
        .then_some(ROOT_GROUP_ID)
        .into_iter()
        .chain(tree_rows(groups).into_iter().map(|(group, _)| group.id))
        .collect()
}

pub(super) fn next_group(targets: &[i64], current: Option<i64>, delta: isize) -> Option<i64> {
    let index = current
        .and_then(|id| targets.iter().position(|&target| target == id))
        .unwrap_or(0);
    targets
        .get(
            index
                .saturating_add_signed(delta)
                .min(targets.len().saturating_sub(1)),
        )
        .copied()
}

pub(super) fn quick_paste_number(index: usize) -> Option<usize> {
    (index < 10).then(|| (index + 1) % 10)
}

pub(crate) fn search_ranges(text: &str, lowercase_query: &str) -> Vec<std::ops::Range<usize>> {
    if lowercase_query.is_empty() {
        return Vec::new();
    }
    let mut offsets = Vec::new();
    for (i, ch) in text.char_indices() {
        offsets.extend(std::iter::repeat_n(
            i..i + ch.len_utf8(),
            ch.to_lowercase().map(char::len_utf8).sum(),
        ));
    }
    let lower = text.to_lowercase();
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for (start, _) in lower.match_indices(lowercase_query) {
        let range = offsets[start].start..offsets[start + lowercase_query.len() - 1].end;
        if let Some(previous) = ranges.last_mut()
            && range.start < previous.end
        {
            previous.end = range.end.max(previous.end);
        } else {
            ranges.push(range);
        }
    }
    ranges
}

pub(super) fn paste_mode_for_action(action: QuickPasteAction) -> Option<PasteMode> {
    use TextTransform::*;
    Some(match action {
        QuickPasteAction::PasteSelected => PasteMode::Normal,
        QuickPasteAction::PasteSelectedPlainText => PasteMode::Text(Plain),
        QuickPasteAction::PasteDontMoveClip => PasteMode::KeepOrder,
        QuickPasteAction::PasteUpperCase => PasteMode::Text(Upper),
        QuickPasteAction::PasteLowerCase => PasteMode::Text(Lower),
        QuickPasteAction::PasteCapitalize => PasteMode::Text(Capitalize),
        QuickPasteAction::PasteSentenceCase => PasteMode::Text(Sentence),
        QuickPasteAction::PasteRemoveLineFeeds => PasteMode::Text(RemoveLineFeeds),
        QuickPasteAction::PasteAddOneLineFeed => PasteMode::Text(AddLineFeeds(1)),
        QuickPasteAction::PasteAddTwoLineFeeds => PasteMode::Text(AddLineFeeds(2)),
        QuickPasteAction::PasteTypoglycemia => PasteMode::Text(Typoglycemia),
        QuickPasteAction::PasteAddCurrentTime => PasteMode::Text(CurrentTime),
        QuickPasteAction::PasteTrimWhiteSpace => PasteMode::Text(Trim),
        QuickPasteAction::Slugify => PasteMode::Text(Slugify),
        QuickPasteAction::InvertCase => PasteMode::Text(Invert),
        QuickPasteAction::PasteCamelCase => PasteMode::Text(Camel),
        QuickPasteAction::PasteMultiImageHorizontal => PasteMode::Images { horizontal: true },
        QuickPasteAction::PasteMultiImageVertical => PasteMode::Images { horizontal: false },
        QuickPasteAction::AsciiTextOnly => PasteMode::Text(Ascii),
        QuickPasteAction::GenerateGuid => PasteMode::Guid,
        QuickPasteAction::PastePosixifyPaths => PasteMode::Text(Posixify),
        QuickPasteAction::PasteAsImage => PasteMode::AsImage,
        _ => return None,
    })
}

pub(super) fn quick_paste_action_for_menu(action: MenuAction) -> Option<QuickPasteAction> {
    use TextTransform::*;
    Some(match action {
        MenuAction::Paste(PasteMode::Normal) => QuickPasteAction::PasteSelected,
        MenuAction::Paste(PasteMode::Text(Plain)) => QuickPasteAction::PasteSelectedPlainText,
        MenuAction::Paste(PasteMode::KeepOrder) => QuickPasteAction::PasteDontMoveClip,
        MenuAction::Paste(PasteMode::Text(Upper)) => QuickPasteAction::PasteUpperCase,
        MenuAction::Paste(PasteMode::Text(Lower)) => QuickPasteAction::PasteLowerCase,
        MenuAction::Paste(PasteMode::Text(Capitalize)) => QuickPasteAction::PasteCapitalize,
        MenuAction::Paste(PasteMode::Text(Sentence)) => QuickPasteAction::PasteSentenceCase,
        MenuAction::Paste(PasteMode::Text(RemoveLineFeeds)) => {
            QuickPasteAction::PasteRemoveLineFeeds
        }
        MenuAction::Paste(PasteMode::Text(AddLineFeeds(1))) => {
            QuickPasteAction::PasteAddOneLineFeed
        }
        MenuAction::Paste(PasteMode::Text(AddLineFeeds(2))) => {
            QuickPasteAction::PasteAddTwoLineFeeds
        }
        MenuAction::Paste(PasteMode::Text(Typoglycemia)) => QuickPasteAction::PasteTypoglycemia,
        MenuAction::Paste(PasteMode::Text(CurrentTime)) => QuickPasteAction::PasteAddCurrentTime,
        MenuAction::Paste(PasteMode::Text(Trim)) => QuickPasteAction::PasteTrimWhiteSpace,
        MenuAction::Paste(PasteMode::Text(Slugify)) => QuickPasteAction::Slugify,
        MenuAction::Paste(PasteMode::Text(Invert)) => QuickPasteAction::InvertCase,
        MenuAction::Paste(PasteMode::Text(Camel)) => QuickPasteAction::PasteCamelCase,
        MenuAction::Paste(PasteMode::Images { horizontal: true }) => {
            QuickPasteAction::PasteMultiImageHorizontal
        }
        MenuAction::Paste(PasteMode::Images { horizontal: false }) => {
            QuickPasteAction::PasteMultiImageVertical
        }
        MenuAction::Paste(PasteMode::Text(Ascii)) => QuickPasteAction::AsciiTextOnly,
        MenuAction::Paste(PasteMode::Guid) => QuickPasteAction::GenerateGuid,
        MenuAction::Paste(PasteMode::Text(Posixify)) => QuickPasteAction::PastePosixifyPaths,
        MenuAction::Paste(PasteMode::AsImage) => QuickPasteAction::PasteAsImage,
        MenuAction::CopySelection => QuickPasteAction::CopySelection,
        MenuAction::Description(_) => QuickPasteAction::ShowDescription,
        MenuAction::DeleteEntries => QuickPasteAction::DeleteSelected,
        MenuAction::Order(ClipOrder::Top) => QuickPasteAction::MoveClipTop,
        MenuAction::Order(ClipOrder::Up) => QuickPasteAction::MoveClipUp,
        MenuAction::Order(ClipOrder::Down) => QuickPasteAction::MoveClipDown,
        MenuAction::Order(ClipOrder::Bottom) => QuickPasteAction::MoveClipLast,
        MenuAction::Sticky(StickyOrder::Top) => QuickPasteAction::MakeTopSticky,
        MenuAction::Sticky(StickyOrder::Bottom) => QuickPasteAction::MakeLastSticky,
        MenuAction::Sticky(StickyOrder::ReplaceTop) => QuickPasteAction::ReplaceTopStickyClip,
        MenuAction::Sticky(StickyOrder::Remove) => QuickPasteAction::RemoveSticky,
        MenuAction::Move => QuickPasteAction::MoveClipToGroup,
        MenuAction::ShowGroups => QuickPasteAction::ShowGroups,
        MenuAction::Edit(GroupEdit::Create) => QuickPasteAction::NewGroup,
        MenuAction::EditClip => QuickPasteAction::EditClip,
        MenuAction::Properties(_, _) => QuickPasteAction::ClipProperties,
        MenuAction::NewClip => QuickPasteAction::NewClip,
        MenuAction::ToggleCapture => QuickPasteAction::ToggleClipboardConnection,
        MenuAction::SaveCurrent => QuickPasteAction::SaveCurrentClipboard,
        MenuAction::SelectLeftCompare => QuickPasteAction::SelectLeftSideCompare,
        MenuAction::CompareAgainstLeft => QuickPasteAction::SelectRightSideAndDoCompare,
        MenuAction::CompareSelected => QuickPasteAction::CompareSelectedClips,
        MenuAction::ImportClips => QuickPasteAction::ImportClip,
        MenuAction::Export(ClipExport::Text) => QuickPasteAction::ExportToTextFile,
        MenuAction::Export(ClipExport::Image) => QuickPasteAction::ExportToImageFile,
        MenuAction::SetDragFileName => QuickPasteAction::SetDragFileName,
        MenuAction::FilterOnSelected => QuickPasteAction::FilterOnSelectedClip,
        MenuAction::Send(SendTarget::QrCode) => QuickPasteAction::ExportToQrCode,
        MenuAction::Send(SendTarget::Translate) => QuickPasteAction::ExportToGoogleTranslate,
        MenuAction::Send(SendTarget::WebSearch) => QuickPasteAction::ExportToWebSearch,
        MenuAction::Send(SendTarget::Email) => QuickPasteAction::EmailToBody,
        MenuAction::Send(SendTarget::Gmail) => QuickPasteAction::Gmail,
        MenuAction::DeleteClipData => QuickPasteAction::DeleteClipData,
        _ => return None,
    })
}

pub(super) fn menu_action_shortcut(
    action: MenuAction,
    bindings: &ditto_core::keybindings::QuickPasteBindings,
) -> Option<String> {
    if matches!(action, MenuAction::Edit(GroupEdit::CreateWithSelection)) {
        return Some("F7".into());
    }
    bindings.shortcut_hint(quick_paste_action_for_menu(action)?)
}
