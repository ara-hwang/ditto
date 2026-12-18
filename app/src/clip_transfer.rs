//! Import/Export and Compare commands of the Quick Paste window.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result};
use ditto_core::transfer::{self, ExportedClip};
use ditto_core::{Format, Formats, History};
use image::ImageFormat;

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
    fn image_exports_follow_the_chosen_extension() {
        assert_eq!(image_format(Path::new("a.BMP")), ImageFormat::Bmp);
        assert_eq!(image_format(Path::new("a.png")), ImageFormat::Png);
        assert_eq!(image_format(Path::new("a")), ImageFormat::Png);
    }
}
