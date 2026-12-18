//! Writes errors and crashes to `Ditto.log` in the data folder.
//!
//! Release builds have no console, so before this an error that was only
//! printed was lost. Each line starts with the time in UTC. When the file
//! grows past [`MAX_SIZE`] it is renamed to `Ditto.log.old`, replacing the
//! older one, so at most two files are kept.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const FILE_NAME: &str = "Ditto.log";
const OLD_FILE_NAME: &str = "Ditto.log.old";
const MAX_SIZE: u64 = 1024 * 1024;

struct State {
    path: PathBuf,
    /// Shown when the main thread panics, in the user's language.
    crash_message: Option<String>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

/// Writes an error to the log, and to standard error in debug builds.
#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::log::write("ERROR", format_args!($($arg)*))
    };
}

/// Starts logging to `Ditto.log` in `directory` and records panics there.
pub fn init(directory: &Path) {
    let path = directory.join(FILE_NAME);
    rotate(&path, MAX_SIZE);
    if STATE
        .set(Mutex::new(State {
            path,
            crash_message: None,
        }))
        .is_ok()
    {
        install_panic_hook();
    }
}

/// The log file, once logging has started.
pub fn path() -> Option<PathBuf> {
    let state = STATE.get()?.lock().ok()?;
    Some(state.path.clone())
}

/// Sets the message shown when Ditto stops because of a crash.
pub fn set_crash_message(message: String) {
    if let Some(mut state) = STATE.get().and_then(|state| state.lock().ok()) {
        state.crash_message = Some(message);
    }
}

pub fn write(level: &str, message: fmt::Arguments<'_>) {
    if cfg!(debug_assertions) {
        eprintln!("{message}");
    }
    let Some(path) = path() else {
        return;
    };
    let line = format_line(SystemTime::now(), level, &message.to_string());
    // Hold the lock while writing so lines from several threads don't mix.
    let _guard = STATE.get().and_then(|state| state.lock().ok());
    append(&path, &line, MAX_SIZE);
}

fn append(path: &Path, text: &str, max_size: u64) {
    rotate(path, max_size);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(text.as_bytes());
    }
}

fn rotate(path: &Path, max_size: u64) {
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() >= max_size) {
        let _ = fs::rename(path, path.with_file_name(OLD_FILE_NAME));
    }
}

fn install_panic_hook() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("unnamed");
        let backtrace = std::backtrace::Backtrace::force_capture();
        let summary = panic_summary(info);
        write(
            "CRASH",
            format_args!("{summary} (thread {thread_name})\n{backtrace}"),
        );
        if thread_name == "main" {
            show_crash_message();
        }
        previous(info);
    }));
}

fn panic_summary(info: &PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown cause");
    match info.location() {
        Some(location) => format!(
            "{message} at {}:{}:{}",
            location.file(),
            location.line(),
            location.column()
        ),
        None => message.to_owned(),
    }
}

fn show_crash_message() {
    let message = {
        let Some(state) = STATE.get().and_then(|state| state.lock().ok()) else {
            return;
        };
        match &state.crash_message {
            Some(message) => message.clone(),
            None => format!(
                "Ditto stopped because of an error. Details were saved to {}",
                state.path.display()
            ),
        }
    };
    crate::win32::report_message(None, &message, true);
}

/// `2026-12-18 04:46:51Z ERROR message`, with every line after the first
/// indented so a multi-line message reads as one entry.
fn format_line(time: SystemTime, level: &str, message: &str) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil_from_days(days as i64);
    let mut line = format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z {level} ",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    );
    let mut lines = message.trim_end().lines();
    line.push_str(lines.next().unwrap_or_default());
    for next in lines {
        line.push_str("\r\n    ");
        line.push_str(next);
    }
    line.push_str("\r\n");
    line
}

/// Converts days since 1970-01-01 to a date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn lines_start_with_the_utc_time_and_level() {
        let time = UNIX_EPOCH + Duration::from_secs(1_797_569_211);
        assert_eq!(
            format_line(time, "ERROR", "Could not save\ncause: disk full\n"),
            "2026-12-18 04:46:51Z ERROR Could not save\r\n    cause: disk full\r\n"
        );
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    #[test]
    fn a_full_log_moves_to_the_old_file() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(FILE_NAME);
        append(&path, "first\n", 10);
        append(&path, "second\n", 10);
        assert_eq!(fs::read_to_string(&path)?, "first\nsecond\n");
        append(&path, "third\n", 10);
        assert_eq!(fs::read_to_string(&path)?, "third\n");
        assert_eq!(
            fs::read_to_string(dir.path().join(OLD_FILE_NAME))?,
            "first\nsecond\n"
        );
        Ok(())
    }
}
