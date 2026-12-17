use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, Error, OptionalExtension, Result, Row, TransactionBehavior, params};

pub const ROOT_GROUP_ID: i64 = -1;

const GROUP_SUBTREE: &str = "WITH RECURSIVE subtree(id) AS (
    SELECT lID FROM Main WHERE lID = ?1 AND bIsGroup = 1
    UNION
    SELECT Main.lID FROM Main JOIN subtree ON Main.lParentID = subtree.id
    WHERE Main.bIsGroup = 1
)";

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    pub id: i64,
    pub preview: String,
    pub thumbnail: Option<Vec<u8>>,
    pub is_group: bool,
    pub parent_id: i64,
    pub is_sticky: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub id: i64,
    pub name: String,
    pub parent_id: i64,
}

fn read_group(row: &Row<'_>) -> Result<Group> {
    Ok(Group {
        id: row.get(0)?,
        name: row.get(1)?,
        parent_id: row.get(2)?,
    })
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
        let phase_one = version == 0
            && transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'Main')",
                [],
                |row| row.get::<_, bool>(0),
            )?;
        if version == 0 {
            if phase_one {
                transaction.execute_batch(
                    "ALTER TABLE Main ADD COLUMN thumbnail BLOB;
                     ALTER TABLE Data RENAME TO PhaseOneData;",
                )?;
            }
            let group_columns = if phase_one {
                ""
            } else {
                ", bIsGroup INTEGER NOT NULL DEFAULT 0,
                   lParentID INTEGER NOT NULL DEFAULT -1,
                   stickyClipOrder INTEGER,
                   stickyClipGroupOrder INTEGER"
            };
            transaction.execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS Main (
                lID INTEGER PRIMARY KEY,
                mText TEXT NOT NULL,
                searchText TEXT NOT NULL,
                CRC INTEGER NOT NULL,
                clipOrder INTEGER NOT NULL,
                thumbnail BLOB{group_columns}
             );
             CREATE INDEX IF NOT EXISTS main_crc ON Main(CRC);
             CREATE INDEX IF NOT EXISTS main_order ON Main(clipOrder DESC);
             CREATE TABLE Data (
                lParentID INTEGER NOT NULL REFERENCES Main(lID) ON DELETE CASCADE,
                strClipBoardFormat TEXT NOT NULL,
                ooData BLOB NOT NULL,
                PRIMARY KEY (lParentID, strClipBoardFormat)
             );"
            ))?;
            if phase_one {
                transaction.execute_batch(
                    "INSERT INTO Data SELECT lParentID, strClipBoardFormat, ooData FROM PhaseOneData;
                     DROP TABLE PhaseOneData;",
                )?;
            }
        }
        if phase_one || version == 1 {
            transaction.execute_batch(
                "ALTER TABLE Main ADD COLUMN bIsGroup INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE Main ADD COLUMN lParentID INTEGER NOT NULL DEFAULT -1;
                 ALTER TABLE Main ADD COLUMN stickyClipOrder INTEGER;
                 ALTER TABLE Main ADD COLUMN stickyClipGroupOrder INTEGER;",
            )?;
        }
        if version < 2 {
            transaction.execute_batch(
                "CREATE INDEX main_root_sticky
                     ON Main(lParentID, bIsGroup, stickyClipOrder DESC, clipOrder DESC);
                 CREATE INDEX main_group_sticky
                     ON Main(lParentID, bIsGroup, stickyClipGroupOrder DESC, clipOrder DESC);",
            )?;
            transaction.pragma_update(None, "user_version", 2)?;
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
            let mut statement = transaction
                .prepare_cached("SELECT lID FROM Main WHERE CRC = ?1 AND bIsGroup = 0")?;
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
        self.search_in_group(ROOT_GROUP_ID, query, limit)
    }

    pub fn search_in_group(&self, group_id: i64, query: &str, limit: u32) -> Result<Vec<Clip>> {
        let sticky = sticky_column(group_id)?;
        let parent = (group_id != ROOT_GROUP_ID || query.is_empty()).then_some(group_id);
        let scope = if parent.is_some() {
            "lParentID = ?3"
        } else {
            "?3 IS NULL"
        };
        self.0
            .prepare_cached(&format!(
                "SELECT lID, mText, thumbnail, bIsGroup, lParentID, {sticky} IS NOT NULL
                 FROM Main WHERE {scope} AND instr(searchText, ?1) > 0
                 ORDER BY {sticky} DESC NULLS LAST, bIsGroup ASC, clipOrder DESC LIMIT ?2",
            ))?
            .query_map(params![query.to_lowercase(), limit, parent], |row| {
                Ok(Clip {
                    id: row.get(0)?,
                    preview: row.get(1)?,
                    thumbnail: row.get(2)?,
                    is_group: row.get(3)?,
                    parent_id: row.get(4)?,
                    is_sticky: row.get(5)?,
                })
            })?
            .collect()
    }

    pub fn create_group(&mut self, name: &str, parent_id: i64) -> Result<i64> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::InvalidQuery);
        }
        let mut statement = self.0.prepare_cached(
            "INSERT INTO Main(mText, searchText, CRC, clipOrder, bIsGroup, lParentID)
             SELECT ?1, ?2, 0, (SELECT COALESCE(MAX(clipOrder), 0) + 1 FROM Main), 1, ?3
             WHERE ?3 = ?4 OR EXISTS (SELECT 1 FROM Main WHERE lID = ?3 AND bIsGroup = 1)
             RETURNING lID",
        )?;
        statement.query_row(
            params![name, name.to_lowercase(), parent_id, ROOT_GROUP_ID],
            |row| row.get(0),
        )
    }

    pub fn rename_group(&mut self, group_id: i64, new_name: &str) -> Result<bool> {
        let name = new_name.trim();
        if name.is_empty() {
            return Err(Error::InvalidQuery);
        }
        Ok(self.0.execute(
            "UPDATE Main SET mText = ?2, searchText = ?3 WHERE lID = ?1 AND bIsGroup = 1",
            params![group_id, name, name.to_lowercase()],
        )? != 0)
    }

    pub fn delete_group(&mut self, group_id: i64) -> Result<bool> {
        let transaction = self.0.transaction()?;
        let changed = transaction.execute(
            "DELETE FROM Main WHERE lID = ?1 AND bIsGroup = 1",
            [group_id],
        )?;
        if changed != 0 {
            transaction.execute(
                "UPDATE Main SET lParentID = ?2 WHERE lParentID = ?1",
                params![group_id, ROOT_GROUP_ID],
            )?;
        }
        transaction.commit()?;
        Ok(changed != 0)
    }

    pub fn list_groups(&self) -> Result<Vec<Group>> {
        self.0
            .prepare_cached(
                "SELECT lID, mText, lParentID FROM Main WHERE bIsGroup = 1
             ORDER BY lParentID ASC, mText COLLATE NOCASE ASC",
            )?
            .query_map([], read_group)?
            .collect()
    }

    pub fn group(&self, group_id: i64) -> Result<Option<Group>> {
        self.0
            .prepare_cached(
                "SELECT lID, mText, lParentID FROM Main WHERE lID = ?1 AND bIsGroup = 1",
            )?
            .query_row([group_id], read_group)
            .optional()
    }

    pub fn move_to_group(&mut self, clip_id: i64, group_id: i64) -> Result<bool> {
        Ok(self.0.execute(
            &format!(
                "{GROUP_SUBTREE}
                UPDATE Main SET lParentID = ?2 WHERE lID = ?1
                    AND (?2 = ?3 OR EXISTS (SELECT 1 FROM Main WHERE lID = ?2 AND bIsGroup = 1))
                    AND ?2 NOT IN (SELECT id FROM subtree)"
            ),
            params![clip_id, group_id, ROOT_GROUP_ID],
        )? != 0)
    }

    pub fn make_top_sticky(&mut self, clip_id: i64, group_id: i64) -> Result<bool> {
        let column = sticky_column(group_id)?;
        Ok(self.0.execute(
            &format!(
                "UPDATE Main SET {column} = (SELECT COALESCE(MAX({column}), 0) + 1
                                              FROM Main WHERE ?2 = ?3 OR lParentID = ?2)
                      WHERE lID = ?1 AND bIsGroup = 0 AND (?2 = ?3 OR lParentID = ?2)"
            ),
            params![clip_id, group_id, ROOT_GROUP_ID],
        )? != 0)
    }

    pub fn remove_sticky(&mut self, clip_id: i64, group_id: i64) -> Result<bool> {
        let column = sticky_column(group_id)?;
        Ok(self.0.execute(
            &format!(
                "UPDATE Main SET {column} = NULL
                      WHERE lID = ?1 AND bIsGroup = 0 AND (?2 = ?3 OR lParentID = ?2)"
            ),
            params![clip_id, group_id, ROOT_GROUP_ID],
        )? != 0)
    }

    pub fn toggle_sticky(&mut self, clip_id: i64, group_id: i64) -> Result<bool> {
        let column = sticky_column(group_id)?;
        Ok(self
            .0
            .query_row(
                &format!(
                    "UPDATE Main SET {column} = CASE WHEN {column} IS NULL
                         THEN (SELECT COALESCE(MAX({column}), 0) + 1
                               FROM Main WHERE ?2 = ?3 OR lParentID = ?2)
                         ELSE NULL END
                      WHERE lID = ?1 AND bIsGroup = 0 AND (?2 = ?3 OR lParentID = ?2)
                      RETURNING {column} IS NOT NULL"
                ),
                params![clip_id, group_id, ROOT_GROUP_ID],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    pub fn prune(&mut self, max_clips: Option<u32>) -> Result<usize> {
        let Some(max_clips) = max_clips else {
            return Ok(0);
        };
        self.0.execute(
            "DELETE FROM Main WHERE lID IN (
                 SELECT lID FROM Main WHERE bIsGroup = 0 ORDER BY clipOrder DESC LIMIT -1 OFFSET ?1
             ) AND lParentID <= 0 AND stickyClipOrder IS NULL AND stickyClipGroupOrder IS NULL",
            [max_clips],
        )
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

fn sticky_column(group_id: i64) -> Result<&'static str> {
    match group_id {
        ROOT_GROUP_ID => Ok("stickyClipOrder"),
        1.. => Ok("stickyClipGroupOrder"),
        _ => Err(Error::InvalidQuery),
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
    fn migrates_rich_formats_history_to_group_schema_without_losing_data() -> Result<()> {
        let old = Connection::open_in_memory()?;
        old.execute_batch(
            "PRAGMA user_version = 1;
             CREATE TABLE Main (lID INTEGER PRIMARY KEY, mText TEXT NOT NULL,
                 searchText TEXT NOT NULL, CRC INTEGER NOT NULL, clipOrder INTEGER NOT NULL,
                 thumbnail BLOB);
             CREATE TABLE Data (
                 lParentID INTEGER NOT NULL REFERENCES Main(lID) ON DELETE CASCADE,
                 strClipBoardFormat TEXT NOT NULL, ooData BLOB NOT NULL,
                 PRIMARY KEY (lParentID, strClipBoardFormat));
             INSERT INTO Main VALUES (42, 'old', 'old', 0, 2, X'1234');
             INSERT INTO Data VALUES (42, 'PNG', X'ABCD'), (42, 'CF_UNICODETEXT', X'6F6C64');",
        )?;
        let history = History::initialize(old)?;
        let version: u32 = history
            .0
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        assert_eq!(version, 2);
        assert_eq!(
            history.search("", 10)?,
            [Clip {
                id: 42,
                preview: "old".into(),
                thumbnail: Some(vec![0x12, 0x34]),
                is_group: false,
                parent_id: ROOT_GROUP_ID,
                is_sticky: false,
            }]
        );
        assert_eq!(
            history.formats(42)?,
            Formats::from([
                (Format::UnicodeText, b"old".to_vec()),
                (Format::Png, vec![0xab, 0xcd]),
            ])
        );
        Ok(())
    }

    #[test]
    fn manages_nested_groups_and_preserves_children_on_delete() -> Result<()> {
        let mut history = History::open(":memory:")?;
        assert!(history.list_groups()?.is_empty());
        assert!(history.create_group(" ", ROOT_GROUP_ID).is_err());
        assert!(history.create_group("orphan", 123).is_err());
        let parent = history.create_group(" Reports ", ROOT_GROUP_ID)?;
        let child = history.create_group("Invoices", parent)?;
        let sibling = history.create_group("archive", ROOT_GROUP_ID)?;
        assert_eq!(
            history
                .list_groups()?
                .into_iter()
                .map(|group| group.id)
                .collect::<Vec<_>>(),
            [sibling, parent, child]
        );
        assert_eq!(history.group(parent)?.unwrap().name, "Reports");
        assert!(history.rename_group(parent, "   Finance   ")?);
        assert!(history.rename_group(parent, "").is_err());
        assert_eq!(history.search("FINANCE", 10)?[0].id, parent);
        assert!(history.search("reports", 10)?.is_empty());
        assert!(!history.move_to_group(parent, parent)?);
        assert!(!history.move_to_group(parent, child)?);
        assert!(history.move_to_group(sibling, child)?);

        history.capture("invoice")?;
        let clip = history.search("invoice", 10)?[0].id;
        assert!(history.search_in_group(child, "", 10)?[0].is_group);
        assert!(!history.move_to_group(clip, 123)?);
        assert!(!history.rename_group(clip, "not a group")?);
        assert!(!history.delete_group(clip)?);
        assert!(history.move_to_group(clip, child)?);
        assert!(!history.search("", 10)?.iter().any(|row| row.id == clip));
        assert_eq!(history.search("invoice", 10)?[0].parent_id, child);
        assert!(history.search_in_group(parent, "invoice", 10)?[0].is_group);
        assert_eq!(history.search_in_group(child, "INVOICE", 10)?[0].id, clip);
        assert!(history.search_in_group(child, "no match", 10)?.is_empty());
        history.capture("parent clip")?;
        let parent_clip = history.search("parent clip", 10)?[0].id;
        assert!(history.move_to_group(parent_clip, parent)?);
        assert!(history.delete_group(parent)?);
        assert!(!history.delete_group(parent)?);
        assert_eq!(history.group(child)?.unwrap().parent_id, ROOT_GROUP_ID);
        assert_eq!(history.group(sibling)?.unwrap().parent_id, child);
        assert_eq!(history.search("", 10)?[0].id, parent_clip);
        assert_eq!(history.search_in_group(child, "", 10)?[0].id, clip);
        assert_eq!(history.text(clip)?.as_deref(), Some("invoice"));
        Ok(())
    }

    #[test]
    fn sticky_order_is_independent_in_root_and_groups() -> Result<()> {
        let mut history = History::open(":memory:")?;
        let group = history.create_group("group", ROOT_GROUP_ID)?;
        history.capture("first")?;
        history.capture("second")?;
        history.capture("third")?;
        let rows = history.search("", 10)?;
        let (third, second, first) = (rows[0].id, rows[1].id, rows[2].id);
        assert!(history.make_top_sticky(second, ROOT_GROUP_ID)?);
        assert!(history.make_top_sticky(first, ROOT_GROUP_ID)?);
        let rows = history.search("", 10)?;
        assert_eq!(
            rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            [first, second, third, group]
        );
        assert!(rows[..2].iter().all(|row| row.is_sticky));
        assert!(!history.toggle_sticky(group, ROOT_GROUP_ID)?);
        assert!(!history.make_top_sticky(first, group)?);
        assert!(history.move_to_group(first, group)?);
        assert!(history.move_to_group(second, group)?);
        assert!(!history.search_in_group(group, "", 10)?[0].is_sticky);
        assert!(history.toggle_sticky(first, group)?);
        assert!(history.make_top_sticky(second, group)?);
        let rows = history.search_in_group(group, "", 10)?;
        assert_eq!(
            rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            [second, first]
        );
        assert!(rows.iter().all(|row| row.is_sticky));
        assert!(history.remove_sticky(second, group)?);
        assert_eq!(history.search_in_group(group, "", 10)?[0].id, first);
        assert!(!history.toggle_sticky(first, group)?);
        assert!(!history.search_in_group(group, "", 10)?[0].is_sticky);
        assert!(history.search("first", 10)?[0].is_sticky);
        assert!(history.remove_sticky(first, ROOT_GROUP_ID)?);
        assert!(!history.search("first", 10)?[0].is_sticky);
        Ok(())
    }

    #[test]
    fn prune_protects_groups_and_sticky_clips_and_cascades_unprotected_data() -> Result<()> {
        let mut history = History::open(":memory:")?;
        let group = history.create_group("group", ROOT_GROUP_ID)?;
        for text in ["old", "root-sticky", "group-clip", "new"] {
            history.capture(text)?;
        }
        let find =
            |history: &History, query| -> Result<i64> { Ok(history.search(query, 10)?[0].id) };
        let old = find(&history, "old")?;
        let root_sticky = find(&history, "root-sticky")?;
        let grouped = find(&history, "group-clip")?;
        assert!(history.make_top_sticky(root_sticky, ROOT_GROUP_ID)?);
        assert!(history.move_to_group(grouped, group)?);
        assert_eq!(history.prune(None)?, 0);
        assert_eq!(history.prune(Some(1))?, 1);
        assert!(history.formats(old)?.is_empty());
        assert_eq!(history.prune(Some(0))?, 1);
        assert_eq!(
            history
                .search("", 10)?
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [root_sticky, group]
        );
        assert_eq!(history.search_in_group(group, "", 10)?[0].id, grouped);
        assert!(history.make_top_sticky(grouped, group)?);
        assert!(history.delete_group(group)?);
        assert_eq!(history.prune(Some(0))?, 0);
        Ok(())
    }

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
