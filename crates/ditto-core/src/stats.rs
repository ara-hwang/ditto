//! Copy and paste counters for the Stats options page.
//!
//! Original Ditto keeps an odometer (counts since it was first used) and a
//! trip odometer (counts since the last reset). They live outside the clip
//! database, so switching databases keeps them, as in the original.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counters {
    pub total_copies: u64,
    pub total_pastes: u64,
    /// When the odometer started, in seconds since the Unix epoch.
    pub total_since: Option<i64>,
    pub trip_copies: u64,
    pub trip_pastes: u64,
    /// When the trip odometer started, in seconds since the Unix epoch.
    pub trip_since: Option<i64>,
}

impl Counters {
    fn start(&mut self, now: i64) {
        self.total_since.get_or_insert(now);
        self.trip_since.get_or_insert(now);
    }

    pub fn add_copies(&mut self, count: u64, now: i64) {
        if count == 0 {
            return;
        }
        self.start(now);
        self.total_copies = self.total_copies.saturating_add(count);
        self.trip_copies = self.trip_copies.saturating_add(count);
    }

    pub fn add_paste(&mut self, now: i64) {
        self.start(now);
        self.total_pastes = self.total_pastes.saturating_add(1);
        self.trip_pastes = self.trip_pastes.saturating_add(1);
    }

    /// Clears the trip odometer; it starts again with the next copy or paste.
    pub fn reset_trip(&mut self) {
        self.trip_copies = 0;
        self.trip_pastes = 0;
        self.trip_since = None;
    }

    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let data = match fs::read(path) {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        serde_json::from_slice(&data)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer_pretty(&mut temp, self)?;
        temp.write_all(b"\n")?;
        temp.persist(path)?;
        Ok(())
    }
}

/// Splits a duration into whole days, hours and minutes, as original Ditto
/// shows the time since it started ("D.H.M").
pub fn days_hours_minutes(seconds: i64) -> (i64, i64, i64) {
    let minutes = seconds.max(0) / 60;
    (minutes / (24 * 60), minutes / 60 % 24, minutes % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_track_the_odometer_and_the_trip() -> io::Result<()> {
        let mut counters = Counters::default();
        counters.add_copies(0, 5);
        assert_eq!(counters, Counters::default());
        counters.add_copies(2, 100);
        counters.add_paste(200);
        assert_eq!(counters.total_since, Some(100));
        assert_eq!(counters.trip_since, Some(100));
        counters.reset_trip();
        assert_eq!((counters.trip_copies, counters.trip_pastes), (0, 0));
        assert_eq!(counters.trip_since, None);
        counters.add_paste(300);
        assert_eq!(
            counters,
            Counters {
                total_copies: 2,
                total_pastes: 2,
                total_since: Some(100),
                trip_copies: 0,
                trip_pastes: 1,
                trip_since: Some(300),
            }
        );

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("stats.json");
        assert_eq!(Counters::load(&path)?, Counters::default());
        counters.save(&path)?;
        assert_eq!(Counters::load(&path)?, counters);
        fs::write(&path, b"{\"total_copies\": 7}")?;
        assert_eq!(Counters::load(&path)?.total_copies, 7);
        fs::write(&path, b"not json")?;
        assert!(Counters::load(&path).is_err());
        Ok(())
    }

    #[test]
    fn time_since_start_reads_as_days_hours_minutes() {
        assert_eq!(days_hours_minutes(-5), (0, 0, 0));
        assert_eq!(days_hours_minutes(59), (0, 0, 0));
        assert_eq!(
            days_hours_minutes(2 * 86_400 + 3 * 3_600 + 4 * 60 + 9),
            (2, 3, 4)
        );
    }
}
