use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Result, TransactionBehavior, params};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Format {
    UnicodeText,
    Rtf,
    FileDrop,
    Dib,
    Html,
    Png,
}

impl Format {
    pub const ALL: [Self; 6] = [
        Self::UnicodeText,
        Self::Rtf,
        Self::FileDrop,
        Self::Dib,
        Self::Html,
        Self::Png,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::UnicodeText => "CF_UNICODETEXT",
            Self::Rtf => "Rich Text Format",
            Self::FileDrop => "CF_HDROP",
            Self::Dib => "CF_DIB",
            Self::Html => "HTML Format",
            Self::Png => "PNG",
        }
    }
}

pub type Formats = BTreeMap<Format, Vec<u8>>;

#[derive(Debug, PartialEq, Eq)]
pub struct Clip {
    pub id: i64,
    pub preview: String,
    pub thumbnail: Option<Vec<u8>>,
}

pub struct History(Connection);

impl History {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::initialize(Connection::open(path)?)
    }

    fn initialize(mut connection: Connection) -> Result<Self> {
        connection.pragma_update(None, "foreign_keys", true)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version == 0 {
            let phase_one: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'Main')",
                [],
                |row| row.get(0),
            )?;
            if phase_one {
                transaction.execute_batch(
                    "ALTER TABLE Main ADD COLUMN thumbnail BLOB;
                     ALTER TABLE Data RENAME TO PhaseOneData;",
                )?;
            }
            transaction.execute_batch(
                "CREATE TABLE IF NOT EXISTS Main (
                lID INTEGER PRIMARY KEY,
                mText TEXT NOT NULL,
                searchText TEXT NOT NULL,
                CRC INTEGER NOT NULL,
                clipOrder INTEGER NOT NULL,
                thumbnail BLOB
             );
             CREATE INDEX IF NOT EXISTS main_crc ON Main(CRC);
             CREATE INDEX IF NOT EXISTS main_order ON Main(clipOrder DESC);
             CREATE TABLE Data (
                lParentID INTEGER NOT NULL REFERENCES Main(lID) ON DELETE CASCADE,
                strClipBoardFormat TEXT NOT NULL,
                ooData BLOB NOT NULL,
                PRIMARY KEY (lParentID, strClipBoardFormat)
             );",
            )?;
            if phase_one {
                transaction.execute_batch(
                    "INSERT INTO Data SELECT lParentID, strClipBoardFormat, ooData FROM PhaseOneData;
                     DROP TABLE PhaseOneData;",
                )?;
            }
            transaction.pragma_update(None, "user_version", 1)?;
        }
        transaction.commit()?;
        Ok(Self(connection))
    }

    pub fn capture(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }

        self.capture_formats(
            &Formats::from([(Format::UnicodeText, text.as_bytes().to_vec())]),
            text,
            None,
        )
    }

    pub fn capture_formats(
        &mut self,
        formats: &Formats,
        description: &str,
        thumbnail: Option<&[u8]>,
    ) -> Result<()> {
        if formats.is_empty() {
            return Ok(());
        }

        let crc = format_crc(formats);
        let transaction = self.0.transaction()?;
        let existing = {
            let mut statement =
                transaction.prepare_cached("SELECT lID FROM Main WHERE CRC = ?1")?;
            let ids = statement.query_map([crc], |row| row.get(0))?;
            let mut existing = None;
            for id in ids {
                let id = id?;
                if load_formats(&transaction, id)? == *formats {
                    existing = Some(id);
                    break;
                }
            }
            existing
        };
        if let Some(id) = existing {
            transaction.execute(
                "UPDATE Main SET clipOrder = (SELECT COALESCE(MAX(clipOrder), 0) + 1 FROM Main)
                 WHERE lID = ?1",
                [id],
            )?;
        } else {
            let mut chars = description.chars();
            let mut preview: String = chars.by_ref().take(160).collect();
            if chars.next().is_some() {
                preview.push('…');
            }
            transaction.execute(
                "INSERT INTO Main(mText, searchText, CRC, thumbnail, clipOrder)
                 VALUES (?1, ?2, ?3, ?4, (SELECT COALESCE(MAX(clipOrder), 0) + 1 FROM Main))",
                params![preview, description.to_lowercase(), crc, thumbnail],
            )?;
            let id = transaction.last_insert_rowid();
            let mut statement = transaction.prepare_cached(
                "INSERT INTO Data(lParentID, strClipBoardFormat, ooData) VALUES (?1, ?2, ?3)",
            )?;
            for (&format, data) in formats {
                statement.execute(params![id, format.name(), data])?;
            }
        }
        transaction.commit()
    }

    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<Clip>> {
        self.0
            .prepare_cached(
                "SELECT lID, mText, thumbnail FROM Main WHERE instr(searchText, ?1) > 0
                 ORDER BY clipOrder DESC LIMIT ?2",
            )?
            .query_map(params![query.to_lowercase(), limit], |row| {
                Ok(Clip {
                    id: row.get(0)?,
                    preview: row.get(1)?,
                    thumbnail: row.get(2)?,
                })
            })?
            .collect()
    }

    pub fn text(&self, id: i64) -> Result<Option<String>> {
        self.0
            .query_row(
                "SELECT ooData FROM Data WHERE lParentID = ?1 AND strClipBoardFormat = 'CF_UNICODETEXT'",
                [id],
                |row| {
                    let bytes: Vec<u8> = row.get(0)?;
                    String::from_utf8(bytes).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Blob,
                            Box::new(error),
                        )
                    })
                },
            )
            .optional()
    }

    pub fn formats(&self, id: i64) -> Result<Formats> {
        load_formats(&self.0, id)
    }
}

fn format_crc(formats: &Formats) -> u32 {
    if formats.len() == 1
        && let Some(text) = formats.get(&Format::UnicodeText)
    {
        return crc32fast::hash(text);
    }
    let mut crc = crc32fast::Hasher::new();
    for (&format, data) in formats {
        crc.update(format.name().as_bytes());
        crc.update(&[0]);
        crc.update(&(data.len() as u64).to_le_bytes());
        crc.update(data);
    }
    crc.finalize()
}

fn load_formats(connection: &Connection, id: i64) -> Result<Formats> {
    let mut statement = connection
        .prepare_cached("SELECT strClipBoardFormat, ooData FROM Data WHERE lParentID = ?1")?;
    let mut rows = statement.query([id])?;
    let mut formats = Formats::new();
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        if let Some(format) = Format::ALL.into_iter().find(|format| format.name() == name) {
            formats.insert(format, row.get(1)?);
        }
    }
    Ok(formats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_and_bumps_duplicate_to_front_without_changing_its_id() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let mut history = History::open(&path)?;
        history.capture("first")?;
        let first_id = history.search("", 10)?[0].id;
        history.capture("second")?;
        assert_eq!(history.search("", 10)?[0].preview, "second");
        history.capture("first")?;
        drop(history);

        let history = History::open(&path)?;
        let results = history.search("", 10)?;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].id, first_id);
        assert_eq!(history.text(first_id)?.as_deref(), Some("first"));
        Ok(())
    }

    #[test]
    fn searches_full_text_with_literal_unicode_substrings() -> Result<()> {
        let mut history = History::open(":memory:")?;
        let text = format!("{}\nÉlan 100%_🚀", "x".repeat(180));
        history.capture(&text)?;
        history.capture("100xyz")?;
        history.capture("")?;

        let results = history.search("élan 100%_", 10)?;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].preview.chars().count(), 161);
        assert_eq!(history.text(results[0].id)?.as_deref(), Some(text.as_str()));
        assert!(history.search("100_", 10)?.is_empty());
        assert_eq!(history.search("", 10)?.len(), 2);
        assert_eq!(history.search("", 1)?.len(), 1);
        Ok(())
    }

    #[test]
    fn equal_crc_does_not_merge_different_text() -> Result<()> {
        let mut history = History::open(":memory:")?;
        history.capture("different")?;
        history
            .0
            .execute("UPDATE Main SET CRC = ?1", [crc32fast::hash(b"original")])?;
        history.capture("original")?;
        assert_eq!(history.search("", 10)?.len(), 2);
        Ok(())
    }

    #[test]
    fn migrates_phase_one_history_without_changing_clip_ids_or_order() -> Result<()> {
        let old = Connection::open_in_memory()?;
        old.execute_batch(
            "CREATE TABLE Main (lID INTEGER PRIMARY KEY, mText TEXT NOT NULL,
                 searchText TEXT NOT NULL, CRC INTEGER NOT NULL, clipOrder INTEGER NOT NULL);
             CREATE TABLE Data (
                 lParentID INTEGER PRIMARY KEY REFERENCES Main(lID) ON DELETE CASCADE,
                 strClipBoardFormat TEXT NOT NULL, ooData BLOB NOT NULL);
             INSERT INTO Main VALUES (42, 'legacy', 'legacy', 0, 2), (51, 'newer', 'newer', 0, 3);
             INSERT INTO Data VALUES
                 (42, 'CF_UNICODETEXT', CAST('legacy' AS BLOB)),
                 (51, 'CF_UNICODETEXT', CAST('newer' AS BLOB));",
        )?;
        old.execute(
            "UPDATE Main SET CRC = ?1 WHERE lID = 42",
            [crc32fast::hash(b"legacy")],
        )?;
        let mut history = History::initialize(old)?;
        assert_eq!(history.search("", 10)?[0].id, 51);
        assert_eq!(
            history.formats(42)?,
            Formats::from([(Format::UnicodeText, b"legacy".to_vec())])
        );
        history.capture("legacy")?;
        let results = history.search("", 10)?;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].id, 42);
        assert_eq!(results[0].thumbnail, None);
        Ok(())
    }

    #[test]
    fn persists_all_formats_and_uses_the_full_payload_to_deduplicate() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let mut history = History::open(&path)?;
        let formats = Formats::from([
            (Format::UnicodeText, b"same text".to_vec()),
            (Format::Html, b"<b>same text</b>\0".to_vec()),
            (Format::Rtf, br"{\rtf1 same text}".to_vec()),
            (Format::Png, vec![137, 80, 78, 71]),
            (Format::Dib, vec![40, 0, 0, 0]),
            (Format::FileDrop, vec![20, 0, 0, 0]),
        ]);
        history.capture_formats(&formats, "same text", Some(b"thumb"))?;
        let id = history.search("", 10)?[0].id;
        let mut changed = formats.clone();
        changed.insert(Format::Html, b"<i>same text</i>\0".to_vec());
        history.capture_formats(&changed, "same text", None)?;
        history.capture("same text")?;
        history.capture_formats(&formats, "same text", Some(b"thumb"))?;
        drop(history);

        let history = History::open(&path)?;
        let results = history.search("SAME TEXT", 10)?;
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].id, id);
        assert_eq!(results[0].thumbnail.as_deref(), Some(b"thumb".as_slice()));
        assert_eq!(history.formats(id)?, formats);
        assert_eq!(history.formats(results[2].id)?, changed);
        Ok(())
    }
}
