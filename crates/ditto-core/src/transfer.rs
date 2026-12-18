//! Moving clips in and out of Ditto: original Ditto `.dto` export files, text
//! and image files, and the external diff application used to compare clips.

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use rusqlite::{Connection, OpenFlags, params};

use crate::{Format, Formats};

/// Version written to `Main.lVersion`; original Ditto only reads version 1.
const DTO_VERSION: i64 = 1;
/// Largest uncompressed format accepted from a `.dto` file.
const MAX_FORMAT_SIZE: u64 = 512 * 1024 * 1024;

/// One clip read from or written to a `.dto` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedClip {
    pub description: String,
    pub formats: Formats,
}

#[derive(Debug)]
pub enum TransferError {
    Io(std::io::Error),
    Database(rusqlite::Error),
    NotAnExport,
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Database(error) => error.fmt(f),
            Self::NotAnExport => f.write_str("The file is not an exported Ditto clip"),
        }
    }
}

impl std::error::Error for TransferError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Database(error) => Some(error),
            Self::NotAnExport => None,
        }
    }
}

impl From<std::io::Error> for TransferError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for TransferError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

/// Writes clips in original Ditto's export format (`CClipIDs::Export`): a
/// SQLite file whose `Data.ooData` holds zlib-compressed clipboard bytes.
/// Unicode text is stored the way the Windows clipboard holds it (UTF-16 with a
/// terminating NUL), so original Ditto can import the file too.
pub fn write_dto(path: &Path, clips: &[ExportedClip]) -> Result<(), TransferError> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut connection = Connection::open(path)?;
    let transaction = connection.transaction()?;
    transaction.execute_batch(
        "CREATE TABLE Main(lID INTEGER PRIMARY KEY AUTOINCREMENT, lVersion INTEGER, mText TEXT);
         CREATE TABLE Data(lID INTEGER PRIMARY KEY AUTOINCREMENT, lParentID INTEGER,
             strClipBoardFormat TEXT, lOriginalSize INTEGER, ooData BLOB);
         CREATE UNIQUE INDEX Main_ID on Main(lID ASC);
         CREATE UNIQUE INDEX Data_ID on Data(lID ASC);
         CREATE TRIGGER delete_data_trigger BEFORE DELETE ON Main FOR EACH ROW
         BEGIN
         DELETE FROM Data WHERE lParentID = old.lID;
         END;",
    )?;
    {
        let mut main = transaction.prepare("INSERT INTO Main(lVersion, mText) VALUES (?1, ?2)")?;
        let mut data = transaction.prepare(
            "INSERT INTO Data(lParentID, strClipBoardFormat, lOriginalSize, ooData)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for clip in clips {
            main.execute(params![DTO_VERSION, clip.description])?;
            let id = transaction.last_insert_rowid();
            for (format, bytes) in &clip.formats {
                let raw = clipboard_bytes(format, bytes);
                let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(&raw)?;
                let compressed = encoder.finish()?;
                data.execute(params![id, format.name(), raw.len() as i64, compressed])?;
            }
        }
    }
    transaction.commit()?;
    Ok(())
}

/// Reads every clip of a `.dto` file, newest export first, in the order
/// original Ditto imports them (`ORDER BY lID DESC`). Formats come back the way
/// Ditto stores them: unicode text as UTF-8, everything else unchanged.
pub fn read_dto(
    path: &Path,
    decode_ansi: impl Fn(&[u8], Option<u32>) -> String,
) -> Result<Vec<ExportedClip>, TransferError> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tables: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('Main', 'Data')",
            [],
            |row| row.get(0),
        )
        .map_err(|_| TransferError::NotAnExport)?;
    if tables != 2 {
        return Err(TransferError::NotAnExport);
    }
    let mut main = connection.prepare("SELECT lID, lVersion, mText FROM Main ORDER BY lID DESC")?;
    let mut data = connection.prepare(
        "SELECT strClipBoardFormat, lOriginalSize, ooData FROM Data
         WHERE lParentID = ?1 ORDER BY lID DESC",
    )?;
    let rows = main
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut clips = Vec::new();
    for (id, version, description) in rows {
        if version != Some(DTO_VERSION) {
            continue;
        }
        let mut formats = Formats::new();
        let mut rows = data.query([id])?;
        while let Some(row) = rows.next()? {
            let name: Option<String> = row.get(0)?;
            let size: Option<i64> = row.get(1)?;
            let compressed: Option<Vec<u8>> = row.get(2)?;
            let (Some(name), Some(size), Some(compressed)) = (name, size, compressed) else {
                continue;
            };
            let Ok(size) = u64::try_from(size) else {
                continue;
            };
            if name.is_empty() || size > MAX_FORMAT_SIZE {
                continue;
            }
            let mut bytes = Vec::new();
            if ZlibDecoder::new(compressed.as_slice())
                .take(size)
                .read_to_end(&mut bytes)
                .is_err()
            {
                continue;
            }
            formats.insert(Format::from_name(name), bytes);
        }
        crate::legacy::normalize_text(&mut formats, &decode_ansi);
        formats.retain(|_, bytes| !bytes.is_empty());
        if formats.is_empty() {
            continue;
        }
        clips.push(ExportedClip {
            description: description.unwrap_or_default(),
            formats,
        });
    }
    Ok(clips)
}

/// The bytes the Windows clipboard holds for a format Ditto stores.
fn clipboard_bytes(format: &Format, bytes: &[u8]) -> Vec<u8> {
    if *format == Format::UnicodeText {
        utf16_with_nul(&String::from_utf8_lossy(bytes))
    } else {
        bytes.to_vec()
    }
}

fn utf16_with_nul(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Where to write each of `count` exported files, named the way original
/// Ditto names them: the chosen path when only one clip was selected and the
/// file is new, otherwise `name_1.ext`, `name_2.ext`, … skipping names that
/// already exist.
pub fn numbered_paths(
    chosen: &Path,
    count: usize,
    several_selected: bool,
    exists: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    if count == 1 && !several_selected && !exists(chosen) {
        return vec![chosen.to_path_buf()];
    }
    let parent = chosen.parent().unwrap_or(Path::new(""));
    let stem = chosen
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = chosen
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned());
    let mut paths = Vec::with_capacity(count);
    let mut next = 1usize;
    while paths.len() < count && next < 1_000_000 {
        let name = match &extension {
            Some(extension) => format!("{stem}_{next}.{extension}"),
            None => format!("{stem}_{next}"),
        };
        next += 1;
        let path = parent.join(name);
        if !exists(&path) {
            paths.push(path);
        }
    }
    paths
}

/// What a dragged clip is written as when it is dropped as a file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DragFile {
    Text,
    Image,
}

impl DragFile {
    fn parts(self) -> (&'static str, &'static str) {
        match self {
            Self::Text => ("text", "txt"),
            Self::Image => ("image", "png"),
        }
    }
}

/// The name set with Set Drag File Name, without characters Windows does not
/// allow in a file name. Empty when nothing usable is left.
pub fn drag_file_name(name: &str) -> String {
    name.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .trim()
        .to_owned()
}

/// Where to write the files for dragged clips, named the way original Ditto's
/// `ConvertToFileDrop` names them: `text_1.txt`, `image_2.png`, … skipping
/// names that already exist, or the name set with Set Drag File Name, which
/// replaces an older file of that name.
pub fn drag_file_paths(
    directory: &Path,
    files: &[DragFile],
    custom_name: Option<&str>,
    exists: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::with_capacity(files.len());
    let mut next = 1usize;
    for file in files {
        let (name, extension) = file.parts();
        let path = match custom_name {
            Some(custom) => {
                let mut path = directory.join(format!("{custom}.{extension}"));
                let mut copy = 2usize;
                while paths.contains(&path) {
                    path = directory.join(format!("{custom}_{copy}.{extension}"));
                    copy += 1;
                }
                path
            }
            None => loop {
                let path = directory.join(format!("{name}_{next}.{extension}"));
                next += 1;
                if !exists(&path) && !paths.contains(&path) {
                    break path;
                }
            },
        };
        paths.push(path);
    }
    paths
}

/// A `CF_HDROP` block listing `paths`: a `DROPFILES` header followed by the
/// UTF-16 paths, each ending in NUL, and a final NUL.
pub fn drop_files(paths: &[String]) -> Vec<u8> {
    let mut data = vec![0; 20];
    data[0] = 20;
    data[16] = 1;
    for path in paths {
        data.extend(utf16_with_nul(path));
    }
    data.extend([0; 2]);
    data
}

/// The contents of a clip exported to a text file, as original Ditto writes
/// them (`CClip::WriteTextToFile` with unicode and ANSI enabled): UTF-16 with a
/// byte order mark, or the clip's ANSI text when it has no unicode text.
pub fn text_file_bytes(formats: &Formats) -> Option<Vec<u8>> {
    if let Some(text) = formats.get(&Format::UnicodeText)
        && !text.is_empty()
    {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(
            String::from_utf8_lossy(text)
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        );
        return Some(bytes);
    }
    let ansi = formats.get(&Format::Other("CF_TEXT".into()))?;
    let ansi = ansi.split(|&byte| byte == 0).next().unwrap_or_default();
    (!ansi.is_empty()).then(|| ansi.to_vec())
}

/// The text file written for one side of a clip comparison. Original Ditto
/// prefers UTF-8 (`PreferUtf8ForCompare`, on by default) and falls back to the
/// ANSI text when either clip has no unicode text.
pub fn compare_file_bytes(formats: &Formats, both_unicode: bool) -> Option<Vec<u8>> {
    if both_unicode {
        return formats
            .get(&Format::UnicodeText)
            .filter(|text| !text.is_empty())
            .cloned();
    }
    let ansi = formats.get(&Format::Other("CF_TEXT".into()))?;
    let ansi = ansi.split(|&byte| byte == 0).next().unwrap_or_default();
    (!ansi.is_empty()).then(|| ansi.to_vec())
}

/// An application that compares two files, and the arguments that go before
/// the two file paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffApp {
    pub path: PathBuf,
    pub arguments: Vec<String>,
}

/// Picks the diff application the way original Ditto does
/// (`CClipCompare::GetComparePath`): the one set in options, otherwise the
/// first installed of Beyond Compare, WinMerge, Araxis Merge, P4Merge, Total
/// Commander and Visual Studio Code.
pub fn find_diff_app(
    configured: &str,
    local_app_data: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
) -> Option<DiffApp> {
    let configured = configured.trim().trim_matches('"');
    if !configured.is_empty() {
        let path = PathBuf::from(configured);
        return Some(DiffApp {
            arguments: diff_arguments(&path),
            path,
        });
    }
    let vscode_user = local_app_data.map(|folder| {
        folder
            .join("Programs")
            .join("Microsoft VS Code")
            .join("Code.exe")
    });
    const CANDIDATES: &[&str] = &[
        r"C:\Program Files\Beyond Compare 5\BCompare.exe",
        r"C:\Program Files (x86)\Beyond Compare 4\BCompare.exe",
        r"C:\Program Files\Beyond Compare 4\BCompare.exe",
        r"C:\Program Files (x86)\Beyond Compare 3\BCompare.exe",
        r"C:\Program Files\Beyond Compare 3\BCompare.exe",
        r"C:\Program Files (x86)\WinMerge\WinMergeU.exe",
        r"C:\Program Files\WinMerge\WinMergeU.exe",
        r"C:\Program Files (x86)\Araxis\Araxis Merge\compare.exe",
        r"C:\Program Files\Araxis\Araxis Merge\compare.exe",
        r"C:\Program Files (x86)\Perforce\p4merge.exe",
        r"C:\Program Files\Perforce\p4merge.exe",
        r"c:\Program Files\totalcmd\totalcmd64.exe",
        r"c:\Program Files (x86)\totalcmd\totalcmd.exe",
        r"c:\totalcmd\totalcmd64.exe",
        r"c:\totalcmd\totalcmd.exe",
    ];
    CANDIDATES
        .iter()
        .map(PathBuf::from)
        .chain(vscode_user)
        .chain([
            PathBuf::from(r"C:\Program Files\Microsoft VS Code\Code.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Microsoft VS Code\Code.exe"),
        ])
        .find(|path| exists(path))
        .map(|path| DiffApp {
            arguments: diff_arguments(&path),
            path,
        })
}

fn diff_arguments(path: &Path) -> Vec<String> {
    let lower = path.to_string_lossy().to_lowercase();
    if lower.contains("totalcmd.exe") || lower.contains("totalcmd64.exe") {
        vec!["/S=C".into()]
    } else if lower.contains("code.exe") {
        vec!["--diff".into()]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ansi(bytes: &[u8], _: Option<u32>) -> String {
        bytes.iter().map(|&byte| char::from(byte)).collect()
    }

    #[test]
    fn dto_round_trips_and_matches_original_layout() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("clips.dto");
        let first = ExportedClip {
            description: "안녕 hello".into(),
            formats: Formats::from([
                (Format::UnicodeText, "안녕 hello".as_bytes().to_vec()),
                (Format::Html, b"<b>hello</b>".to_vec()),
            ]),
        };
        let second = ExportedClip {
            description: "CF_DIB".into(),
            formats: Formats::from([(Format::Dib, vec![1, 2, 3, 4])]),
        };
        fs::write(&path, b"old").unwrap();
        write_dto(&path, &[first.clone(), second.clone()]).unwrap();

        let connection = Connection::open(&path).unwrap();
        let (size, compressed): (i64, Vec<u8>) = connection
            .query_row(
                "SELECT lOriginalSize, ooData FROM Data WHERE strClipBoardFormat = 'CF_UNICODETEXT'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let mut raw = Vec::new();
        ZlibDecoder::new(compressed.as_slice())
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(raw, utf16_with_nul("안녕 hello"));
        assert_eq!(size as usize, raw.len());
        let versions: Vec<i64> = connection
            .prepare("SELECT lVersion FROM Main")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(versions, [1, 1]);
        drop(connection);

        assert_eq!(read_dto(&path, ansi).unwrap(), [second, first]);
    }

    #[test]
    fn dto_import_reads_ansi_only_clips_and_skips_other_versions() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ansi.dto");
        write_dto(
            &path,
            &[ExportedClip {
                description: "plain".into(),
                formats: Formats::from([(Format::Other("CF_TEXT".into()), b"plain\0".to_vec())]),
            }],
        )
        .unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .execute("INSERT INTO Main(lVersion, mText) VALUES (2, 'future')", [])
            .unwrap();
        drop(connection);

        let clips = read_dto(&path, ansi).unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].formats[&Format::UnicodeText], b"plain");

        let other = folder.path().join("other.db");
        Connection::open(&other)
            .unwrap()
            .execute_batch("CREATE TABLE Something(x)")
            .unwrap();
        assert!(matches!(
            read_dto(&other, ansi),
            Err(TransferError::NotAnExport)
        ));
    }

    #[test]
    fn exported_files_are_numbered_like_original_ditto() {
        let chosen = Path::new("out").join("clip.txt");
        assert_eq!(
            numbered_paths(&chosen, 1, false, |_| false),
            [chosen.as_path()]
        );
        assert_eq!(
            numbered_paths(&chosen, 1, true, |_| false),
            [Path::new("out").join("clip_1.txt")]
        );
        let taken = [
            Path::new("out").join("clip.txt"),
            Path::new("out").join("clip_2.txt"),
        ];
        assert_eq!(
            numbered_paths(&chosen, 1, false, |path| taken
                .iter()
                .any(|taken| taken == path)),
            [Path::new("out").join("clip_1.txt")]
        );
        assert_eq!(
            numbered_paths(&chosen, 3, true, |path| taken
                .iter()
                .any(|taken| taken == path)),
            [
                Path::new("out").join("clip_1.txt"),
                Path::new("out").join("clip_3.txt"),
                Path::new("out").join("clip_4.txt"),
            ]
        );
    }

    #[test]
    fn text_exports_use_utf16_with_bom_or_ansi() {
        let unicode = Formats::from([(Format::UnicodeText, "é".as_bytes().to_vec())]);
        assert_eq!(text_file_bytes(&unicode).unwrap(), [0xFF, 0xFE, 0xE9, 0x00]);
        let ansi = Formats::from([(Format::Other("CF_TEXT".into()), b"abc\0".to_vec())]);
        assert_eq!(text_file_bytes(&ansi).unwrap(), b"abc");
        assert!(text_file_bytes(&Formats::from([(Format::Dib, vec![1])])).is_none());

        assert_eq!(compare_file_bytes(&unicode, true).unwrap(), "é".as_bytes());
        assert!(compare_file_bytes(&unicode, false).is_none());
        assert_eq!(compare_file_bytes(&ansi, false).unwrap(), b"abc");
    }

    #[test]
    fn diff_app_prefers_option_then_known_installs() {
        let configured = find_diff_app(r#""C:\Tools\Code.exe""#, None, |_| false).unwrap();
        assert_eq!(configured.path, PathBuf::from(r"C:\Tools\Code.exe"));
        assert_eq!(configured.arguments, ["--diff"]);
        let total = find_diff_app(r"D:\TotalCmd64.exe", None, |_| false).unwrap();
        assert_eq!(total.arguments, ["/S=C"]);

        let winmerge = PathBuf::from(r"C:\Program Files\WinMerge\WinMergeU.exe");
        let found = find_diff_app("", None, |path| path == winmerge).unwrap();
        assert_eq!(found.path, winmerge);
        assert!(found.arguments.is_empty());

        let local = Path::new(r"C:\Users\me\AppData\Local");
        let code = local
            .join("Programs")
            .join("Microsoft VS Code")
            .join("Code.exe");
        let found = find_diff_app("  ", Some(local), |path| path == code).unwrap();
        assert_eq!(found.arguments, ["--diff"]);
        assert!(find_diff_app("", Some(local), |_| false).is_none());
    }

    #[test]
    fn dragged_clips_get_numbered_or_custom_file_names() {
        let directory = Path::new("drag");
        let taken = directory.join("text_1.txt");
        let paths = drag_file_paths(
            directory,
            &[DragFile::Text, DragFile::Image, DragFile::Text],
            None,
            |path| path == taken,
        );
        assert_eq!(
            paths,
            [
                directory.join("text_2.txt"),
                directory.join("image_3.png"),
                directory.join("text_4.txt"),
            ]
        );

        let named = drag_file_paths(
            directory,
            &[DragFile::Text, DragFile::Text, DragFile::Image],
            Some("notes"),
            |_| true,
        );
        assert_eq!(
            named,
            [
                directory.join("notes.txt"),
                directory.join("notes_2.txt"),
                directory.join("notes.png"),
            ]
        );

        assert_eq!(drag_file_name(r#" a<b>:c"d/e\f|g?h*i. "#), "abcdefghi");
        assert_eq!(drag_file_name(" ..\t"), "");
    }

    #[test]
    fn drop_files_lists_wide_paths_after_the_header() {
        let data = drop_files(&[r"C:\a.txt".into(), "b".into()]);
        assert_eq!(
            &data[..20],
            &[20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]
        );
        let units: Vec<u16> = data[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        let expected: Vec<u16> = "C:\\a.txt\0b\0\0".encode_utf16().collect();
        assert_eq!(units, expected);
    }
}
