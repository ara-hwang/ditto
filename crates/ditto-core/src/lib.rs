use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Result, params};

#[derive(Debug, PartialEq, Eq)]
pub struct Clip {
    pub id: i64,
    pub preview: String,
}

pub struct History(Connection);

impl History {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::initialize(Connection::open(path)?)
    }

    fn initialize(connection: Connection) -> Result<Self> {
        connection.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS Main (
                lID INTEGER PRIMARY KEY,
                mText TEXT NOT NULL,
                searchText TEXT NOT NULL,
                CRC INTEGER NOT NULL,
                clipOrder INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS main_crc ON Main(CRC);
             CREATE INDEX IF NOT EXISTS main_order ON Main(clipOrder DESC);
             CREATE TABLE IF NOT EXISTS Data (
                lParentID INTEGER PRIMARY KEY REFERENCES Main(lID) ON DELETE CASCADE,
                strClipBoardFormat TEXT NOT NULL,
                ooData BLOB NOT NULL
             );",
        )?;
        Ok(Self(connection))
    }

    pub fn capture(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }

        let data = text.as_bytes();
        let crc = crc32fast::hash(data);
        let transaction = self.0.transaction()?;
        let existing: Option<i64> = transaction
            .query_row(
                "SELECT m.lID FROM Main m JOIN Data d ON d.lParentID = m.lID
                 WHERE m.CRC = ?1 AND d.ooData = ?2",
                params![crc, data],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            transaction.execute(
                "UPDATE Main SET clipOrder = (SELECT COALESCE(MAX(clipOrder), 0) + 1 FROM Main)
                 WHERE lID = ?1",
                [id],
            )?;
        } else {
            let mut chars = text.chars();
            let mut preview: String = chars.by_ref().take(160).collect();
            if chars.next().is_some() {
                preview.push('…');
            }
            transaction.execute(
                "INSERT INTO Main(mText, searchText, CRC, clipOrder)
                 VALUES (?1, ?2, ?3, (SELECT COALESCE(MAX(clipOrder), 0) + 1 FROM Main))",
                params![preview, text.to_lowercase(), crc],
            )?;
            transaction.execute(
                "INSERT INTO Data(lParentID, strClipBoardFormat, ooData)
                 VALUES (?1, 'CF_UNICODETEXT', ?2)",
                params![transaction.last_insert_rowid(), data],
            )?;
        }
        transaction.commit()
    }

    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<Clip>> {
        self.0
            .prepare_cached(
                "SELECT lID, mText FROM Main WHERE instr(searchText, ?1) > 0
                 ORDER BY clipOrder DESC LIMIT ?2",
            )?
            .query_map(params![query.to_lowercase(), limit], |row| {
                Ok(Clip {
                    id: row.get(0)?,
                    preview: row.get(1)?,
                })
            })?
            .collect()
    }

    pub fn text(&self, id: i64) -> Result<Option<String>> {
        self.0
            .query_row(
                "SELECT ooData FROM Data WHERE lParentID = ?1",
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
}
