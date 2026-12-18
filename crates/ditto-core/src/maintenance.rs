use std::fs;
use std::io::{self, BufRead as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::bufread::MultiGzDecoder;
use rusqlite::{Connection, OpenFlags};

use crate::History;

const BACKUP_PREFIX: &str = "history-day-";
const BACKUP_SUFFIX: &str = ".sqlite3";
const AUTOMATIC_BACKUP_LIMIT: usize = 50;

impl History {
    pub fn open_working_database(path: &Path) -> io::Result<Self> {
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_file() && metadata.len() == 0 => {}
            Ok(_) => {
                let database = crate::encryption::connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                    .map_err(io::Error::other)?;
                check_tables(&database)?;
                database
                    .prepare("SELECT lID, mText, searchText, CRC, clipOrder FROM Main")
                    .map_err(io::Error::other)?;
                database
                    .prepare("SELECT lParentID, strClipBoardFormat, ooData FROM Data")
                    .map_err(io::Error::other)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let history = Self::open(path).map_err(io::Error::other)?;
        history.search("", 1).map_err(io::Error::other)?;
        history.buffer_clip(0).map_err(io::Error::other)?;
        Ok(history)
    }

    /// Restore a standalone snapshot. All connections to the target must be closed.
    pub fn restore_from(target: &Path, backup: &Path) -> io::Result<()> {
        Self::restore_with_legacy(target, backup, |_, _| {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "This backup requires the original Ditto database importer",
            ))
        })
    }

    pub fn restore_with_legacy(
        target: &Path,
        backup: &Path,
        convert_legacy: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let parent = target
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let staging = tempfile::Builder::new()
            .prefix(".ditto-restore-")
            .tempdir_in(parent)?;
        let snapshot = staging.path().join("snapshot.sqlite3");
        let mut source = io::BufReader::new(fs::File::open(backup)?);
        let mut copy = fs::File::create(&snapshot)?;
        if source.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
            io::copy(&mut MultiGzDecoder::new(source), &mut copy)?;
        } else {
            let [_, wal, _, journal] = database_files(backup);
            for journal in [wal, journal] {
                match fs::metadata(journal) {
                    Ok(metadata) if metadata.len() > 0 => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "The backup must be a standalone SQLite snapshot without an active journal",
                        ));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            io::copy(&mut source, &mut copy)?;
        }
        copy.sync_all()?;
        drop(copy);

        let original_ditto = {
            let database = open_snapshot(&snapshot)?;
            check_tables(&database)?;
            check_integrity(&database)?;
            database
                .query_row(
                    "SELECT
                        EXISTS(SELECT 1 FROM pragma_table_info('Main') WHERE name = 'lShortCut' COLLATE NOCASE)
                        AND NOT EXISTS(SELECT 1 FROM pragma_table_info('Main') WHERE name = 'searchText' COLLATE NOCASE)",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(io::Error::other)?
        };
        let candidate = if original_ditto {
            let converted = staging.path().join("converted.sqlite3");
            convert_legacy(&snapshot, &converted)?;
            check_integrity(&open_snapshot(&converted)?)?;
            converted
        } else {
            snapshot
        };
        Self::open_working_database(&candidate)?;
        fs::OpenOptions::new()
            .write(true)
            .open(&candidate)?
            .sync_all()?;

        swap_database(target, &candidate, staging, |target| {
            Self::open_working_database(target).map(drop)
        })
    }

    pub fn backup_to(&self, path: &Path) -> io::Result<()> {
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let temp = tempfile::NamedTempFile::new_in(directory)?.into_temp_path();
        let target = temp.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Invalid SQLite backup path")
        })?;
        self.0
            .execute("VACUUM INTO ?1", [target])
            .map_err(io::Error::other)?;
        fs::OpenOptions::new().write(true).open(&temp)?.sync_all()?;
        temp.persist_noclobber(path)?;
        Ok(())
    }

    pub fn backup_daily(&self, directory: &Path, now: SystemTime) -> io::Result<Option<PathBuf>> {
        let day = now
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs()
            / 86_400;
        let path = directory.join(format!("{BACKUP_PREFIX}{day}{BACKUP_SUFFIX}"));
        if path.is_file() {
            return Ok(None);
        }
        fs::create_dir_all(directory)?;
        match self.backup_to(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_file() => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
        let mut backups = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            if let Some(day) = entry
                .file_name()
                .to_str()
                .and_then(|name| {
                    name.strip_prefix(BACKUP_PREFIX)?
                        .strip_suffix(BACKUP_SUFFIX)
                })
                .and_then(|day| day.parse::<u64>().ok())
                && entry.file_name() == format!("{BACKUP_PREFIX}{day}{BACKUP_SUFFIX}").as_str()
            {
                backups.push((day, entry.path()));
            }
        }
        backups.sort_unstable();
        let excess = backups.len().saturating_sub(AUTOMATIC_BACKUP_LIMIT);
        for (_, old) in backups.into_iter().take(excess) {
            match fs::remove_file(old) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Some(path))
    }

    pub fn compact(&self) -> rusqlite::Result<()> {
        self.0.execute_batch("VACUUM")
    }

    pub fn repair(&mut self) -> io::Result<()> {
        let transaction = self.0.transaction().map_err(io::Error::other)?;
        transaction
            .execute_batch("REINDEX")
            .map_err(io::Error::other)?;
        let integrity: String = transaction
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .map_err(io::Error::other)?;
        if integrity != "ok" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, integrity));
        }
        let broken_reference = transaction
            .prepare("PRAGMA foreign_key_check")
            .and_then(|mut statement| statement.exists([]))
            .map_err(io::Error::other)?;
        if broken_reference {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Clipboard history has invalid foreign-key references",
            ));
        }
        transaction.commit().map_err(io::Error::other)
    }
}

fn open_snapshot(path: &Path) -> io::Result<Connection> {
    crate::encryption::connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(io::Error::other)
}

pub(crate) fn check_tables(database: &Connection) -> io::Result<()> {
    let tables: u32 = database
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND lower(name) IN ('main', 'data')",
            [],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    if tables != 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The database does not contain Ditto history tables",
        ));
    }
    Ok(())
}

pub(crate) fn check_integrity(database: &Connection) -> io::Result<()> {
    let integrity: String = database
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(io::Error::other)?;
    if integrity != "ok" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, integrity));
    }
    if database
        .prepare("PRAGMA foreign_key_check")
        .and_then(|mut statement| statement.exists([]))
        .map_err(io::Error::other)?
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Clipboard history has invalid foreign-key references",
        ));
    }
    Ok(())
}

fn database_files(path: &Path) -> [PathBuf; 4] {
    ["", "-wal", "-shm", "-journal"].map(|suffix| {
        let mut file = path.as_os_str().to_os_string();
        file.push(suffix);
        file.into()
    })
}

pub(crate) fn swap_database(
    target: &Path,
    candidate: &Path,
    staging: tempfile::TempDir,
    verify: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let files = database_files(target);
    let originals = database_files(&staging.path().join("previous.sqlite3"));
    let mut saved = Vec::new();
    let mut installed = false;
    let result = (|| {
        for (file, original) in files.iter().zip(&originals) {
            match fs::symlink_metadata(file) {
                Ok(metadata) if !metadata.is_file() => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Database path is not a regular file",
                    ));
                }
                Ok(_) => {
                    fs::rename(file, original)?;
                    saved.push((file, original));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        fs::rename(candidate, target)?;
        installed = true;
        verify(target)
    })();
    if let Err(error) = result {
        let mut rollback_error = None;
        if installed {
            for file in &files {
                match fs::remove_file(file) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        rollback_error.get_or_insert(error);
                    }
                }
            }
        }
        for (file, original) in saved.into_iter().rev() {
            if let Err(error) = fs::rename(original, file) {
                rollback_error.get_or_insert(error);
            }
        }
        if let Some(rollback_error) = rollback_error {
            let recovery_folder = staging.keep();
            return Err(io::Error::other(format!(
                "{error}; rollback failed: {rollback_error}. Recovery files: {}",
                recovery_folder.display()
            )));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{Format, Formats, ROOT_GROUP_ID};

    #[test]
    fn restore_replaces_history_and_removes_previous_sidecars()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("working.db");
        let backup = dir.path().join("backup.sqlite3");
        let mut history = History::open(&target)?;
        history.capture("old")?;
        drop(history);
        let mut history = History::open(":memory:")?;
        history.capture("restored")?;
        history.backup_to(&backup)?;
        for sidecar in &database_files(&target)[1..3] {
            fs::write(sidecar, b"old WAL files")?;
        }
        History::restore_from(&target, &backup)?;
        assert_eq!(
            History::open(&target)?.search("", 10)?[0].preview,
            "restored"
        );
        assert!(
            database_files(&target)[1..]
                .iter()
                .all(|file| !file.exists())
        );
        assert!(backup.is_file());
        Ok(())
    }

    #[test]
    fn restore_rejects_invalid_backups_without_touching_original()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("working.db");
        let backup = dir.path().join("backup.sqlite3");
        let mut history = History::open(&target)?;
        history.capture("old")?;
        drop(history);
        let original = fs::read(&target)?;
        fs::write(&backup, b"not a SQLite database")?;
        assert!(History::restore_from(&target, &backup).is_err());
        fs::remove_file(&backup)?;
        Connection::open(&backup)?.execute_batch("CREATE TABLE Other (id INTEGER);")?;
        assert!(History::restore_from(&target, &backup).is_err());
        fs::remove_file(&backup)?;
        let snapshot = History::open(&backup)?;
        snapshot.0.execute_batch(
            "PRAGMA foreign_keys = OFF; INSERT INTO Data VALUES (42, 'text', X'00');",
        )?;
        drop(snapshot);
        assert!(History::restore_from(&target, &backup).is_err());
        assert_eq!(fs::read(&target)?, original);
        Ok(())
    }

    #[test]
    fn failed_verification_restores_database_and_sidecars() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("working.db");
        let files = database_files(&target);
        for (file, bytes) in files.iter().zip([b"old", b"wal", b"shm", b"jrn"]) {
            fs::write(file, bytes)?;
        }
        let staging = tempfile::tempdir_in(dir.path())?;
        let candidate = staging.path().join("replacement");
        fs::write(&candidate, b"new")?;
        let error = swap_database(&target, &candidate, staging, |path| {
            assert_eq!(fs::read(path)?, b"new");
            fs::write(&files[1], b"replacement sidecar")?;
            Err(io::Error::other("verification failed"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "verification failed");
        for (file, bytes) in files.iter().zip([b"old", b"wal", b"shm", b"jrn"]) {
            assert_eq!(fs::read(file)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn restore_accepts_a_gzipped_empty_snapshot_into_a_new_path()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("new.db");
        let snapshot = dir.path().join("empty.sqlite3");
        let backup = dir.path().join("backup.zdb");
        History::open(":memory:")?.backup_to(&snapshot)?;
        let mut compressed = flate2::write::GzEncoder::new(
            fs::File::create(&backup)?,
            flate2::Compression::default(),
        );
        io::copy(&mut fs::File::open(snapshot)?, &mut compressed)?;
        compressed.finish()?;
        History::restore_from(&target, &backup)?;
        assert!(History::open(&target)?.is_empty()?);
        Ok(())
    }

    #[test]
    fn restores_a_gzipped_original_ditto_backup_without_merging()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("working.db");
        let legacy = dir.path().join("Ditto.db");
        let backup = dir.path().join("original.zdb");
        History::open(&target)?.capture("current")?;
        Connection::open(&legacy)?.execute_batch(
            "CREATE TABLE Main (lID INTEGER PRIMARY KEY, lDate INTEGER, mText TEXT,
                                lShortCut INTEGER, bIsGroup INTEGER, lParentID INTEGER);
             CREATE TABLE Data (lID INTEGER PRIMARY KEY, lParentID INTEGER,
                                strClipBoardFormat TEXT, ooData BLOB);
             INSERT INTO Main VALUES (1, 1, 'original', 0, 0, -1);
             INSERT INTO Data VALUES (1, 1, 'CF_UNICODETEXT', X'6F006C0064000000');",
        )?;
        let mut compressed = flate2::write::GzEncoder::new(
            fs::File::create(&backup)?,
            flate2::Compression::default(),
        );
        io::copy(&mut fs::File::open(legacy)?, &mut compressed)?;
        compressed.finish()?;
        History::restore_with_legacy(&target, &backup, |source, destination| {
            History::open(destination)
                .map_err(io::Error::other)?
                .import_legacy(source, |_, _| unreachable!(), |_| None)
                .map(drop)
                .map_err(io::Error::other)
        })?;
        let history = History::open(&target)?;
        let clips = history.search("", 10)?;
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].preview, "original");
        assert_eq!(history.text(clips[0].id)?.as_deref(), Some("old"));
        Ok(())
    }

    #[test]
    fn snapshot_includes_uncheckpointed_changes_and_is_not_overwritten()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut history = History::open(dir.path().join("history.sqlite3"))?;
        history
            .0
            .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0")?;
        history.capture("in WAL")?;
        let backup = dir.path().join("bäckup.sqlite3");
        history.backup_to(&backup)?;
        history.capture("after backup")?;
        assert_eq!(
            history.backup_to(&backup).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let saved = History::open(&backup)?;
        let row = &saved.search("", 10)?[0];
        assert_eq!(row.preview, "in WAL");
        assert_eq!(saved.text(row.id)?.as_deref(), Some("in WAL"));
        assert!(saved.search("after backup", 10)?.is_empty());
        Ok(())
    }

    #[test]
    fn daily_backup_runs_once_and_rotates_only_automatic_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let history = History::open(":memory:")?;
        let manual = dir.path().join("manual.sqlite3");
        history.backup_to(&manual)?;
        for day in 0..AUTOMATIC_BACKUP_LIMIT {
            fs::write(dir.path().join(format!("history-day-{day}.sqlite3")), [])?;
        }
        let now = UNIX_EPOCH + Duration::from_secs(AUTOMATIC_BACKUP_LIMIT as u64 * 86_400);
        let path = history.backup_daily(dir.path(), now)?.unwrap();
        assert!(path.is_file());
        assert_eq!(history.backup_daily(dir.path(), now)?, None);
        assert!(!dir.path().join("history-day-0.sqlite3").exists());
        assert!(dir.path().join("history-day-1.sqlite3").exists());
        assert!(manual.exists());
        Ok(())
    }

    #[test]
    fn compact_reclaims_deleted_pages_and_repair_checks_remaining_data()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut history = History::open(":memory:")?;
        history.capture_formats(
            &Formats::from([(Format::Dib, vec![42; 128 * 1024])]),
            "large",
            None,
        )?;
        history.capture("keep")?;
        assert_eq!(history.prune(Some(1), None)?, 1);
        let free = || {
            history
                .0
                .query_row("PRAGMA freelist_count", [], |row| row.get::<_, u32>(0))
        };
        assert!(free()? > 0);
        history.compact()?;
        assert_eq!(free()?, 0);
        history.repair()?;
        assert_eq!(history.search("", 10)?[0].preview, "keep");
        history.0.execute_batch(
            "PRAGMA foreign_keys = OFF; INSERT INTO Data VALUES (9999, 'CF_UNICODETEXT', x'61');",
        )?;
        assert_eq!(
            history.repair().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        Ok(())
    }

    #[test]
    fn original_retention_counts_before_expiring_and_keeps_protected_clips() -> rusqlite::Result<()>
    {
        let mut history = History::open(":memory:")?;
        let group = history.create_group("Archive", ROOT_GROUP_ID)?;
        for name in [
            "grouped",
            "sticky",
            "do not delete",
            "over count",
            "expired",
        ] {
            history.capture(name)?;
        }
        let find =
            |history: &History, text| Ok::<_, rusqlite::Error>(history.search(text, 10)?[0].id);
        let grouped = find(&history, "grouped")?;
        history.move_to_group(grouped, group)?;
        let sticky = find(&history, "sticky")?;
        history.make_top_sticky(sticky, ROOT_GROUP_ID)?;
        history.0.execute_batch(
            "UPDATE Main SET lDate = 1 WHERE mText != 'over count';
             UPDATE Main SET retentionProtected = 1 WHERE mText = 'do not delete';",
        )?;
        assert_eq!(history.prune_at(None, Some(0), 86_402)?, 0);
        assert_eq!(history.prune_at(Some(1), Some(1), 86_402)?, 2);
        for name in ["grouped", "sticky", "do not delete"] {
            assert_eq!(history.search(name, 10)?.len(), 1);
        }
        assert!(history.search("over count", 10)?.is_empty());
        assert!(history.search("expired", 10)?.is_empty());
        let grouped = history.search_in_group(group, "", 10)?;
        assert_eq!(grouped[0].preview, "grouped");
        Ok(())
    }

    #[test]
    fn deliberate_delete_removes_selected_payloads_even_when_protected() -> rusqlite::Result<()> {
        let mut history = History::open(":memory:")?;
        let group = history.create_group("group", ROOT_GROUP_ID)?;
        for name in ["protected", "second", "unselected"] {
            history.capture(name)?;
        }
        let protected = history.search("protected", 1)?[0].id;
        let second = history.search("second", 1)?[0].id;
        history.move_to_group(protected, group)?;
        assert_eq!(
            history.set_retention_protection(&[protected, second, group], true)?,
            2
        );
        assert!(history.search("protected", 1)?[0].retention_protected);
        assert_eq!(history.prune_at(Some(0), None, 0)?, 1);
        history.capture("unselected")?;
        assert_eq!(
            history.delete_clips(&[protected, second, group, second, -99])?,
            2
        );
        assert!(history.formats(protected)?.is_empty());
        assert!(history.formats(second)?.is_empty());
        assert!(history.group(group)?.is_some());
        assert_eq!(history.search("unselected", 1)?.len(), 1);
        Ok(())
    }

    #[test]
    fn clearing_quick_properties_and_deleting_unused_clips() -> rusqlite::Result<()> {
        use crate::{ClipShortcut, Format, Formats, Hotkey};
        let mut history = History::open(":memory:")?;
        let group = history.create_group("Archive", ROOT_GROUP_ID)?;
        let names = [
            "grouped",
            "sticky",
            "protected",
            "local",
            "global",
            "starred",
            "unused",
        ];
        for name in names {
            history.capture(name)?;
        }
        let [grouped, sticky, protected, local, global, starred, unused] =
            names.map(|name| history.search(name, 1).unwrap()[0].id);
        history.move_to_group(grouped, group)?;
        history.make_top_sticky(sticky, ROOT_GROUP_ID)?;
        history.set_retention_protection(&[protected], true)?;
        history.toggle_starred(starred)?;
        let buffered = Formats::from([(Format::UnicodeText, b"buffered".to_vec())]);
        history.capture_to_buffer(0, &buffered, "buffered", None)?;
        let local_key = Hotkey::default();
        let global_key = Hotkey {
            vk: b'G'.into(),
            ..local_key
        };
        for (id, hotkey, global) in [(local, local_key, false), (global, global_key, true)] {
            history.set_clip_shortcut(id, Some(ClipShortcut { hotkey, global }))?;
            history.set_quick_paste_text(id, "trigger")?;
        }
        history.set_quick_paste_text(unused, "trigger")?;
        assert_eq!(history.delete_unused_clips()?, 1);
        assert!(history.formats(unused)?.is_empty());
        assert!(history.group(group)?.is_some());
        assert!(history.buffer_clip(0)?.is_some());
        assert!(history.search("protected", 1)?[0].retention_protected);
        assert_eq!(history.remove_quick_paste_text(&[local, global])?, 2);
        assert_eq!(history.clip_search_metadata(local)?, Some((false, None)));
        assert_eq!(history.clip_search_metadata(global)?, Some((false, None)));
        assert_eq!(history.clip_for_local_shortcut(local_key)?, Some(local));
        assert_eq!(history.remove_clip_shortcuts(&[local, global])?, 2);
        assert_eq!(history.clip_for_local_shortcut(local_key)?, None);
        assert!(history.clip_shortcuts(true)?.is_empty());
        assert_eq!(history.set_retention_protection(&[protected], false)?, 1);
        assert!(!history.search("protected", 1)?[0].retention_protected);
        assert_eq!(history.delete_unused_clips()?, 3);
        assert_eq!(history.delete_unused_clips()?, 0);
        Ok(())
    }

    #[test]
    fn keep_order_paste_refreshes_all_selected_clips_without_moving_them() -> rusqlite::Result<()> {
        let mut history = History::open(":memory:")?;
        for name in ["older selected", "untouched", "newer selected"] {
            history.capture(name)?;
        }
        let rows = history.search("", 10)?;
        history.0.execute("UPDATE Main SET lDate = 1", [])?;
        history.record_paste(&[rows[0].id, rows[2].id])?;
        assert_eq!(history.search("", 10)?, rows);
        assert_eq!(history.prune_at(None, Some(1), 86_402)?, 1);
        assert_eq!(history.search("", 10)?, [rows[0].clone(), rows[2].clone()]);
        Ok(())
    }
}
