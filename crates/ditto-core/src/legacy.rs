use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, Error, OpenFlags, Result, TransactionBehavior, params};

use super::{Format, Formats, History, ROOT_GROUP_ID, find_duplicate, format_crc, save_formats};

const NOT_STICKY: f64 = -2_147_483_647.0;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub groups: usize,
    pub clips: usize,
    pub duplicates: usize,
}

#[derive(Debug)]
pub enum ImportError {
    MissingTables,
    Database(Error),
}

impl fmt::Display for ImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingTables => {
                formatter.write_str("The database must contain Main and Data tables")
            }
            Self::Database(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::MissingTables => None,
            Self::Database(error) => Some(error),
        }
    }
}

impl From<Error> for ImportError {
    fn from(error: Error) -> Self {
        Self::Database(error)
    }
}

pub fn default_legacy_database() -> Option<PathBuf> {
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    [
        roaming.map(|path| path.join("Ditto")),
        local.as_ref().map(|path| path.join("Ditto_WindowsApp")),
        local.as_ref().map(|path| path.join("Ditto_ChocolateyApp")),
        local.map(|path| path.join("Ditto")),
    ]
    .into_iter()
    .flatten()
    .map(|path| path.join("Ditto.db"))
    .find(|path| path.is_file())
}

struct Entry {
    id: i64,
    parent: i64,
    name: String,
    is_group: bool,
    order: f64,
    group_order: f64,
    root_sticky: Option<f64>,
    group_sticky: Option<f64>,
    date: i64,
    retention_protected: bool,
    starred: bool,
    quick_paste_text: Option<String>,
}

impl History {
    pub fn is_empty(&self) -> Result<bool> {
        self.0
            .query_row("SELECT NOT EXISTS(SELECT 1 FROM Main)", [], |row| {
                row.get(0)
            })
    }

    pub fn import_legacy(
        &mut self,
        path: impl AsRef<Path>,
        decode_ansi: impl Fn(&[u8], Option<u32>) -> String,
        thumbnail: impl Fn(&Formats) -> Option<Vec<u8>>,
    ) -> std::result::Result<ImportSummary, ImportError> {
        let mut source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let source = source.transaction()?;
        let tables: u32 = source.query_row(
            "SELECT COUNT(*) FROM sqlite_schema
             WHERE type = 'table' AND lower(name) IN ('main', 'data')",
            [],
            |row| row.get(0),
        )?;
        if tables != 2 {
            return Err(ImportError::MissingTables);
        }
        let entries = read_entries(&source)?;
        let mut read_data = source.prepare(
            "SELECT strClipBoardFormat, ooData FROM Data WHERE lParentID = ?1 ORDER BY lID",
        )?;

        let destination = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut summary = ImportSummary::default();
        let (groups, clips): (Vec<_>, Vec<_>) = entries.into_iter().partition(|row| row.is_group);
        let group_ids = import_groups(&destination, groups, &mut summary)?;

        for clip in clips {
            let mut rows = read_data.query([clip.id])?;
            let mut formats = Formats::new();
            while let Some(row) = rows.next()? {
                let format = Format::from_name(row.get(0)?);
                let data: Option<Vec<u8>> = row.get(1)?;
                formats.insert(format, data.unwrap_or_default());
            }
            normalize_text(&mut formats, &decode_ansi);
            let parent = group_ids
                .get(&clip.parent)
                .copied()
                .unwrap_or(ROOT_GROUP_ID);
            let crc = format_crc(&formats);
            if find_duplicate(&destination, crc, &formats, Some((parent, &clip.name)))?.is_some() {
                summary.duplicates += 1;
                continue;
            }
            let search_text = formats
                .get(&Format::UnicodeText)
                .map(|text| format!("{}\n{}", clip.name, String::from_utf8_lossy(text)))
                .unwrap_or_else(|| clip.name.clone())
                .to_lowercase();
            destination.execute(
                "INSERT INTO Main(mText, searchText, CRC, clipOrder, thumbnail, lParentID,
                                  stickyClipOrder, stickyClipGroupOrder, lDate, retentionProtected,
                                  starred, quickPasteText, clipGroupOrder)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    clip.name,
                    search_text,
                    crc,
                    clip.order,
                    thumbnail(&formats),
                    parent,
                    clip.root_sticky,
                    clip.group_sticky,
                    clip.date,
                    clip.retention_protected,
                    clip.starred,
                    clip.quick_paste_text,
                    clip.group_order,
                ],
            )?;
            save_formats(&destination, destination.last_insert_rowid(), &formats)?;
            summary.clips += 1;
        }
        destination.commit()?;
        Ok(summary)
    }
}

fn read_entries(source: &Connection) -> Result<Vec<Entry>> {
    let columns: HashSet<String> = source
        .prepare("SELECT lower(name) FROM pragma_table_info('Main')")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_>>()?;
    let order = if columns.contains("cliporder") {
        "COALESCE(clipOrder, lDate, lID)"
    } else {
        "COALESCE(lDate, lID)"
    };
    let group_order = if columns.contains("clipgrouporder") {
        format!("COALESCE(clipGroupOrder, {order})")
    } else {
        order.into()
    };
    let root_sticky = if columns.contains("stickycliporder") {
        "stickyClipOrder"
    } else {
        "NULL"
    };
    let group_sticky = if columns.contains("stickyclipgrouporder") {
        "stickyClipGroupOrder"
    } else {
        "NULL"
    };
    let date = if columns.contains("lastpastedate") {
        "COALESCE(NULLIF(lastPasteDate, 0), lDate, 0)"
    } else {
        "COALESCE(lDate, 0)"
    };
    let shortcut = if columns.contains("lshortcut") {
        "COALESCE(lShortCut, 0)"
    } else {
        "0"
    };
    let dont_delete = if columns.contains("ldontautodelete") {
        "COALESCE(lDontAutoDelete, 0)"
    } else {
        "0"
    };
    let quick_paste = if columns.contains("quickpastetext") {
        "NULLIF(QuickPasteText, '')"
    } else {
        "NULL"
    };
    source
        .prepare(&format!(
            "SELECT lID, COALESCE(lParentID, -1), COALESCE(mText, ''), COALESCE(bIsGroup, 0),
                    {order}, {root_sticky}, {group_sticky}, {date},
                    ({shortcut} != 0 OR {dont_delete} < 0), {dont_delete} > 0, {quick_paste}, {group_order}
             FROM Main ORDER BY lID"
        ))?
        .query_map([], |row| {
            Ok(Entry {
                id: row.get(0)?,
                parent: row.get(1)?,
                name: row.get(2)?,
                is_group: row.get(3)?,
                order: row.get(4)?,
                root_sticky: sticky(row.get(5)?),
                group_sticky: sticky(row.get(6)?),
                date: row.get(7)?,
                retention_protected: row.get(8)?,
                starred: row.get(9)?,
                quick_paste_text: row.get(10)?,
                group_order: row.get(11)?,
            })
        })?
        .collect()
}

fn sticky(order: Option<f64>) -> Option<f64> {
    order.filter(|&value| value.is_finite() && value > NOT_STICKY && value != 0.0)
}

fn import_groups(
    destination: &Connection,
    groups: Vec<Entry>,
    summary: &mut ImportSummary,
) -> Result<BTreeMap<i64, i64>> {
    let mut existing = BTreeMap::<_, VecDeque<_>>::new();
    let mut statement = destination
        .prepare("SELECT lID, lParentID, mText FROM Main WHERE bIsGroup = 1 ORDER BY lID")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let parent: i64 = row.get(1)?;
        let name: String = row.get(2)?;
        existing.entry((parent, name)).or_default().push_back(id);
    }

    let group_ids: HashSet<_> = groups.iter().map(|group| group.id).collect();
    let mut pending = BTreeMap::<_, Vec<_>>::new();
    for group in groups {
        let parent = if group_ids.contains(&group.parent) {
            group.parent
        } else {
            ROOT_GROUP_ID
        };
        pending.entry(parent).or_default().push(group);
    }
    let mut ready = VecDeque::from(pending.remove(&ROOT_GROUP_ID).unwrap_or_default());
    let mut remapped = BTreeMap::new();
    loop {
        let Some(group) = ready.pop_front() else {
            let Some((_, cyclic)) = pending.pop_first() else {
                break;
            };
            ready.extend(cyclic);
            continue;
        };
        let parent = remapped
            .get(&group.parent)
            .copied()
            .unwrap_or(ROOT_GROUP_ID);
        let id = if let Some(id) = existing
            .get_mut(&(parent, group.name.clone()))
            .and_then(VecDeque::pop_front)
        {
            id
        } else {
            destination.execute(
                "INSERT INTO Main(mText, searchText, CRC, clipOrder, bIsGroup, lParentID, clipGroupOrder)
                 VALUES (?1, ?2, 0, ?3, 1, ?4, ?5)",
                params![group.name, group.name.to_lowercase(), group.order, parent, group.group_order],
            )?;
            summary.groups += 1;
            destination.last_insert_rowid()
        };
        remapped.insert(group.id, id);
        if let Some(children) = pending.remove(&group.id) {
            ready.extend(children);
        }
    }
    Ok(remapped)
}

pub(crate) fn normalize_text(
    formats: &mut Formats,
    decode_ansi: impl Fn(&[u8], Option<u32>) -> String,
) {
    if let Some(text) = formats.get_mut(&Format::UnicodeText) {
        let units: Vec<_> = text
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .take_while(|&unit| unit != 0)
            .collect();
        *text = String::from_utf16_lossy(&units).into_bytes();
    } else if let Some(text) = formats.get(&Format::Other("CF_TEXT".into())) {
        let bytes = text.split(|&byte| byte == 0).next().unwrap_or_default();
        let locale = formats
            .get(&Format::Other("CF_LOCALE".into()))
            .and_then(|data| data.first_chunk::<4>())
            .copied()
            .map(u32::from_le_bytes);
        formats.insert(Format::UnicodeText, decode_ansi(bytes, locale).into_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn legacy_database(path: &Path) -> Result<Connection> {
        let database = Connection::open(path)?;
        database.execute_batch(
            "CREATE TABLE Main(
                lID INTEGER PRIMARY KEY AUTOINCREMENT, lDate INTEGER, mText TEXT, lShortCut INTEGER,
                lDontAutoDelete INTEGER, CRC INTEGER, bIsGroup INTEGER, lParentID INTEGER,
                QuickPasteText TEXT, clipOrder REAL, clipGroupOrder REAL, globalShortCut INTEGER,
                lastPasteDate INTEGER, stickyClipOrder REAL, stickyClipGroupOrder REAL,
                MoveToGroupShortCut INTEGER, GlobalMoveToGroupShortCut INTEGER
             );
             CREATE TABLE Data(
                lID INTEGER PRIMARY KEY AUTOINCREMENT, lParentID INTEGER,
                strClipBoardFormat TEXT, ooData BLOB
             );",
        )?;
        Ok(database)
    }

    #[test]
    fn imports_nested_groups_formats_clip_order_and_sticky_scopes_once() -> TestResult {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Ditto.db");
        let source = legacy_database(&path)?;
        source.execute_batch(
            "INSERT INTO Main(lID, mText, bIsGroup, lParentID, clipOrder,
                             stickyClipOrder, stickyClipGroupOrder) VALUES
                (1, 'Child', 1, 20, 100, NULL, NULL),
                (2, 'Fallback group', 1, 1000, 100, NULL, NULL),
                (3, 'Rich clip', 0, -1, 10, 1.5, -2147483647),
                (4, 'ANSI clip', 0, 1, 4, -2147483647, -1.5),
                (5, 'Plain clip', 0, -1, 26.25, 0, NULL),
                (6, 'Missing parent', 0, 1000, 26.5, NULL, -2147483648),
                (7, 'Plain clip in child', 0, 1, 9, NULL, 0),
                (20, 'Parent', 1, -1, 100, NULL, NULL);",
        )?;
        source.execute(
            "UPDATE Main SET lDontAutoDelete = 1, QuickPasteText = 'rich-trigger' WHERE lID = 3",
            [],
        )?;
        let unicode: Vec<u8> = "한글🚀\r\nLine 2"
            .encode_utf16()
            .chain([0, 0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let raw_formats = [
            ("Rich Text Format", br"{\rtf1 test}".as_slice()),
            ("HTML Format", b"<b>test</b>\0"),
            ("PNG", b"\x89PNG"),
            ("CF_DIB", b"(\0\0\0"),
            ("CF_HDROP", b"\x14\0\0\0"),
            ("DittoTest.Custom", b"\x04\x00\xff"),
            ("CF_TEXT", b"Must not override Unicode\0"),
        ];
        for (name, data) in raw_formats {
            source.execute(
                "INSERT INTO Data(lParentID, strClipBoardFormat, ooData) VALUES (3, ?1, ?2)",
                params![name, data],
            )?;
        }
        for (id, format, data) in [
            (3, "CF_UNICODETEXT", unicode.as_slice()),
            (4, "CF_TEXT", b"caf\xe9\0\0"),
            (4, "CF_LOCALE", b"\x0c\x04\0\0"),
            (5, "CF_UNICODETEXT", b"p\0l\0a\0i\0n\0\0\0"),
            (6, "CF_UNICODETEXT", b"o\0r\0p\0h\0a\0n\0\0\0"),
            (7, "CF_UNICODETEXT", b"p\0l\0a\0i\0n\0\0\0"),
        ] {
            source.execute(
                "INSERT INTO Data(lParentID, strClipBoardFormat, ooData) VALUES (?1, ?2, ?3)",
                params![id, format, data],
            )?;
        }
        let original = std::fs::read(&path).unwrap();

        let mut history = History::initialize(Connection::open_in_memory()?)?;
        history.capture("plain")?;
        let decoder = |bytes: &[u8], locale| {
            assert_eq!(bytes, b"caf\xe9");
            assert_eq!(locale, Some(0x040c));
            "café".to_string()
        };
        let image = |formats: &Formats| formats.get(&Format::Png).map(|_| vec![1, 2, 3]);
        assert_eq!(
            history.import_legacy(&path, decoder, image)?,
            ImportSummary {
                groups: 3,
                clips: 4,
                duplicates: 1,
            }
        );

        let groups = history.list_groups()?;
        let parent = groups.iter().find(|group| group.name == "Parent").unwrap();
        let child = groups.iter().find(|group| group.name == "Child").unwrap();
        assert_eq!(child.parent_id, parent.id);
        assert_eq!(
            groups
                .iter()
                .find(|group| group.name == "Fallback group")
                .unwrap()
                .parent_id,
            ROOT_GROUP_ID
        );
        let root = history.search("", 20)?;
        let root_clips: Vec<_> = root.iter().filter(|clip| !clip.is_group).collect();
        assert_eq!(
            root_clips
                .iter()
                .map(|clip| clip.preview.as_str())
                .collect::<Vec<_>>(),
            ["Rich clip", "Missing parent", "plain"]
        );
        let rich = root_clips[0];
        assert_eq!(
            history.clip_search_metadata(rich.id)?,
            Some((true, Some("rich-trigger".into())))
        );
        assert!(rich.is_sticky);
        assert!(!root_clips[1].is_sticky);
        assert!(!root_clips[2].is_sticky);
        assert_eq!(rich.thumbnail.as_deref(), Some([1, 2, 3].as_slice()));
        assert_eq!(history.text(rich.id)?.as_deref(), Some("한글🚀\r\nLine 2"));
        assert_eq!(history.search("line 2", 10)?[0].id, rich.id);
        let formats = history.formats(rich.id)?;
        assert_eq!(formats.len(), 8);
        for (name, data) in raw_formats {
            assert_eq!(formats[&Format::from_name(name.into())], data);
        }
        let child_clips = history.search_in_group(child.id, "", 20)?;
        assert!(child_clips[0].is_sticky);
        assert!(!child_clips[1].is_sticky);
        assert_eq!(history.text(child_clips[0].id)?.as_deref(), Some("café"));
        assert_eq!(history.text(child_clips[1].id)?.as_deref(), Some("plain"));
        assert_eq!(
            history.import_legacy(&path, decoder, image)?,
            ImportSummary {
                groups: 0,
                clips: 0,
                duplicates: 5
            }
        );
        assert_eq!(history.list_groups()?, groups);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        Ok(())
    }

    #[test]
    fn imported_paste_dates_shortcuts_and_do_not_delete_flags_affect_retention() -> TestResult {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Ditto.db");
        let legacy = legacy_database(&path)?;
        legacy.execute_batch(
            "INSERT INTO Main(lID, lDate, mText, bIsGroup, lParentID, lShortCut,
                              lDontAutoDelete, lastPasteDate)
             VALUES (1, 1, 'shortcut', 0, -1, 1, 0, 1),
                    (2, 1, 'keep', 0, -1, 0, 1, 1),
                    (3, 1, 'pasted recently', 0, -1, 0, 0, 2),
                    (4, 1, 'expired', 0, -1, 0, 0, 1);",
        )?;
        let mut history = History::open(":memory:")?;
        assert_eq!(
            history
                .import_legacy(&path, |_, _| unreachable!(), |_| None)?
                .clips,
            4
        );
        assert_eq!(history.prune_at(None, Some(1), 86_402)?, 1);
        assert!(history.search("expired", 10)?.is_empty());
        assert_eq!(history.prune(Some(0), None)?, 1);
        assert!(history.search("pasted recently", 10)?.is_empty());
        assert_eq!(history.search("", 10)?.len(), 2);
        Ok(())
    }

    #[test]
    fn imports_an_empty_database_and_accepts_older_order_columns() -> TestResult {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Ditto.db");
        let legacy = legacy_database(&path)?;
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        assert_eq!(
            history.import_legacy(&path, |_, _| unreachable!(), |_| None)?,
            ImportSummary::default()
        );
        assert!(history.is_empty()?);
        legacy.execute_batch(
            "ALTER TABLE Main DROP COLUMN clipOrder;
             ALTER TABLE Main DROP COLUMN stickyClipOrder;
             ALTER TABLE Main DROP COLUMN stickyClipGroupOrder;
             INSERT INTO Main(lID, lDate, mText, bIsGroup, lParentID)
                VALUES (1, 78, 'newer', 0, -1), (2, 77, 'older', 0, -1);",
        )?;
        let summary = history.import_legacy(&path, |_, _| unreachable!(), |_| None)?;
        assert_eq!(summary.clips, 2);
        assert!(!history.is_empty()?);
        assert_eq!(history.search("", 10)?[0].preview, "newer");
        assert_eq!(history.prune_at(None, Some(1), 86_478)?, 1);
        assert_eq!(history.search("", 10)?.len(), 1);
        Ok(())
    }

    #[test]
    fn rejects_missing_or_malformed_databases_without_partial_import() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Ditto.db");
        let mut history = History::initialize(Connection::open_in_memory()?)?;
        let import =
            |history: &mut History| history.import_legacy(&path, |_, _| unreachable!(), |_| None);
        assert!(import(&mut history).is_err());
        assert!(!path.exists());
        std::fs::write(&path, b"not a database").unwrap();
        assert!(import(&mut history).is_err());
        std::fs::remove_file(&path).unwrap();
        Connection::open(&path)?.execute("CREATE TABLE Other(x)", [])?;
        assert!(matches!(
            import(&mut history),
            Err(ImportError::MissingTables)
        ));

        let source = legacy_database(&path)?;
        source.execute_batch(
            "INSERT INTO Main(lID, mText, bIsGroup, lParentID) VALUES
                (1, 'Group', 1, -1), (2, 'First clip', 0, -1), (3, 'Bad clip', 0, 1);
             INSERT INTO Data(lParentID, strClipBoardFormat, ooData) VALUES
                (2, 'PNG', X'10'), (3, 'PNG', 'not a blob');",
        )?;
        assert!(import(&mut history).is_err());
        assert!(history.is_empty()?);
        Ok(())
    }
}
