//! The Delete Clip Data dialog, like original Ditto's: find clipboard
//! items by title, last used date and format, see how much they take, and
//! delete them. A clip goes too once its last format is gone.

use gpui_kit::component::Disableable as _;
use gpui_kit::component::dialog::DialogClose;
use gpui_kit::component::select::{Select, SelectItem, SelectState};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};

use ditto_core::clip_data::{ClipDataFilter, ClipDataItem, ClipDataTotals, Date};

use super::*;

/// How many of the biggest matching items the dialog lists.
const SHOWN_ITEMS: u32 = 200;
/// The default date range runs back this many days from today.
const DEFAULT_DAYS: i64 = 30;
/// Seconds between 1601-01-01 and 1970-01-01, the FILETIME and Unix epochs.
const FILETIME_EPOCH_OFFSET: i64 = 11_644_473_600;

#[derive(Clone)]
struct FormatChoice {
    title: SharedString,
    format: Option<String>,
}

impl SelectItem for FormatChoice {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.format
    }
}

enum Found {
    Nothing,
    Some {
        filter: ClipDataFilter,
        totals: ClipDataTotals,
        items: Vec<ClipDataItem>,
    },
}

pub(super) struct DeleteDataView {
    history: Rc<RefCell<History>>,
    language: Language,
    quick_paste: WeakEntity<QuickPaste>,
    title: Entity<InputState>,
    from: Entity<InputState>,
    to: Entity<InputState>,
    formats: Entity<SelectState<Vec<FormatChoice>>>,
    found: Found,
    confirming: bool,
    status: Option<(String, bool)>,
    list_scroll: ScrollHandle,
}

impl DeleteDataView {
    fn new(
        history: Rc<RefCell<History>>,
        language: Language,
        quick_paste: WeakEntity<QuickPaste>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (from, to) = local_today().map_or((String::new(), String::new()), |today| {
            (today.add_days(-DEFAULT_DAYS).to_string(), today.to_string())
        });
        let mut choices = vec![FormatChoice {
            title: language.delete_data_all_formats().into(),
            format: None,
        }];
        match history.borrow().clip_data_formats() {
            Ok(formats) => choices.extend(formats.into_iter().map(|format| FormatChoice {
                title: format.clone().into(),
                format: Some(format),
            })),
            Err(error) => crate::log_error!("Could not list clip formats: {error}"),
        }
        let formats = cx.new(|cx| {
            SelectState::new(
                choices,
                Some(gpui_kit::component::IndexPath::new(0)),
                window,
                cx,
            )
        });
        Self {
            history,
            quick_paste,
            title: cx.new(|cx| InputState::new(window, cx)),
            from: cx.new(|cx| InputState::new(window, cx).default_value(from)),
            to: cx.new(|cx| InputState::new(window, cx).default_value(to)),
            formats,
            found: Found::Nothing,
            confirming: false,
            status: None,
            list_scroll: ScrollHandle::new(),
            language,
        }
    }

    /// The filter the inputs describe, or `None` when a date is wrong.
    fn filter(&self, cx: &App) -> Option<ClipDataFilter> {
        let title = self.title.read(cx).value().trim().to_owned();
        let dates = date_range(
            self.from.read(cx).value().trim(),
            self.to.read(cx).value().trim(),
        )?;
        Some(ClipDataFilter {
            title: (!title.is_empty()).then_some(title),
            dates,
            format: self.formats.read(cx).selected_value().cloned().flatten(),
        })
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        self.confirming = false;
        let Some(filter) = self.filter(cx) else {
            self.status = Some((self.language.delete_data_bad_date(), true));
            cx.notify();
            return;
        };
        let result = self.history.borrow().find_clip_data(&filter, SHOWN_ITEMS);
        match result {
            Ok((totals, items)) => {
                self.status =
                    (totals.items == 0).then(|| (self.language.delete_data_nothing(), false));
                self.found = Found::Some {
                    filter,
                    totals,
                    items,
                };
            }
            Err(error) => {
                crate::log_error!("Could not find clip data: {error}");
                self.status = Some((self.language.delete_data_error(&error), true));
                self.found = Found::Nothing;
            }
        }
        cx.notify();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let Found::Some { filter, totals, .. } = &self.found else {
            return;
        };
        if totals.items == 0 {
            return;
        }
        if !self.confirming {
            self.confirming = true;
            cx.notify();
            return;
        }
        self.confirming = false;
        let filter = filter.clone();
        let result = self.history.borrow_mut().delete_clip_data(&filter);
        match result {
            Ok(deleted) => {
                let _ = self
                    .quick_paste
                    .update(cx, |quick_paste, cx| quick_paste.refresh(true, cx));
                self.search(cx);
                self.status = Some((
                    self.language.delete_data_done(deleted.items, deleted.clips),
                    false,
                ));
            }
            Err(error) => {
                crate::log_error!("Could not delete clip data: {error}");
                self.status = Some((self.language.delete_data_error(&error), true));
            }
        }
        cx.notify();
    }

    fn field(label: String, child: impl IntoElement) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(110.)).flex_shrink_0().child(label))
            .child(div().flex_1().child(child))
    }
}

impl Render for DeleteDataView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = &self.language;
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .text_size(px(12.))
            .child(
                div()
                    .text_color(rgb(0x555555))
                    .child(lang.delete_data_intro()),
            )
            .child(Self::field(
                lang.delete_data_title(),
                Input::new(&self.title).small(),
            ))
            .child(Self::field(
                lang.delete_data_used_range(),
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(div().flex_1().child(Input::new(&self.from).small()))
                    .child("~")
                    .child(div().flex_1().child(Input::new(&self.to).small())),
            ))
            .child(
                div()
                    .text_color(rgb(0x777777))
                    .child(lang.delete_data_date_hint()),
            )
            .child(Self::field(
                lang.delete_data_format(),
                Select::new(&self.formats).id("delete-data-format").small(),
            ))
            .child(
                div().flex().justify_end().child(
                    dialog_button("delete-data-search", lang.delete_data_search(), cx)
                        .on_click(cx.listener(|view, _, _, cx| view.search(cx))),
                ),
            );

        if let Found::Some { totals, items, .. } = &self.found {
            body = body
                .child(
                    div()
                        .flex()
                        .gap(px(16.))
                        .child(format!(
                            "{}: {} ({})",
                            lang.delete_data_selected_count(),
                            totals.items,
                            lang.delete_data_clips(totals.clips)
                        ))
                        .child(format!(
                            "{}: {}",
                            lang.delete_data_selected_size(),
                            crate::stats::format_size(totals.bytes.max(0) as u64)
                        )),
                )
                .when(!items.is_empty(), |body| {
                    body.child(
                        div()
                            .text_color(rgb(0x777777))
                            .child(lang.delete_data_biggest(items.len())),
                    )
                    .child(
                        div()
                            .h(px(180.))
                            .border_1()
                            .border_color(rgb(0xa0a0a0))
                            .bg(rgb(0xffffff))
                            .child(
                                div()
                                    .id("delete-data-items")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.list_scroll)
                                    .children(
                                        items
                                            .iter()
                                            .enumerate()
                                            .map(|(index, item)| item_row(index, item)),
                                    ),
                            ),
                    )
                });
        }

        if self.confirming
            && let Found::Some { totals, .. } = &self.found
        {
            body = body.child(
                div()
                    .p(px(6.))
                    .border_1()
                    .border_color(rgb(0xd9534f))
                    .bg(rgb(0xfdf0ef))
                    .child(lang.delete_data_confirm(totals.items, totals.clips)),
            );
        }
        if let Some((message, is_error)) = &self.status {
            body = body.child(
                div()
                    .text_color(if *is_error {
                        rgb(0xc0392b)
                    } else {
                        rgb(0x2e7d32)
                    })
                    .child(message.clone()),
            );
        }

        let can_delete = matches!(&self.found, Found::Some { totals, .. } if totals.items > 0);
        body.child(
            div()
                .flex()
                .justify_end()
                .gap(px(6.))
                .child(
                    dialog_button("delete-data-delete", lang.delete_data_delete(), cx)
                        .disabled(!can_delete)
                        .on_click(cx.listener(|view, _, _, cx| view.delete(cx))),
                )
                .child(DialogClose::new().child(dialog_button(
                    "delete-data-close",
                    lang.cancel(),
                    cx,
                ))),
        )
    }
}

fn item_row(index: usize, item: &ClipDataItem) -> impl IntoElement {
    let title: String = item
        .title
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect();
    div()
        .id(("delete-data-item", index))
        .flex()
        .gap(px(8.))
        .px(px(4.))
        .py(px(1.))
        .child(div().flex_1().min_w_0().truncate().child(title))
        .child(
            div()
                .w(px(110.))
                .flex_shrink_0()
                .truncate()
                .child(item.format.clone()),
        )
        .child(
            div()
                .w(px(70.))
                .flex_shrink_0()
                .text_right()
                .child(crate::stats::format_size(item.size.max(0) as u64)),
        )
}

impl QuickPaste {
    pub(super) fn show_delete_clip_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let language = self.language.borrow().clone();
        let title = language.delete_clip_data();
        let history = self.history.clone();
        let quick_paste = cx.weak_entity();
        let view = cx.new(|cx| DeleteDataView::new(history, language, quick_paste, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title(title.clone()).w(px(460.)).child(view.clone())
        });
    }
}

/// The `Main.lDate` range from two local dates, the end date included.
/// `Some(None)` means no date filter: both are empty.
fn date_range(from: &str, to: &str) -> Option<Option<(i64, i64)>> {
    if from.is_empty() && to.is_empty() {
        return Some(None);
    }
    let from = Date::parse(from)?;
    let to = Date::parse(to)?;
    if from.days_since_epoch() > to.days_since_epoch() {
        return None;
    }
    Some(Some((
        local_midnight(from)?,
        local_midnight(to.add_days(1))?,
    )))
}

/// Today's date in the local time zone.
fn local_today() -> Option<Date> {
    let ticks = (crate::stats::now() + FILETIME_EPOCH_OFFSET).max(0) as u64 * 10_000_000;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut universal = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&file_time, &mut universal).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &universal, &mut local).ok()?;
    }
    Some(Date {
        year: i32::from(local.wYear),
        month: u32::from(local.wMonth),
        day: u32::from(local.wDay),
    })
}

/// Seconds since the Unix epoch at the start of `date` in the local time zone.
fn local_midnight(date: Date) -> Option<i64> {
    let local = SYSTEMTIME {
        wYear: u16::try_from(date.year).ok()?,
        wMonth: u16::try_from(date.month).ok()?,
        wDay: u16::try_from(date.day).ok()?,
        ..SYSTEMTIME::default()
    };
    let mut universal = SYSTEMTIME::default();
    let mut file_time = FILETIME::default();
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &local, &mut universal).ok()?;
        SystemTimeToFileTime(&universal, &mut file_time).ok()?;
    }
    let ticks = (u64::from(file_time.dwHighDateTime) << 32) | u64::from(file_time.dwLowDateTime);
    Some(ticks as i64 / 10_000_000 - FILETIME_EPOCH_OFFSET)
}

#[cfg(test)]
mod tests {
    use super::{Date, date_range, local_midnight, local_today};

    #[test]
    fn empty_dates_mean_any_date() {
        assert_eq!(date_range("", ""), Some(None));
    }

    #[test]
    fn bad_or_reversed_dates_are_refused() {
        assert_eq!(date_range("2026-12-01", ""), None);
        assert_eq!(date_range("2026-13-01", "2026-12-18"), None);
        assert_eq!(date_range("2026-12-18", "2026-12-01"), None);
    }

    #[test]
    fn a_range_covers_whole_local_days() {
        let (start, end) = date_range("2026-12-18", "2026-12-18").flatten().unwrap();
        assert_eq!(end - start, 24 * 60 * 60);
        assert_eq!(
            local_midnight(Date::parse("2026-12-18").unwrap()),
            Some(start)
        );
        assert!(local_today().is_some());
    }
}
