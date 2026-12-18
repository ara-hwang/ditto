//! Import/Export and Compare commands of the Quick Paste window.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use ditto_core::transfer::{self, DragFile, ExportedClip};
use ditto_core::{Format, Formats, History, Settings};
use image::{DynamicImage, ImageFormat};

use crate::paste::{self, PasteMode};
use crate::preview;
use crate::win32::ClipExport;

/// Adds every clip of an original Ditto `.dto` file to the top of the history,
/// the way original Ditto's Import Clip(s) does, and returns how many it added.
pub fn import_clips(history: &mut History, path: &Path) -> Result<usize> {
    let clips = transfer::read_dto(path, preview::decode_legacy_ansi)?;
    // `read_dto` lists the last exported clip first; adding them in that
    // order leaves the first exported clip on top, as in original Ditto.
    for clip in &clips {
        let description = preview::description(&clip.formats);
        let description = if description.is_empty() {
            clip.description.as_str()
        } else {
            description.as_str()
        };
        let thumbnail = preview::thumbnail(&clip.formats);
        history.save_combined_clip(&clip.formats, description, thumbnail.as_deref())?;
    }
    Ok(clips.len())
}

/// The filters, default extension and title key of the save dialog for `kind`.
pub fn save_filters(
    kind: ClipExport,
    lang: &crate::language::Language,
) -> (Vec<(String, &'static str)>, &'static str) {
    match kind {
        ClipExport::Clips => (vec![(lang.file_filter_exported_clips(), "*.dto")], "dto"),
        ClipExport::Text => (vec![(lang.file_filter_text_clips(), "*.txt")], "txt"),
        ClipExport::Image => (
            vec![
                ("PNG (*.png)".into(), "*.png"),
                ("BMP (*.bmp)".into(), "*.bmp"),
            ],
            "png",
        ),
    }
}

/// Writes the clips with `ids` to `chosen`. A `.dto` export holds every clip
/// in one file; text and image exports write one file per clip, numbering the
/// names the way original Ditto does. Returns how many clips were written.
pub fn export_clips(
    history: &History,
    ids: &[i64],
    kind: ClipExport,
    chosen: &Path,
) -> Result<usize> {
    let clips = ids
        .iter()
        .map(|&id| history.formats(id))
        .collect::<Result<Vec<_>, _>>()?;
    match kind {
        ClipExport::Clips => {
            let clips: Vec<_> = clips
                .into_iter()
                .filter(|formats| !formats.is_empty())
                .map(|formats| ExportedClip {
                    description: preview::description(&formats),
                    formats,
                })
                .collect();
            transfer::write_dto(chosen, &clips)?;
            Ok(clips.len())
        }
        ClipExport::Text => {
            let files: Vec<_> = clips.iter().filter_map(transfer::text_file_bytes).collect();
            write_numbered(chosen, ids.len(), files, |path, bytes| {
                fs::write(path, bytes).map_err(Into::into)
            })
        }
        ClipExport::Image => {
            let format = image_format(chosen);
            let images: Vec<_> = clips.iter().filter_map(preview::clipboard_image).collect();
            write_numbered(chosen, ids.len(), images, |path, image| {
                image
                    .save_with_format(path, format)
                    .with_context(|| path.display().to_string())
            })
        }
    }
}

fn write_numbered<T>(
    chosen: &Path,
    selected: usize,
    items: Vec<T>,
    mut write: impl FnMut(&Path, T) -> Result<()>,
) -> Result<usize> {
    if items.is_empty() {
        return Ok(0);
    }
    let paths = transfer::numbered_paths(chosen, items.len(), selected > 1, Path::exists);
    let mut written = 0;
    for (path, item) in paths.iter().zip(items) {
        write(path, item)?;
        written += 1;
    }
    Ok(written)
}

fn image_format(path: &Path) -> ImageFormat {
    match path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .as_deref()
    {
        Some("bmp") => ImageFormat::Bmp,
        _ => ImageFormat::Png,
    }
}

pub enum CompareError {
    NoText,
    NoApp,
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for CompareError {
    fn from(error: E) -> Self {
        Self::Failed(error.into())
    }
}

/// Writes both clips to text files and opens them in the compare program, as
/// original Ditto's `CClipCompare::Compare` does.
pub fn compare_clips(
    history: &History,
    left: i64,
    right: i64,
    diff_app: &str,
) -> Result<(), CompareError> {
    let left_formats = history.formats(left)?;
    let right_formats = history.formats(right)?;
    let has_unicode = |formats: &Formats| {
        formats
            .get(&Format::UnicodeText)
            .is_some_and(|text| !text.is_empty())
    };
    let both_unicode = has_unicode(&left_formats) && has_unicode(&right_formats);
    let (Some(left_text), Some(right_text)) = (
        transfer::compare_file_bytes(&left_formats, both_unicode),
        transfer::compare_file_bytes(&right_formats, both_unicode),
    ) else {
        return Err(CompareError::NoText);
    };
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let app = transfer::find_diff_app(diff_app, local_app_data.as_deref(), Path::exists)
        .ok_or(CompareError::NoApp)?;
    let folder = std::env::temp_dir().join("Ditto").join("ClipCompare");
    fs::create_dir_all(&folder)?;
    let left_path = folder.join(format!("ditto_compare_{left}.txt"));
    let right_path = folder.join(format!("ditto_compare_{right}.txt"));
    fs::write(&left_path, left_text)?;
    fs::write(&right_path, right_text)?;
    Command::new(&app.path)
        .args(&app.arguments)
        .arg(&left_path)
        .arg(&right_path)
        .spawn()
        .with_context(|| app.path.display().to_string())?;
    Ok(())
}

/// What clips dragged out of the Quick Paste window offer to the drop target.
pub struct DragData {
    /// The formats a paste of the clips would put on the clipboard.
    pub formats: Formats,
    /// A `CF_HDROP` of files written for the clips, when they hold no files.
    pub file_drop: Option<Vec<u8>>,
}

/// Original Ditto removes its dragged files once they are an hour old.
const DRAG_FILE_AGE: Duration = Duration::from_secs(60 * 60);

/// Gets the clips with `ids` ready to drag, as original Ditto's
/// `COleClipSource::DoDelayRender` does: every format of the clips, or with
/// `files_only` (Ctrl held) only their files, plus text and image files
/// written to `folder` when the clips hold no files of their own and
/// `files_only` or the "Add file drop when dragging clips" option asks for them.
pub fn drag_data(
    history: &History,
    ids: &[i64],
    settings: &Settings,
    files_only: bool,
    file_name: Option<&str>,
    folder: &Path,
) -> Result<DragData> {
    let clips = ids
        .iter()
        .map(|&id| history.formats(id))
        .collect::<Result<Vec<_>, _>>()?;
    let prepared = paste::prepare(clips.clone(), PasteMode::Normal, settings)?;
    let has_files = prepared.contains_key(&Format::FileDrop);
    let formats = if files_only {
        prepared
            .into_iter()
            .filter(|(format, _)| *format == Format::FileDrop)
            .collect()
    } else {
        prepared
    };
    let file_drop = if !has_files && (files_only || settings.file_drop_on_drag) {
        write_drag_files(&clips, file_name, folder)?
    } else {
        None
    };
    Ok(DragData { formats, file_drop })
}

enum DragItem {
    Text(Vec<u8>),
    Image(DynamicImage),
}

fn write_drag_files(
    clips: &[Formats],
    file_name: Option<&str>,
    folder: &Path,
) -> Result<Option<Vec<u8>>> {
    let items: Vec<_> = clips
        .iter()
        .filter_map(|formats| {
            if let Some(text) = transfer::text_file_bytes(formats) {
                Some((DragFile::Text, DragItem::Text(text)))
            } else {
                preview::clipboard_image(formats)
                    .map(|image| (DragFile::Image, DragItem::Image(image)))
            }
        })
        .collect();
    if items.is_empty() {
        return Ok(None);
    }
    fs::create_dir_all(folder).with_context(|| folder.display().to_string())?;
    remove_old_drag_files(folder, SystemTime::now());
    let kinds: Vec<_> = items.iter().map(|(kind, _)| *kind).collect();
    let paths = transfer::drag_file_paths(folder, &kinds, file_name, Path::exists);
    let mut written = Vec::with_capacity(paths.len());
    for (path, (_, item)) in paths.iter().zip(items) {
        match item {
            DragItem::Text(bytes) => fs::write(path, bytes),
            DragItem::Image(image) => image
                .save_with_format(path, ImageFormat::Png)
                .map_err(std::io::Error::other),
        }
        .with_context(|| path.display().to_string())?;
        written.push(path.to_string_lossy().into_owned());
    }
    Ok(Some(transfer::drop_files(&written)))
}

fn remove_old_drag_files(folder: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > DRAG_FILE_AGE);
        if old && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Where dragged clips are written as files.
pub fn drag_folder() -> PathBuf {
    std::env::temp_dir().join("Ditto").join("DragFiles")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_text_and_images_are_numbered_and_dto_imports_back() {
        let folder = tempfile::tempdir().unwrap();
        let database = folder.path().join("history.sqlite3");
        let mut history = History::open(&database).unwrap();
        history.capture("first").unwrap();
        history.capture("second").unwrap();
        let ids: Vec<i64> = history
            .search("", 10)
            .unwrap()
            .into_iter()
            .map(|clip| clip.id)
            .collect();
        assert_eq!(ids.len(), 2);

        let text = folder.path().join("clip.txt");
        assert_eq!(
            export_clips(&history, &ids, ClipExport::Text, &text).unwrap(),
            2
        );
        let first = fs::read(folder.path().join("clip_1.txt")).unwrap();
        assert_eq!(&first[..2], [0xFF, 0xFE]);
        assert!(folder.path().join("clip_2.txt").exists());
        assert!(!text.exists());
        assert_eq!(
            export_clips(
                &history,
                &ids,
                ClipExport::Image,
                &folder.path().join("a.png")
            )
            .unwrap(),
            0
        );

        let dto = folder.path().join("clips.dto");
        assert_eq!(
            export_clips(&history, &ids, ClipExport::Clips, &dto).unwrap(),
            2
        );
        let mut other = History::open(folder.path().join("other.sqlite3")).unwrap();
        assert_eq!(import_clips(&mut other, &dto).unwrap(), 2);
        let imported: Vec<_> = other
            .search("", 10)
            .unwrap()
            .into_iter()
            .map(|clip| other.text(clip.id).unwrap().unwrap())
            .collect();
        let original: Vec<_> = ids
            .iter()
            .map(|&id| history.text(id).unwrap().unwrap())
            .collect();
        assert_eq!(imported, original);
    }

    #[test]
    fn dragged_clips_offer_their_formats_and_text_files() {
        let folder = tempfile::tempdir().unwrap();
        let mut history = History::open(folder.path().join("history.sqlite3")).unwrap();
        history.capture("first").unwrap();
        history.capture("second").unwrap();
        let ids: Vec<i64> = history
            .search("", 10)
            .unwrap()
            .into_iter()
            .map(|clip| clip.id)
            .collect();
        let drag = folder.path().join("drag");
        let mut settings = Settings::default();

        let data = drag_data(&history, &ids, &settings, false, None, &drag).unwrap();
        assert!(data.formats.contains_key(&Format::UnicodeText));
        let paths = preview::file_paths(&data.file_drop.unwrap()).unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths[0].ends_with("text_1.txt"));
        assert!(paths[1].ends_with("text_2.txt"));
        let first = fs::read(&paths[0]).unwrap();
        assert_eq!(&first[..2], [0xFF, 0xFE]);

        let named = drag_data(&history, &ids[..1], &settings, true, Some("notes"), &drag).unwrap();
        assert!(named.formats.is_empty());
        let paths = preview::file_paths(&named.file_drop.unwrap()).unwrap();
        assert_eq!(paths.len(), 1);
        assert!(paths[0].ends_with("notes.txt"));

        settings.file_drop_on_drag = false;
        let plain = drag_data(&history, &ids, &settings, false, None, &drag).unwrap();
        assert!(plain.file_drop.is_none());
        assert!(!plain.formats.is_empty());
    }

    #[test]
    fn old_dragged_files_are_removed() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("text_1.txt");
        fs::write(&file, b"x").unwrap();
        remove_old_drag_files(folder.path(), SystemTime::now());
        assert!(file.exists());
        remove_old_drag_files(folder.path(), SystemTime::now() + DRAG_FILE_AGE * 2);
        assert!(!file.exists());
    }

    #[test]
    fn image_exports_follow_the_chosen_extension() {
        assert_eq!(image_format(Path::new("a.BMP")), ImageFormat::Bmp);
        assert_eq!(image_format(Path::new("a.png")), ImageFormat::Png);
        assert_eq!(image_format(Path::new("a")), ImageFormat::Png);
    }
}
