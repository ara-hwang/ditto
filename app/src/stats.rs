//! Keeps the copy and paste counters for the Stats options page, in
//! `stats.json` next to the settings.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ditto_core::stats::Counters;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetTimeFormatEx, TIME_FORMAT_FLAGS,
};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Shell::StrFormatByteSizeW;
use windows::core::PCWSTR;

struct Stats {
    path: PathBuf,
    counters: Counters,
    started: i64,
}

thread_local! {
    static STATS: RefCell<Option<Stats>> = const { RefCell::new(None) };
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// Loads the counters and notes when Ditto started.
pub fn init(directory: &Path) {
    let path = directory.join("stats.json");
    let counters = Counters::load(&path).unwrap_or_else(|error| {
        crate::log_error!("Could not read Ditto stats: {error}");
        Counters::default()
    });
    STATS.replace(Some(Stats {
        path,
        counters,
        started: now(),
    }));
}

fn update(change: impl FnOnce(&mut Counters)) {
    STATS.with_borrow_mut(|stats| {
        if let Some(stats) = stats {
            change(&mut stats.counters);
            if let Err(error) = stats.counters.save(&stats.path) {
                crate::log_error!("Could not save Ditto stats: {error}");
            }
        }
    });
}

pub fn record_copy() {
    update(|counters| counters.add_copies(1, now()));
}

pub fn record_paste() {
    update(|counters| counters.add_paste(now()));
}

pub fn reset_trip() {
    update(Counters::reset_trip);
}

/// The counters and the time Ditto started.
pub fn snapshot() -> (Counters, i64) {
    STATS.with_borrow(|stats| {
        stats.as_ref().map_or_else(
            || (Counters::default(), now()),
            |stats| (stats.counters.clone(), stats.started),
        )
    })
}

/// Formats seconds since the Unix epoch as a local date and time.
pub fn format_time(seconds: i64) -> String {
    // FILETIME counts 100 ns ticks since 1601.
    let ticks = (seconds.max(0) as u64 + 11_644_473_600) * 10_000_000;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut universal = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    let converted = unsafe {
        FileTimeToSystemTime(&file_time, &mut universal)
            .and_then(|()| SystemTimeToTzSpecificLocalTime(None, &universal, &mut local))
    };
    if converted.is_err() {
        return String::new();
    }
    let mut date = [0; 128];
    let mut time = [0; 128];
    let null = PCWSTR::null();
    let date_len = unsafe {
        GetDateFormatEx(
            null,
            ENUM_DATE_FORMATS_FLAGS::default(),
            Some(&local),
            null,
            Some(&mut date),
            null,
        )
    };
    let time_len = unsafe {
        GetTimeFormatEx(
            null,
            TIME_FORMAT_FLAGS::default(),
            Some(&local),
            null,
            Some(&mut time),
        )
    };
    if date_len <= 0 || time_len <= 0 {
        return String::new();
    }
    format!(
        "{} {}",
        String::from_utf16_lossy(&date[..date_len as usize - 1]),
        String::from_utf16_lossy(&time[..time_len as usize - 1])
    )
}

/// Formats a file size the way Explorer does, such as "1.25 MB".
pub fn format_size(bytes: u64) -> String {
    let mut buffer = [0u16; 64];
    let text = unsafe { StrFormatByteSizeW(bytes.min(i64::MAX as u64) as i64, &mut buffer) };
    if text.is_null() {
        return format!("{bytes} bytes");
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_are_saved_next_to_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path());
        record_copy();
        record_copy();
        record_paste();
        let (counters, started) = snapshot();
        assert_eq!((counters.total_copies, counters.total_pastes), (2, 1));
        assert!(started > 0);
        reset_trip();
        assert_eq!(snapshot().0.trip_copies, 0);
        let saved = Counters::load(dir.path().join("stats.json")).unwrap();
        assert_eq!(saved.total_copies, 2);
        assert_eq!(saved.trip_since, None);
        assert!(!format_time(started).is_empty());
        assert!(format_size(2048).contains('2'));
    }
}
