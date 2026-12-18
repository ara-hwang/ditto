use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{
    Connection, Error, OpenFlags, OptionalExtension, Result, Row, TransactionBehavior, params,
};

mod legacy;
pub use legacy::{ImportError, ImportSummary, default_legacy_database};

pub mod encryption;
mod maintenance;
mod ordering;
pub use ordering::{ClipOrder, StickyOrder};

pub mod capture;
pub mod clip_data;
pub mod update;

pub const ROOT_GROUP_ID: i64 = -1;

const GROUP_SUBTREE: &str = "WITH RECURSIVE subtree(id) AS (
    SELECT lID FROM Main WHERE lID = ?1 AND bIsGroup = 1
    UNION
    SELECT Main.lID FROM Main JOIN subtree ON Main.lParentID = subtree.id
    WHERE Main.bIsGroup = 1
)";
const PRUNABLE_CLIP: &str = "bIsGroup = 0 AND lParentID <= 0 AND
    stickyClipOrder IS NULL AND stickyClipGroupOrder IS NULL AND retentionProtected = 0
    AND starred = 0 AND pasteShortcut IS NULL AND lID NOT IN (SELECT clip_id FROM CopyBuffers)";

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Format {
    UnicodeText,
    Rtf,
    FileDrop,
    Dib,
    Html,
    Png,
    Other(String),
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

    pub fn name(&self) -> &str {
        match self {
            Self::UnicodeText => "CF_UNICODETEXT",
            Self::Rtf => "Rich Text Format",
            Self::FileDrop => "CF_HDROP",
            Self::Dib => "CF_DIB",
            Self::Html => "HTML Format",
            Self::Png => "PNG",
            Self::Other(name) => name,
        }
    }

    pub fn from_name(name: String) -> Self {
        Self::ALL
            .into_iter()
            .find(|format| format.name() == name)
            .unwrap_or(Self::Other(name))
    }
}

pub type Formats = BTreeMap<Format, Vec<u8>>;

pub mod keybindings;
pub mod paste;
pub mod paste_keys;
pub mod rich_text;
pub mod search;
mod settings;
pub mod share;
pub mod stats;
pub mod transfer;

pub use settings::{
    BUFFER_COUNT, CopyBufferSettings, Hotkey, HotkeyModifiers, POSITION_COUNT, QuickPasteBounds,
    QuickPastePosition, QuickPasteSettings, Settings,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipShortcut {
    pub hotkey: Hotkey,
    pub global: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    pub id: i64,
    pub preview: String,
    pub thumbnail: Option<Vec<u8>>,
    pub is_group: bool,
    pub parent_id: i64,
    pub is_sticky: bool,
    pub retention_protected: bool,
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

pub struct History(Connection, Option<i64>);

impl History {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::initialize(encryption::connect(path.as_ref(), OpenFlags::default())?)
    }

    /// Opens an existing database for reading only, without running
    /// migrations, so a background thread can search while the main
    /// connection keeps writing.
    pub fn open_reader(path: impl AsRef<Path>) -> Result<Self> {
        let connection = encryption::connect(
            path.as_ref(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        Ok(Self(connection, None))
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
        let has_main_column = |name: &str| {
            transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info('Main') WHERE name = ?1 COLLATE NOCASE)",
                [name],
                |row| row.get::<_, bool>(0),
            )
        };
        let needs_group_columns = !has_main_column("bIsGroup")?;
        let needs_date = !has_main_column("lDate")?;
        if needs_group_columns {
            transaction.execute_batch(
                "ALTER TABLE Main ADD COLUMN bIsGroup INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE Main ADD COLUMN lParentID INTEGER NOT NULL DEFAULT -1;
                 ALTER TABLE Main ADD COLUMN stickyClipOrder INTEGER;
                 ALTER TABLE Main ADD COLUMN stickyClipGroupOrder INTEGER;",
            )?;
        }
        if version < 2 || needs_group_columns {
            transaction.execute_batch(
                "CREATE INDEX main_root_sticky
                     ON Main(lParentID, bIsGroup, stickyClipOrder DESC, clipOrder DESC);
                 CREATE INDEX main_group_sticky
                     ON Main(lParentID, bIsGroup, stickyClipGroupOrder DESC, clipOrder DESC);",
            )?;
        }
        if needs_date {
            transaction.execute(
                "ALTER TABLE Main ADD COLUMN lDate INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !has_main_column("retentionProtected")? {
            transaction.execute(
                "ALTER TABLE Main ADD COLUMN retentionProtected INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !has_main_column("quickPasteText")? {
            transaction.execute("ALTER TABLE Main ADD COLUMN quickPasteText TEXT", [])?;
        }
        if !has_main_column("starred")? {
            transaction.execute(
                "ALTER TABLE Main ADD COLUMN starred INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if version < 3 {
            transaction.execute_batch(
                "ALTER TABLE Main ADD COLUMN pasteShortcut INTEGER;
                 ALTER TABLE Main ADD COLUMN pasteShortcutGlobal INTEGER NOT NULL DEFAULT 0;
                 CREATE UNIQUE INDEX main_paste_shortcut ON Main(pasteShortcut)
                     WHERE pasteShortcut IS NOT NULL;
                 CREATE TABLE CopyBuffers (
                     slot INTEGER PRIMARY KEY CHECK (slot >= 0 AND slot < 5),
                     clip_id INTEGER NOT NULL REFERENCES Main(lID) ON DELETE CASCADE
                 );",
            )?;
            transaction.pragma_update(None, "user_version", 3)?;
        }
        if !has_main_column("clipGroupOrder")? {
            transaction.execute_batch(
                "ALTER TABLE Main ADD COLUMN clipGroupOrder INTEGER NOT NULL DEFAULT 0;
                 UPDATE Main SET clipGroupOrder = clipOrder WHERE lParentID > 0;
                 DROP INDEX IF EXISTS main_group_sticky;
                 CREATE INDEX main_group_sticky
                     ON Main(lParentID, bIsGroup, stickyClipGroupOrder DESC, clipGroupOrder DESC);",
            )?;
        }
        if !has_main_column("moveToGroupShortcut")? {
            transaction.execute_batch(
                "ALTER TABLE Main ADD COLUMN moveToGroupShortcut INTEGER;
                 ALTER TABLE Main ADD COLUMN moveToGroupShortcutGlobal INTEGER NOT NULL DEFAULT 0;
                 CREATE UNIQUE INDEX main_move_to_group_shortcut ON Main(moveToGroupShortcut)
                     WHERE moveToGroupShortcut IS NOT NULL;",
            )?;
        }
        transaction.commit()?;
        Ok(Self(connection, None))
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
        self.capture_with_policy(
            formats,
            description,
            thumbnail,
            capture::DuplicatePolicy::default(),
        )
    }

    pub fn capture_with_policy(
        &mut self,
        formats: &Formats,
        description: &str,
        thumbnail: Option<&[u8]>,
        policy: capture::DuplicatePolicy,
    ) -> Result<()> {
        self.capture_to_slot(formats, description, thumbnail, None, policy)
    }

    pub fn save_combined_clip(
        &mut self,
        formats: &Formats,
        description: &str,
        thumbnail: Option<&[u8]>,
    ) -> Result<()> {
        if formats.is_empty() {
            return Ok(());
        }
        let transaction = self.0.transaction()?;
        Self::insert_captured_clip(
            &transaction,
            formats,
            description,
            thumbnail,
            format_crc(formats),
        )?;
        transaction.commit()
    }

    pub fn capture_to_buffer(
        &mut self,
        slot: usize,
        formats: &Formats,
        description: &str,
        thumbnail: Option<&[u8]>,
    ) -> Result<()> {
        self.capture_to_slot(
            formats,
            description,
            thumbnail,
            Some(slot),
            capture::DuplicatePolicy::default(),
        )
    }

    fn capture_to_slot(
        &mut self,
        formats: &Formats,
        description: &str,
        thumbnail: Option<&[u8]>,
        slot: Option<usize>,
        policy: capture::DuplicatePolicy,
    ) -> Result<()> {
        if formats.is_empty() {
            return Ok(());
        }

        let crc = format_crc(formats);
        let transaction = self.0.transaction()?;
        let existing = match policy {
            capture::DuplicatePolicy::MoveToTop => {
                find_duplicate(&transaction, crc, formats, None)?
            }
            capture::DuplicatePolicy::AllowExceptConsecutive => match self.1 {
                Some(id) if load_formats(&transaction, id)? == *formats => Some(id),
                _ => None,
            },
            capture::DuplicatePolicy::AllowAll => None,
        };
        let id = if let Some(id) = existing {
            transaction.execute(
                "UPDATE Main SET clipOrder = (SELECT COALESCE(MAX(clipOrder), 0) + 1 FROM Main),
                                 lDate = unixepoch()
                 WHERE lID = ?1",
                [id],
            )?;
            id
        } else {
            Self::insert_captured_clip(&transaction, formats, description, thumbnail, crc)?
        };
        if let Some(slot) = slot {
            transaction.execute(
                "INSERT INTO CopyBuffers(slot, clip_id) VALUES (?1, ?2)
                 ON CONFLICT(slot) DO UPDATE SET clip_id = excluded.clip_id",
                params![i64::try_from(slot).map_err(|_| Error::InvalidQuery)?, id],
            )?;
        }
        transaction.commit()?;
        self.1 = Some(id);
        Ok(())
    }

    fn insert_captured_clip(
        transaction: &rusqlite::Transaction<'_>,
        formats: &Formats,
        description: &str,
        thumbnail: Option<&[u8]>,
        crc: u32,
    ) -> Result<i64> {
        transaction.execute(
            "INSERT INTO Main(mText, searchText, CRC, thumbnail, clipOrder, lDate)
             VALUES (?1, ?2, ?3, ?4, (SELECT COALESCE(MAX(clipOrder), 0) + 1 FROM Main), unixepoch())",
            params![short_description(description), description.to_lowercase(), crc, thumbnail],
        )?;
        let id = transaction.last_insert_rowid();
        save_formats(transaction, id, formats)?;
        Ok(id)
    }

    pub fn buffer_clip(&self, slot: usize) -> Result<Option<i64>> {
        self.0
            .query_row(
                "SELECT clip_id FROM CopyBuffers WHERE slot = ?1",
                [i64::try_from(slot).map_err(|_| Error::InvalidQuery)?],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn clip_at_position(&self, group: i64, position: usize) -> Result<Option<i64>> {
        let sticky = sticky_column(group)?;
        let order = ordering::order_column(group);
        self.0
            .query_row(
                &format!(
                    "SELECT lID FROM Main WHERE lParentID = ?1 AND bIsGroup = 0
             ORDER BY {sticky} DESC NULLS LAST, {order} DESC, lID DESC LIMIT 1 OFFSET ?2"
                ),
                params![
                    group,
                    i64::try_from(position).map_err(|_| Error::InvalidQuery)?
                ],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn clip_for_local_shortcut(&self, hotkey: Hotkey) -> Result<Option<i64>> {
        self.entry_for_local_shortcut(hotkey, false)
    }

    pub fn entry_for_local_shortcut(
        &self,
        hotkey: Hotkey,
        move_to_group: bool,
    ) -> Result<Option<i64>> {
        let (column, global) = shortcut_columns(move_to_group);
        self.0
            .query_row(
                &format!("SELECT lID FROM Main WHERE {column} = ?1 AND {global} = 0"),
                [hotkey.packed()],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn clip_shortcut(&self, id: i64) -> Result<Option<ClipShortcut>> {
        self.entry_shortcut(id, false)
    }

    pub fn entry_shortcut(&self, id: i64, move_to_group: bool) -> Result<Option<ClipShortcut>> {
        let (column, global) = shortcut_columns(move_to_group);
        Ok(self
            .0
            .query_row(
                &format!(
                    "SELECT {column}, {global} FROM Main WHERE lID = ?1 AND {column} IS NOT NULL"
                ),
                [id],
                |row| {
                    let packed = row.get(0)?;
                    let global = row.get(1)?;
                    Ok(Hotkey::from_packed(packed).map(|hotkey| ClipShortcut { hotkey, global }))
                },
            )
            .optional()?
            .flatten())
    }

    pub fn set_clip_shortcut(&mut self, id: i64, shortcut: Option<ClipShortcut>) -> Result<bool> {
        self.set_entry_shortcut(id, shortcut, false)
    }

    pub fn set_entry_shortcut(
        &mut self,
        id: i64,
        shortcut: Option<ClipShortcut>,
        move_to_group: bool,
    ) -> Result<bool> {
        if shortcut.is_some_and(|shortcut| !shortcut.hotkey.is_valid()) {
            return Err(Error::InvalidParameterName("clip shortcut".into()));
        }
        let (column, global) = shortcut_columns(move_to_group);
        Ok(self.0.execute(
            &format!("UPDATE Main SET {column} = ?1, {global} = ?2 WHERE lID = ?3 AND (NOT ?4 OR bIsGroup = 1)"),
            params![
                shortcut.map(|item| item.hotkey.packed()),
                shortcut.is_some_and(|item| item.global),
                id,
                move_to_group,
            ],
        )? != 0)
    }

    pub fn clip_shortcuts(&self, global: bool) -> Result<Vec<(i64, Hotkey)>> {
        self.entry_shortcuts(global, false)
    }

    pub fn entry_shortcuts(&self, global: bool, move_to_group: bool) -> Result<Vec<(i64, Hotkey)>> {
        let (column, global_column) = shortcut_columns(move_to_group);
        let mut statement = self.0.prepare_cached(&format!(
            "SELECT lID, {column} FROM Main WHERE {column} IS NOT NULL AND {global_column} = ?1"
        ))?;
        let rows = statement.query_map([global], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.filter_map(|row| match row {
            Ok((id, packed)) => Hotkey::from_packed(packed).map(|hotkey| Ok((id, hotkey))),
            Err(error) => Some(Err(error)),
        })
        .collect()
    }

    /// Save a text-editor draft without applying clipboard-capture deduplication.
    pub fn save_clip_text(
        &mut self,
        id: Option<i64>,
        group_id: i64,
        text: &str,
        update_description: bool,
    ) -> Result<i64> {
        self.save_clip_rich(id, group_id, text, None, None, update_description)
    }

    /// Save an editor draft and its rich clipboard representations atomically.
    pub fn save_clip_rich(
        &mut self,
        id: Option<i64>,
        group_id: i64,
        text: &str,
        rtf: Option<Vec<u8>>,
        html: Option<Vec<u8>>,
        update_description: bool,
    ) -> Result<i64> {
        if text.is_empty() {
            return Err(Error::InvalidQuery);
        }
        let mut formats = Formats::from([(Format::UnicodeText, text.as_bytes().to_vec())]);
        formats.extend(
            [(Format::Rtf, rtf), (Format::Html, html)]
                .into_iter()
                .filter_map(|(format, data)| data.map(|data| (format, data))),
        );
        let crc = format_crc(&formats);
        let description = short_description(text);
        let search = text.to_lowercase();
        let tx = self.0.transaction()?;
        let id = if let Some(id) = id {
            let updated = tx.execute(
                "UPDATE Main SET mText = COALESCE(?2, mText), searchText = ?3,
                                 CRC = ?4, thumbnail = NULL
                 WHERE lID = ?1 AND bIsGroup = 0",
                params![id, update_description.then_some(description), search, crc],
            )?;
            if updated == 0 {
                return Err(Error::QueryReturnedNoRows);
            }
            tx.execute("DELETE FROM Data WHERE lParentID = ?1", [id])?;
            id
        } else {
            if group_id != ROOT_GROUP_ID
                && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM Main WHERE lID = ?1 AND bIsGroup = 1)",
                    [group_id],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Err(Error::QueryReturnedNoRows);
            }
            tx.execute(
                "INSERT INTO Main(mText, searchText, CRC, lParentID, clipOrder, clipGroupOrder, lDate)
                 VALUES (?1, ?2, ?3, ?4, (SELECT COALESCE(MAX(clipOrder), 0) + 1 FROM Main),
                         (SELECT COALESCE(MAX(clipGroupOrder), 0) + 1 FROM Main WHERE lParentID = ?4),
                         unixepoch())",
                params![description, search, crc, group_id],
            )?;
            tx.last_insert_rowid()
        };
        save_formats(&tx, id, &formats)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn prune(
        &mut self,
        max_copies: Option<u32>,
        expire_after_days: Option<u32>,
    ) -> Result<usize> {
        if max_copies.is_none() && expire_after_days.is_none() {
            return Ok(0);
        }
        let now = self
            .0
            .query_row("SELECT unixepoch()", [], |row| row.get(0))?;
        self.prune_at(max_copies, expire_after_days, now)
    }

    pub fn delete_clips(&mut self, ids: &[i64]) -> Result<usize> {
        self.change_clips(ids, "DELETE FROM Main WHERE lID = ?1 AND bIsGroup = 0")
    }

    /// The database file this history is stored in, if it has one.
    pub fn database_file(&self) -> Option<&str> {
        self.0.path().filter(|path| !path.is_empty())
    }

    /// Counts saved clips and their stored formats, for the Stats page.
    pub fn saved_counts(&self) -> Result<(i64, i64)> {
        self.0.query_row(
            "SELECT (SELECT COUNT(*) FROM Main WHERE bIsGroup = 0), (SELECT COUNT(*) FROM Data)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// Removes every clip and group, as original Ditto's Remove All does.
    pub fn delete_everything(&mut self) -> Result<usize> {
        let removed = self.0.execute("DELETE FROM Main", [])?;
        self.1 = None;
        Ok(removed)
    }

    pub fn delete_unused_clips(&mut self) -> Result<usize> {
        self.0
            .execute(&format!("DELETE FROM Main WHERE {PRUNABLE_CLIP}"), [])
    }

    pub fn set_retention_protection(&mut self, ids: &[i64], protected: bool) -> Result<usize> {
        self.change_clips(
            ids,
            if protected {
                "UPDATE Main SET retentionProtected = 1 WHERE lID = ?1 AND bIsGroup = 0"
            } else {
                "UPDATE Main SET retentionProtected = 0 WHERE lID = ?1 AND bIsGroup = 0"
            },
        )
    }

    pub fn remove_clip_shortcuts(&mut self, ids: &[i64]) -> Result<usize> {
        self.change_clips(
            ids,
            "UPDATE Main SET pasteShortcut = NULL, pasteShortcutGlobal = 0
             WHERE lID = ?1 AND bIsGroup = 0",
        )
    }

    pub fn remove_quick_paste_text(&mut self, ids: &[i64]) -> Result<usize> {
        self.change_clips(
            ids,
            "UPDATE Main SET quickPasteText = NULL WHERE lID = ?1 AND bIsGroup = 0",
        )
    }

    fn change_clips(&mut self, ids: &[i64], sql: &str) -> Result<usize> {
        let transaction = self.0.transaction()?;
        let changed = {
            let mut statement = transaction.prepare(sql)?;
            ids.iter()
                .try_fold(0, |count, id| statement.execute([id]).map(|n| count + n))?
        };
        transaction.commit()?;
        Ok(changed)
    }

    pub fn prune_at(
        &mut self,
        max_copies: Option<u32>,
        expire_after_days: Option<u32>,
        now_secs: i64,
    ) -> Result<usize> {
        let transaction = self.0.transaction()?;
        let mut removed = 0;
        if let Some(max_copies) = max_copies {
            removed += transaction.execute(
                &format!(
                    "DELETE FROM Main WHERE lID IN (
                         SELECT lID FROM Main WHERE bIsGroup = 0 ORDER BY clipOrder DESC LIMIT -1 OFFSET ?1
                     ) AND {PRUNABLE_CLIP}"
                ),
                [max_copies],
            )?;
        }
        if let Some(days) = expire_after_days.filter(|&days| days > 0) {
            removed += transaction.execute(
                &format!("DELETE FROM Main WHERE {PRUNABLE_CLIP} AND lDate > 0 AND lDate < ?1"),
                [now_secs.saturating_sub(i64::from(days) * 86_400)],
            )?;
        }
        transaction.commit()?;
        Ok(removed)
    }

    pub fn record_paste(&mut self, ids: &[i64]) -> Result<()> {
        let transaction = self.0.transaction()?;
        for id in ids {
            transaction.execute(
                "UPDATE Main SET lDate = unixepoch() WHERE lID = ?1 AND bIsGroup = 0",
                [id],
            )?;
        }
        transaction.commit()
    }

    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<Clip>> {
        self.search_in_group(ROOT_GROUP_ID, query, limit)
    }

    pub fn search_in_group(&self, group_id: i64, query: &str, limit: u32) -> Result<Vec<Clip>> {
        self.search_rows(group_id, query, 0, limit, None)
    }

    pub fn create_group(&mut self, name: &str, parent_id: i64) -> Result<i64> {
        self.create_group_with_entries(name, parent_id, &[])
    }

    pub fn create_group_with_entries(
        &mut self,
        name: &str,
        parent_id: i64,
        ids: &[i64],
    ) -> Result<i64> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::InvalidQuery);
        }
        let tx = self.0.transaction()?;
        let id = tx.query_row(
            "INSERT INTO Main(mText, searchText, CRC, clipOrder, clipGroupOrder, bIsGroup, lParentID)
             SELECT ?1, ?2, 0, (SELECT COALESCE(MAX(clipOrder), 0) + 1 FROM Main),
                    (SELECT COALESCE(MAX(clipGroupOrder), 0) + 1 FROM Main WHERE lParentID = ?3), 1, ?3
             WHERE ?3 = ?4 OR EXISTS (SELECT 1 FROM Main WHERE lID = ?3 AND bIsGroup = 1)
             RETURNING lID",
            params![name, name.to_lowercase(), parent_id, ROOT_GROUP_ID],
            |row| row.get(0),
        )?;
        if !ids.is_empty() && !move_entries(&tx, ids, id)? {
            return Err(Error::QueryReturnedNoRows);
        }
        tx.commit()?;
        Ok(id)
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
                "UPDATE Main SET lParentID = ?2, clipGroupOrder = 0
                 WHERE lParentID = ?1",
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
        self.move_entries_to_group(&[clip_id], group_id)
    }

    pub fn move_entries_to_group(&mut self, ids: &[i64], group_id: i64) -> Result<bool> {
        let tx = self.0.transaction()?;
        let moved = move_entries(&tx, ids, group_id)?;
        if moved {
            tx.commit()?;
        }
        Ok(moved)
    }

    pub fn make_top_sticky(&mut self, clip_id: i64, group_id: i64) -> Result<bool> {
        Ok(self.change_sticky(&[clip_id], group_id, StickyOrder::Top)? != 0)
    }

    pub fn remove_sticky(&mut self, clip_id: i64, group_id: i64) -> Result<bool> {
        Ok(self.change_sticky(&[clip_id], group_id, StickyOrder::Remove)? != 0)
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
}

fn move_entries(connection: &Connection, ids: &[i64], group_id: i64) -> Result<bool> {
    let mut statement = connection.prepare(&format!(
        "{GROUP_SUBTREE}
                UPDATE Main SET lParentID = ?2,
                    stickyClipGroupOrder = CASE WHEN lParentID = ?2 THEN stickyClipGroupOrder END,
                    clipGroupOrder = CASE WHEN ?2 = ?3 THEN 0 ELSE
                        (SELECT COALESCE(MAX(clipGroupOrder), 0) + 1 FROM Main WHERE lParentID = ?2)
                    END
                WHERE lID = ?1
                    AND (?2 = ?3 OR EXISTS (SELECT 1 FROM Main WHERE lID = ?2 AND bIsGroup = 1))
                    AND ?2 NOT IN (SELECT id FROM subtree)"
    ))?;
    for id in ids.iter().rev() {
        if statement.execute(params![id, group_id, ROOT_GROUP_ID])? == 0 {
            return Ok(false);
        }
    }
    Ok(!ids.is_empty())
}

impl History {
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

    pub fn bump_pasted_clips(&mut self, ids: &[i64]) -> Result<()> {
        self.bump_pasted_clips_in_group(ids, ROOT_GROUP_ID)
    }

    pub fn bump_pasted_clips_in_group(&mut self, ids: &[i64], group_id: i64) -> Result<()> {
        sticky_column(group_id)?;
        let column = ordering::order_column(group_id);
        let transaction = self.0.transaction()?;
        let mut statement = transaction.prepare(&format!(
            "UPDATE Main SET {column} = (
                 SELECT COALESCE(MAX({column}), 0) + 1 FROM Main WHERE ?2 = ?3 OR lParentID = ?2
             ), lDate = unixepoch()
             WHERE lID = ?1 AND bIsGroup = 0 AND (?2 = ?3 OR lParentID = ?2)"
        ))?;
        for id in ids {
            statement.execute(params![id, group_id, ROOT_GROUP_ID])?;
        }
        drop(statement);
        transaction.commit()
    }
}

fn short_description(text: &str) -> String {
    let mut chars = text.chars();
    let mut preview: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

fn shortcut_columns(move_to_group: bool) -> (&'static str, &'static str) {
    if move_to_group {
        ("moveToGroupShortcut", "moveToGroupShortcutGlobal")
    } else {
        ("pasteShortcut", "pasteShortcutGlobal")
    }
}

impl History {
    pub fn capture_into_group(
        &mut self,
        group: i64,
        formats: &Formats,
        description: &str,
        thumbnail: Option<&[u8]>,
    ) -> Result<()> {
        if formats.is_empty() {
            return Ok(());
        }
        let tx = self.0.transaction()?;
        let id =
            Self::insert_captured_clip(&tx, formats, description, thumbnail, format_crc(formats))?;
        if !move_entries(&tx, &[id], group)? {
            return Err(Error::QueryReturnedNoRows);
        }
        tx.commit()?;
        self.1 = Some(id);
        Ok(())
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
    for (format, data) in formats {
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
        formats.insert(Format::from_name(row.get(0)?), row.get(1)?);
    }
    Ok(formats)
}

fn find_duplicate(
    connection: &Connection,
    crc: u32,
    formats: &Formats,
    scope: Option<(i64, &str)>,
) -> Result<Option<i64>> {
    let (parent, description) = scope.map_or((None, None), |(parent, description)| {
        (Some(parent), formats.is_empty().then_some(description))
    });
    let mut statement = connection.prepare_cached(
        "SELECT lID FROM Main WHERE CRC = ?1 AND bIsGroup = 0
         AND (?2 IS NULL OR lParentID = ?2) AND (?3 IS NULL OR mText = ?3)
         ORDER BY clipOrder DESC, lID DESC",
    )?;
    let ids = statement.query_map(params![crc, parent, description], |row| row.get(0))?;
    for id in ids {
        let id = id?;
        if load_formats(connection, id)? == *formats {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn save_formats(connection: &Connection, id: i64, formats: &Formats) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "INSERT INTO Data(lParentID, strClipBoardFormat, ooData) VALUES (?1, ?2, ?3)",
    )?;
    for (format, data) in formats {
        statement.execute(params![id, format.name(), data])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn capture_policy_controls_consecutive_and_nonconsecutive_duplicates() -> Result<()> {
        use capture::DuplicatePolicy::*;

        for (policy, expected_count) in [(MoveToTop, 2), (AllowExceptConsecutive, 3), (AllowAll, 4)]
        {
            let mut history = History::initialize(Connection::open_in_memory()?)?;
            for value in ["first", "first", "second", "first"] {
                let formats = Formats::from([(Format::UnicodeText, value.as_bytes().to_vec())]);
                history.capture_with_policy(&formats, value, None, policy)?;
            }
            let count: u32 = history
                .0
                .query_row("SELECT COUNT(*) FROM Main", [], |row| row.get(0))?;
            let newest: String = history.0.query_row(
                "SELECT mText FROM Main ORDER BY clipOrder DESC LIMIT 1",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, expected_count, "{policy:?}");
            assert_eq!(newest, "first");
        }
        Ok(())
    }

    use super::*;

    #[test]
    fn saves_combined_formats_as_a_new_clip_even_if_already_present() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let mut history = History::open(directory.path().join("history.sqlite3"))?;
        let formats = Formats::from([
            (Format::UnicodeText, b"first\r\nsecond".to_vec()),
            (Format::Rtf, b"{\\rtf1 first\\par second}\0".to_vec()),
        ]);
        history.capture_formats(&formats, "first\r\nsecond", None)?;
        let existing = history.search("", 10)?[0].id;
        history.save_combined_clip(&formats, "first\r\nsecond", None)?;
        let clips = history.search("", 10)?;
        assert_eq!(clips.len(), 2);
        assert_ne!(clips[0].id, existing);
        assert_eq!(clips[1].id, existing);
        assert_eq!(history.formats(clips[0].id)?, formats);
        Ok(())
    }

    #[test]
    fn buffer_slots_survive_restart_and_retention() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let mut history = History::open(&path)?;
        let first = Formats::from([(Format::UnicodeText, b"first".to_vec())]);
        let second = Formats::from([(Format::UnicodeText, b"second".to_vec())]);
        history.capture_to_buffer(0, &first, "first", None)?;
        history.capture_to_buffer(1, &first, "first", None)?;
        history.capture_to_buffer(0, &second, "second", None)?;
        drop(history);

        let mut history = History::open(path)?;
        assert_eq!(history.prune(Some(0), None)?, 0);
        assert_eq!(history.formats(history.buffer_clip(0)?.unwrap())?, second);
        assert_eq!(history.formats(history.buffer_clip(1)?.unwrap())?, first);
        assert_eq!(history.buffer_clip(2)?, None);
        Ok(())
    }

    #[test]
    fn stats_count_saved_clips_and_remove_all_clears_everything() -> Result<()> {
        let mut history = History::open(":memory:")?;
        assert_eq!(history.saved_counts()?, (0, 0));
        let group = history.create_group("group", ROOT_GROUP_ID)?;
        history.capture("first")?;
        history.capture("second")?;
        let second = history.search("second", 1)?[0].id;
        history.move_to_group(second, group)?;
        assert_eq!(history.saved_counts()?, (2, 2));
        assert_eq!(history.delete_everything()?, 3);
        assert_eq!(history.saved_counts()?, (0, 0));
        assert!(history.list_groups()?.is_empty());
        history.capture("first")?;
        assert_eq!(history.saved_counts()?, (1, 1));
        Ok(())
    }

    #[test]
    fn position_order_is_unfiltered_root_clip_order() -> Result<()> {
        let mut history = History::open(":memory:")?;
        let group = history.create_group("group", ROOT_GROUP_ID)?;
        history.capture("sticky")?;
        let sticky = history.search("sticky", 1)?[0].id;
        history.make_top_sticky(sticky, ROOT_GROUP_ID)?;
        history.capture("grouped")?;
        let grouped = history.search("grouped", 1)?[0].id;
        history.move_to_group(grouped, group)?;
        history.capture("recent")?;
        let recent = history.search("recent", 1)?[0].id;
        assert_eq!(history.clip_at_position(ROOT_GROUP_ID, 0)?, Some(sticky));
        assert_eq!(history.clip_at_position(ROOT_GROUP_ID, 1)?, Some(recent));
        assert_eq!(history.clip_at_position(ROOT_GROUP_ID, 2)?, None);
        assert_eq!(history.clip_at_position(group, 0)?, Some(grouped));
        Ok(())
    }

    #[test]
    fn clip_shortcuts_are_unique_and_only_global_ones_are_registered() -> Result<()> {
        let mut history = History::open(":memory:")?;
        history.capture("first")?;
        history.capture("second")?;
        let first = history.search("first", 1)?[0].id;
        let second = history.search("second", 1)?[0].id;
        let hotkey = Hotkey::default();
        let local = ClipShortcut {
            hotkey,
            global: false,
        };
        let global = ClipShortcut {
            hotkey,
            global: true,
        };
        assert!(history.set_clip_shortcut(first, Some(local))?);
        assert_eq!(history.clip_shortcut(first)?, Some(local));
        assert_eq!(history.clip_for_local_shortcut(hotkey)?, Some(first));
        assert!(history.clip_shortcuts(true)?.is_empty());
        assert!(history.set_clip_shortcut(second, Some(global)).is_err());
        assert!(history.set_clip_shortcut(first, Some(global))?);
        assert_eq!(history.clip_shortcuts(true)?, [(first, hotkey)]);
        assert_eq!(history.clip_for_local_shortcut(hotkey)?, None);
        assert_eq!(history.prune(Some(0), None)?, 1);
        assert!(history.set_clip_shortcut(first, None)?);
        assert_eq!(history.prune(Some(0), None)?, 1);
        assert!(history.clip_shortcuts(true)?.is_empty());
        Ok(())
    }

    #[test]
    fn rich_editor_saves_and_replaces_all_text_formats_in_place() -> Result<()> {
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        let group = history.create_group("Work", ROOT_GROUP_ID)?;
        let first =
            history.save_clip_rich(None, group, "First", Some(vec![1]), Some(vec![2]), true)?;
        assert_eq!(
            history.formats(first)?,
            Formats::from([
                (Format::UnicodeText, b"First".to_vec()),
                (Format::Rtf, vec![1]),
                (Format::Html, vec![2]),
            ])
        );
        let updated = history.save_clip_rich(
            Some(first),
            ROOT_GROUP_ID,
            "Second",
            Some(vec![3]),
            Some(vec![4]),
            false,
        )?;
        assert_eq!(updated, first);
        assert!(
            history
                .save_clip_rich(Some(first), group, "", Some(vec![5]), None, true)
                .is_err()
        );
        assert_eq!(
            history.formats(updated)?,
            Formats::from([
                (Format::UnicodeText, b"Second".to_vec()),
                (Format::Rtf, vec![3]),
                (Format::Html, vec![4]),
            ])
        );
        assert_eq!(
            history.search_in_group(group, "second", 10)?[0].preview,
            "First"
        );
        Ok(())
    }

    #[test]
    fn editing_replaces_clip_formats_without_moving_the_clip_or_group() -> Result<()> {
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        history.capture_formats(
            &Formats::from([
                (Format::UnicodeText, b"old".to_vec()),
                (Format::Html, b"stale markup".to_vec()),
            ]),
            "old",
            Some(b"stale thumbnail"),
        )?;
        let id = history.search("", 10)?[0].id;
        let group = history.create_group("Work", ROOT_GROUP_ID)?;
        history.move_to_group(id, group)?;
        history.make_top_sticky(id, group)?;
        assert_eq!(
            history.save_clip_text(Some(id), ROOT_GROUP_ID, "新しい\ntext", false)?,
            id
        );
        let rows = history.search_in_group(group, "新しい", 10)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].preview, "old");
        assert_eq!(rows[0].thumbnail, None);
        assert!(rows[0].is_sticky);
        assert_eq!(history.formats(id)?.len(), 1);
        assert_eq!(history.text(id)?.as_deref(), Some("新しい\ntext"));
        history.save_clip_text(Some(id), group, "updated", true)?;
        assert_eq!(
            history.search_in_group(group, "", 10)?[0].preview,
            "updated"
        );
        assert!(history.save_clip_text(Some(id), group, "", true).is_err());
        assert_eq!(history.text(id)?.as_deref(), Some("updated"));
        Ok(())
    }

    #[test]
    fn new_text_clips_are_distinct_and_created_in_the_current_group() -> Result<()> {
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        let group = history.create_group("Work", ROOT_GROUP_ID)?;
        let first = history.save_clip_text(None, group, "duplicate", true)?;
        let second = history.save_clip_text(None, group, "duplicate", true)?;
        let rows = history.search_in_group(group, "DUPLICATE", 10)?;
        assert_eq!(
            rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            [second, first]
        );
        assert_eq!(history.text(second)?.as_deref(), Some("duplicate"));
        assert!(
            history
                .save_clip_text(None, group + 100, "missing group", true)
                .is_err()
        );
        assert!(
            history
                .save_clip_text(Some(group), ROOT_GROUP_ID, "not a clip", true)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn pasted_clips_move_to_the_front_in_selection_order_without_moving_groups() -> Result<()> {
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        history.capture("old")?;
        history.capture("middle")?;
        history.capture("new")?;
        let group = history.create_group("group", ROOT_GROUP_ID)?;
        let rows = history.search("", 10)?;
        let ids: Vec<_> = rows
            .iter()
            .filter(|row| !row.is_group)
            .map(|row| row.id)
            .collect();
        assert_eq!(ids.len(), 3);
        history.0.execute("UPDATE Main SET lDate = 1", [])?;
        history.bump_pasted_clips(&[ids[1], group, ids[2]])?;
        let rows = history.search("", 10)?;
        assert_eq!(
            rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            [ids[2], ids[1], ids[0], group]
        );
        assert_eq!(history.prune_at(None, Some(1), 86_402)?, 1);
        assert_eq!(
            history
                .search("", 10)?
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [ids[2], ids[1], group]
        );
        Ok(())
    }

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
        assert_eq!(version, 3);
        assert_eq!(
            history.search("", 10)?,
            [Clip {
                id: 42,
                preview: "old".into(),
                thumbnail: Some(vec![0x12, 0x34]),
                is_group: false,
                parent_id: ROOT_GROUP_ID,
                is_sticky: false,
                retention_protected: false,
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
        assert_eq!(history.prune(None, None)?, 0);
        assert_eq!(history.prune(Some(1), None)?, 1);
        assert!(history.formats(old)?.is_empty());
        assert_eq!(history.prune(Some(0), None)?, 1);
        assert_eq!(
            history
                .search("", 10)?
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [root_sticky, group]
        );
        assert_eq!(history.search_in_group(group, "", 10)?[0].id, grouped);
        history.0.execute("UPDATE Main SET lDate = 1", [])?;
        history.capture("unprotected")?;
        let unprotected = find(&history, "unprotected")?;
        history
            .0
            .execute("UPDATE Main SET lDate = 1 WHERE lID = ?1", [unprotected])?;
        assert_eq!(history.prune_at(None, Some(1), 86_402)?, 1);
        assert!(history.formats(unprotected)?.is_empty());
        assert_eq!(history.search_in_group(group, "", 10)?[0].id, grouped);
        assert_eq!(find(&history, "root-sticky")?, root_sticky);
        assert!(history.make_top_sticky(grouped, group)?);
        assert!(history.delete_group(group)?);
        assert_eq!(history.prune(Some(0), None)?, 0);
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
    fn prunes_least_recent_clips_and_their_payloads() -> Result<()> {
        let mut history = History::open(":memory:")?;
        assert_eq!(history.prune_at(Some(1), Some(1), 200_000)?, 0);
        history.capture("first")?;
        history.capture("second")?;
        let second_id = history.search("", 2)?[0].id;
        history.capture("first")?;

        assert_eq!(history.prune_at(None, None, 200_000)?, 0);
        assert_eq!(history.prune_at(Some(1), None, 200_000)?, 1);
        assert_eq!(history.search("", 2)?[0].preview, "first");
        assert_eq!(history.text(second_id)?, None);
        assert_eq!(history.prune_at(Some(0), None, 200_000)?, 1);
        assert!(history.search("", 2)?.is_empty());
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

    #[test]
    fn migrates_phase_one_and_expires_only_dated_clips_older_than_the_cutoff() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite3");
        let connection = Connection::open(&path)?;
        connection.execute_batch(
            "CREATE TABLE Main (
                lID INTEGER PRIMARY KEY, mText TEXT NOT NULL, searchText TEXT NOT NULL,
                CRC INTEGER NOT NULL, clipOrder INTEGER NOT NULL
             );
             CREATE TABLE Data (
                lParentID INTEGER PRIMARY KEY REFERENCES Main(lID) ON DELETE CASCADE,
                strClipBoardFormat TEXT NOT NULL, ooData BLOB NOT NULL
             );
             INSERT INTO Main VALUES (1, 'legacy', 'legacy', 0, 1);
             INSERT INTO Data VALUES (1, 'CF_UNICODETEXT', x'6c6567616379');",
        )?;
        drop(connection);
        let mut history = History::open(&path)?;
        history.capture("boundary")?;
        assert!(history.0.query_row(
            "SELECT lDate > 0 FROM Main WHERE mText = 'boundary'",
            [],
            |row| row.get::<_, bool>(0)
        )?);
        history.capture("expired")?;
        history.capture("bumped")?;
        let now: i64 = history
            .0
            .query_row("SELECT unixepoch()", [], |row| row.get(0))?;
        history.0.execute(
            "UPDATE Main SET lDate = ?1 WHERE mText = 'boundary'",
            [now - 86_400],
        )?;
        history.0.execute(
            "UPDATE Main SET lDate = ?1 WHERE mText IN ('expired', 'bumped')",
            [now - 86_401],
        )?;
        history.capture("bumped")?;

        assert_eq!(history.prune_at(None, Some(1), now)?, 1);
        let previews: Vec<_> = history
            .search("", 10)?
            .into_iter()
            .map(|clip| clip.preview)
            .collect();
        assert_eq!(previews, ["bumped", "boundary", "legacy"]);
        assert_eq!(history.text(1)?.as_deref(), Some("legacy"));
        assert_eq!(history.prune_at(Some(2), Some(1), now)?, 1);
        assert_eq!(history.text(1)?, None);
        Ok(())
    }

    #[test]
    fn prune_rolls_back_expiration_if_enforcing_the_limit_fails() -> Result<()> {
        let mut history = History::open(":memory:")?;
        history.capture("expired")?;
        history.capture("protected")?;
        history.0.execute_batch(
            "UPDATE Main SET lDate = 1 WHERE mText = 'expired';
             CREATE TRIGGER protect_clip BEFORE DELETE ON Main WHEN OLD.mText = 'protected'
             BEGIN SELECT RAISE(ABORT, 'protected'); END;",
        )?;
        assert!(history.prune_at(Some(0), Some(1), 86_402).is_err());
        assert_eq!(history.search("", 10)?.len(), 2);
        Ok(())
    }

    #[test]
    fn migration_from_rich_history_preserves_formats_and_thumbnails() -> Result<()> {
        verify_rich_history_migration(1)?;
        verify_rich_history_migration(2)
    }

    fn verify_rich_history_migration(version: u32) -> Result<()> {
        let old = Connection::open_in_memory()?;
        old.execute_batch(
            "CREATE TABLE Main (
                 lID INTEGER PRIMARY KEY, mText TEXT NOT NULL, searchText TEXT NOT NULL,
                 CRC INTEGER NOT NULL, clipOrder INTEGER NOT NULL, thumbnail BLOB
             );
             CREATE TABLE Data (
                 lParentID INTEGER NOT NULL REFERENCES Main(lID) ON DELETE CASCADE,
                 strClipBoardFormat TEXT NOT NULL, ooData BLOB NOT NULL,
                 PRIMARY KEY (lParentID, strClipBoardFormat)
             );
             INSERT INTO Main VALUES (1, 'image', 'image', 0, 1, x'7468756d62');
             INSERT INTO Data VALUES (1, 'PNG', x'0102'), (1, 'CF_DIB', x'0304');",
        )?;
        old.pragma_update(None, "user_version", version)?;
        if version == 2 {
            old.execute(
                "ALTER TABLE Main ADD COLUMN lDate INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        let mut history = History::initialize(old)?;
        assert_eq!(history.prune_at(None, Some(1), 200_000)?, 0);
        assert_eq!(
            history.search("", 10)?[0].thumbnail.as_deref(),
            Some(b"thumb".as_slice())
        );
        assert_eq!(
            history.formats(1)?,
            Formats::from([(Format::Png, vec![1, 2]), (Format::Dib, vec![3, 4])])
        );

        let new = Formats::from([(Format::Png, vec![5, 6])]);
        history.capture_formats(&new, "new image", None)?;
        assert_eq!(history.prune_at(Some(1), None, 200_000)?, 1);
        assert!(history.formats(1)?.is_empty());
        let results = history.search("", 10)?;
        assert_eq!(results.len(), 1);
        assert_eq!(history.formats(results[0].id)?, new);
        Ok(())
    }

    #[test]
    fn migration_preserves_dates_from_the_options_preview() -> Result<()> {
        let old = Connection::open_in_memory()?;
        old.execute_batch(
            "CREATE TABLE Main (
                 lID INTEGER PRIMARY KEY, mText TEXT NOT NULL, searchText TEXT NOT NULL,
                 CRC INTEGER NOT NULL, clipOrder INTEGER NOT NULL, lDate INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE Data (
                 lParentID INTEGER PRIMARY KEY REFERENCES Main(lID) ON DELETE CASCADE,
                 strClipBoardFormat TEXT NOT NULL, ooData BLOB NOT NULL
             );
             INSERT INTO Main VALUES (1, 'expired', 'expired', 0, 1, 1);
             INSERT INTO Data VALUES (1, 'CF_UNICODETEXT', x'74657874');",
        )?;
        let mut history = History::initialize(old)?;
        assert_eq!(history.prune_at(None, Some(1), 86_402)?, 1);
        assert!(history.formats(1)?.is_empty());
        Ok(())
    }

    #[test]
    fn hotkey_migration_preserves_advanced_search_metadata_and_retention() -> Result<()> {
        let mut history = History::open(":memory:")?;
        history.capture("starred clip")?;
        history.capture("ordinary clip")?;
        let starred = history.search("starred clip", 1)?[0].id;
        history.toggle_starred(starred)?;
        history.set_quick_paste_text(starred, "keep me")?;
        history.0.execute_batch(
            "DROP TABLE CopyBuffers;
             DROP INDEX main_paste_shortcut;
             ALTER TABLE Main DROP COLUMN pasteShortcut;
             ALTER TABLE Main DROP COLUMN pasteShortcutGlobal;
             PRAGMA user_version = 2;",
        )?;

        let mut history = History::initialize(history.0)?;
        assert_eq!(history.clip_shortcut(starred)?, None);
        assert_eq!(history.buffer_clip(0)?, None);
        assert_eq!(
            history.clip_search_metadata(starred)?,
            Some((true, Some("keep me".into())))
        );
        assert_eq!(history.prune_at(Some(1), None, 0)?, 0);
        history.0.execute("UPDATE Main SET lDate = 1", [])?;
        assert_eq!(history.prune_at(None, Some(1), 86_402)?, 1);
        assert_eq!(history.search("", 10)?[0].id, starred);
        Ok(())
    }

    #[test]
    fn adds_retention_dates_to_version_two_group_history() -> Result<()> {
        let mut history = History::open(":memory:")?;
        let group = history.create_group("group", ROOT_GROUP_ID)?;
        history.capture("grouped")?;
        let clip = history.search("grouped", 10)?[0].id;
        assert!(history.move_to_group(clip, group)?);
        assert!(history.make_top_sticky(clip, group)?);
        history
            .0
            .execute("ALTER TABLE Main DROP COLUMN lDate", [])?;

        let mut history = History::initialize(history.0)?;
        let version: u32 = history
            .0
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        assert_eq!(version, 3);
        assert_eq!(history.prune_at(None, Some(1), 200_000)?, 0);
        assert_eq!(history.search_in_group(group, "", 10)?[0].id, clip);
        assert!(history.search_in_group(group, "", 10)?[0].is_sticky);
        history.capture("new clip")?;
        assert!(history.0.query_row(
            "SELECT lDate > 0 FROM Main WHERE mText = 'new clip'",
            [],
            |row| row.get::<_, bool>(0),
        )?);
        Ok(())
    }
}
