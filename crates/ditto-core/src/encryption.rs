//! Optional encryption of the history database with SQLCipher.
//!
//! The app keeps one random key, protected for the Windows user, and hands
//! it to [`set_database_key`] at startup. Every connection to the history
//! database then goes through [`connect`], which uses the key when the
//! file is encrypted and opens plain files, such as older backups, as they
//! are. [`encrypt_database`] and [`decrypt_database`] convert the file in
//! place, verify the result, and keep the previous file next to it.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, OpenFlags};

use crate::maintenance::{check_integrity, check_tables, swap_database};

/// A 256-bit SQLCipher key. It never prints its bytes and is wiped when
/// dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct DatabaseKey([u8; 32]);

impl DatabaseKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The key as SQLCipher's raw key literal, `x'…'`, quoted for a PRAGMA.
    fn literal(&self) -> String {
        let hex: String = self.0.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("\"x'{hex}'\"")
    }
}

impl fmt::Debug for DatabaseKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DatabaseKey(..)")
    }
}

impl Drop for DatabaseKey {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // Volatile so the wipe is not optimized away.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
    }
}

static DATABASE_KEY: RwLock<Option<DatabaseKey>> = RwLock::new(None);

/// Sets the key every later history connection uses for encrypted files,
/// and for new history files. `None` keeps new files plain.
pub fn set_database_key(key: Option<DatabaseKey>) {
    *DATABASE_KEY
        .write()
        .unwrap_or_else(|poison| poison.into_inner()) = key;
}

fn current_key() -> Option<DatabaseKey> {
    DATABASE_KEY
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

/// Opens a history database with the key from [`set_database_key`].
pub(crate) fn connect(path: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
    connect_with(path, flags, current_key().as_ref())
}

/// Opens `path`, keyed with `key` when the file is encrypted or new. A
/// plain file opens as it is, even with a key.
pub fn connect_with(
    path: &Path,
    flags: OpenFlags,
    key: Option<&DatabaseKey>,
) -> rusqlite::Result<Connection> {
    let in_memory = path.as_os_str().is_empty() || path == Path::new(":memory:");
    if let Some(key) = key.filter(|_| !in_memory) {
        let connection = Connection::open_with_flags(path, flags)?;
        apply_key(&connection, key)?;
        match probe(&connection) {
            Ok(()) => return Ok(connection),
            Err(error) if is_not_a_database(&error) => {}
            Err(error) => return Err(error),
        }
    }
    let connection = Connection::open_with_flags(path, flags)?;
    probe(&connection)?;
    Ok(connection)
}

fn apply_key(connection: &Connection, key: &DatabaseKey) -> rusqlite::Result<()> {
    // A wrong key on a plain file is expected while probing; keep SQLCipher
    // from printing it.
    connection.execute_batch(&format!(
        "PRAGMA cipher_log_level = NONE; PRAGMA key = {};",
        key.literal()
    ))
}

fn probe(connection: &Connection) -> rusqlite::Result<()> {
    connection.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
}

fn is_not_a_database(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(ErrorCode::NotADatabase)
}

/// Whether the history file at `path` is encrypted. `None` when there is
/// no file yet or it is empty. An encrypted file that `key` can't open is
/// an error.
pub fn is_encrypted(path: &Path, key: Option<&DatabaseKey>) -> io::Result<Option<bool>> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.len() == 0 => return Ok(None),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let plain = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(io::Error::other)?;
    match probe(&plain) {
        Ok(()) => return Ok(Some(false)),
        Err(error) if is_not_a_database(&error) => {}
        Err(error) => return Err(io::Error::other(error)),
    }
    drop(plain);
    let Some(key) = key else {
        return Err(wrong_key());
    };
    let keyed = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(io::Error::other)?;
    apply_key(&keyed, key).map_err(io::Error::other)?;
    match probe(&keyed) {
        Ok(()) => Ok(Some(true)),
        Err(error) if is_not_a_database(&error) => Err(wrong_key()),
        Err(error) => Err(io::Error::other(error)),
    }
}

fn wrong_key() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "The history database is encrypted and this key can't open it",
    )
}

/// Encrypts the plain history file at `path` with `key`. No other
/// connection may be open. The previous file is kept next to it, and its
/// path returned.
pub fn encrypt_database(path: &Path, key: &DatabaseKey) -> io::Result<PathBuf> {
    convert(path, None, Some(key), "before-encryption")
}

/// Turns the encrypted history file at `path` back into a plain one. No
/// other connection may be open. The encrypted file is kept next to it,
/// and its path returned.
pub fn decrypt_database(path: &Path, key: &DatabaseKey) -> io::Result<PathBuf> {
    convert(path, Some(key), None, "before-decryption")
}

fn convert(
    path: &Path,
    from: Option<&DatabaseKey>,
    to: Option<&DatabaseKey>,
    kept_label: &str,
) -> io::Result<PathBuf> {
    let expected = from.is_some();
    if is_encrypted(path, from)? != Some(expected) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            if expected {
                "The history database is not encrypted"
            } else {
                "The history database is already encrypted"
            },
        ));
    }
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let source =
        connect_with(path, OpenFlags::SQLITE_OPEN_READ_WRITE, from).map_err(io::Error::other)?;
    source
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .map_err(io::Error::other)?;
    check_tables(&source)?;
    check_integrity(&source)?;
    let counts = row_counts(&source)?;
    let version: i64 = source
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(io::Error::other)?;

    let kept = kept_path(path, kept_label);
    vacuum_into(&source, &kept)?;

    let candidate = tempfile::NamedTempFile::new_in(directory)?.into_temp_path();
    let candidate_text = candidate.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "Invalid history database path")
    })?;
    let target_key = to.map_or_else(|| "''".to_owned(), DatabaseKey::literal);
    source
        .execute(
            &format!("ATTACH DATABASE ?1 AS converted KEY {target_key}"),
            [candidate_text],
        )
        .map_err(io::Error::other)?;
    let exported = source
        .query_row("SELECT sqlcipher_export('converted')", [], |_| Ok(()))
        .and_then(|()| {
            source.execute_batch(&format!("PRAGMA converted.user_version = {version};"))
        });
    let detached = source.execute_batch("DETACH DATABASE converted");
    exported.map_err(io::Error::other)?;
    detached.map_err(io::Error::other)?;
    drop(source);

    {
        let converted = connect_with(&candidate, OpenFlags::SQLITE_OPEN_READ_ONLY, to)
            .map_err(io::Error::other)?;
        if is_encrypted(&candidate, to)? != Some(to.is_some()) {
            return Err(io::Error::other(
                "The converted database has the wrong form",
            ));
        }
        check_tables(&converted)?;
        check_integrity(&converted)?;
        if row_counts(&converted)? != counts {
            return Err(io::Error::other(
                "The converted database lost rows; the original was left alone",
            ));
        }
    }
    fs::OpenOptions::new()
        .write(true)
        .open(&candidate)?
        .sync_all()?;
    let candidate = candidate.keep().map_err(|error| error.error)?;
    let staging = tempfile::tempdir_in(directory)?;
    let swapped = swap_database(path, &candidate, staging, |target| {
        let connection = connect_with(target, OpenFlags::SQLITE_OPEN_READ_WRITE, to)
            .map_err(io::Error::other)?;
        check_tables(&connection)?;
        if row_counts(&connection)? != counts {
            return Err(io::Error::other("The installed database lost rows"));
        }
        Ok(())
    });
    if swapped.is_err() {
        let _ = fs::remove_file(&candidate);
    }
    swapped.map(|()| kept)
}

fn row_counts(connection: &Connection) -> io::Result<(i64, i64)> {
    connection
        .query_row(
            "SELECT (SELECT count(*) FROM Main), (SELECT count(*) FROM Data)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(io::Error::other)
}

fn vacuum_into(source: &Connection, target: &Path) -> io::Result<()> {
    let text = target.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "Invalid history database path")
    })?;
    source
        .execute("VACUUM INTO ?1", [text])
        .map_err(io::Error::other)?;
    fs::OpenOptions::new().write(true).open(target)?.sync_all()
}

/// `Ditto.db` → `Ditto.db.before-encryption-1766012345`, with a number
/// added if that name is taken.
fn kept_path(path: &Path, label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let mut base = path.as_os_str().to_os_string();
    base.push(format!(".{label}-{stamp}"));
    let mut candidate = PathBuf::from(&base);
    let mut number = 2;
    while candidate.exists() {
        let mut next = base.clone();
        next.push(format!("-{number}"));
        candidate = next.into();
        number += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::History;

    fn key(byte: u8) -> DatabaseKey {
        DatabaseKey::from_bytes([byte; 32])
    }

    fn seed(path: &Path) -> rusqlite::Result<()> {
        let mut history = History::open(path)?;
        for text in ["first", "second", "third"] {
            history.capture(text)?;
        }
        Ok(())
    }

    fn texts(connection: &Connection) -> rusqlite::Result<Vec<String>> {
        let mut statement = connection.prepare("SELECT mText FROM Main ORDER BY lID")?;
        statement.query_map([], |row| row.get(0))?.collect()
    }

    #[test]
    fn key_debug_hides_the_bytes() {
        assert_eq!(format!("{:?}", key(7)), "DatabaseKey(..)");
    }

    #[test]
    fn encrypts_and_decrypts_without_losing_clips() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Ditto.db");
        seed(&path)?;
        let key = key(1);
        assert_eq!(is_encrypted(&path, None)?, Some(false));

        let kept = encrypt_database(&path, &key)?;
        assert_eq!(is_encrypted(&path, Some(&key))?, Some(true));
        assert!(is_encrypted(&path, None).is_err());
        assert!(is_encrypted(&path, Some(&self::key(2))).is_err());
        assert_eq!(is_encrypted(&kept, None)?, Some(false));
        let keyed = connect_with(&path, OpenFlags::SQLITE_OPEN_READ_ONLY, Some(&key))?;
        assert_eq!(texts(&keyed)?, ["first", "second", "third"]);
        assert!(
            !fs::read(&path)?
                .windows(6)
                .any(|window| window == b"second")
        );
        drop(keyed);
        let reopened = History::initialize(connect_with(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE,
            Some(&key),
        )?)?;
        assert_eq!(reopened.search("", 10)?.len(), 3);
        drop(reopened);

        let kept_encrypted = decrypt_database(&path, &key)?;
        assert_eq!(is_encrypted(&path, None)?, Some(false));
        assert_eq!(is_encrypted(&kept_encrypted, Some(&key))?, Some(true));
        let plain = connect_with(&path, OpenFlags::SQLITE_OPEN_READ_ONLY, None)?;
        assert_eq!(texts(&plain)?, ["first", "second", "third"]);
        Ok(())
    }

    #[test]
    fn a_key_still_opens_plain_files_and_keys_new_ones() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let plain = dir.path().join("plain.db");
        seed(&plain)?;
        let key = key(3);
        let connection = connect_with(&plain, OpenFlags::SQLITE_OPEN_READ_ONLY, Some(&key))?;
        assert_eq!(texts(&connection)?.len(), 3);

        let new = dir.path().join("new.db");
        let connection = connect_with(
            &new,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
            Some(&key),
        )?;
        connection.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")?;
        drop(connection);
        assert_eq!(is_encrypted(&new, Some(&key))?, Some(true));
        Ok(())
    }

    #[test]
    fn converting_the_wrong_way_changes_nothing() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Ditto.db");
        seed(&path)?;
        let before = fs::read(&path)?;
        assert!(decrypt_database(&path, &key(4)).is_err());
        assert_eq!(fs::read(&path)?, before);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn backups_of_an_encrypted_history_stay_encrypted() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Ditto.db");
        seed(&path)?;
        let key = key(5);
        encrypt_database(&path, &key)?;
        let connection = connect_with(&path, OpenFlags::SQLITE_OPEN_READ_WRITE, Some(&key))?;
        let backup = dir.path().join("backup.sqlite3");
        vacuum_into(&connection, &backup)?;
        assert_eq!(is_encrypted(&backup, Some(&key))?, Some(true));
        Ok(())
    }

    #[test]
    fn kept_files_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Ditto.db");
        let first = kept_path(&path, "before-encryption");
        fs::write(&first, b"x").unwrap();
        let second = kept_path(&path, "before-encryption");
        assert_ne!(first, second);
    }
}
