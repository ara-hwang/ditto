use std::io::Cursor;
use std::path::Path;

use anyhow::Result;
use ditto_core::paste::{TextTransform, join, separator};
use ditto_core::{Format, Formats, Settings};
use image::{DynamicImage, GenericImage, ImageFormat, ImageReader, Limits};
use windows::Win32::Globalization::{
    ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetTimeFormatEx, TIME_FORMAT_FLAGS,
};
use windows::Win32::System::Com::CoCreateGuid;
use windows::core::PCWSTR;

use crate::preview;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PasteMode {
    Normal,
    Text(TextTransform),
    Images { horizontal: bool },
    KeepOrder,
    Guid,
    AsImage,
}

use TextTransform::*;

impl PasteMode {
    pub const SPECIAL: &[(&str, Self)] = &[
        ("Plain Text Only", Self::Text(Plain)),
        ("UPPER CASE", Self::Text(Upper)),
        ("lower case", Self::Text(Lower)),
        ("Capitalize Case", Self::Text(Capitalize)),
        ("Sentence case", Self::Text(Sentence)),
        ("Invert Case", Self::Text(Invert)),
        ("Trim White Space", Self::Text(Trim)),
        ("Posixify/Paths", Self::Text(Posixify)),
        ("CamelCase", Self::Text(Camel)),
        ("Ascii Text Only", Self::Text(Ascii)),
        ("Remove Line Feeds", Self::Text(RemoveLineFeeds)),
        ("Paste + One Line Feed", Self::Text(AddLineFeeds(1))),
        ("Paste + Two Line Feeds", Self::Text(AddLineFeeds(2))),
        ("Paste + Current Time", Self::Text(CurrentTime)),
        (
            "Multiple Images Horizontally",
            Self::Images { horizontal: true },
        ),
        (
            "Multiple Images Vertically",
            Self::Images { horizontal: false },
        ),
        ("Paste, Don't Change Clip Order", Self::KeepOrder),
        ("Typoglycemia", Self::Text(Typoglycemia)),
        ("Slugify", Self::Text(Slugify)),
        ("Paste new Guid", Self::Guid),
        ("Paste as Image", Self::AsImage),
    ];
}

pub fn prepare(clips: Vec<Formats>, mode: PasteMode, settings: &Settings) -> Result<Formats> {
    if mode == PasteMode::Guid {
        let guid = unsafe { CoCreateGuid()? };
        return Ok(text_formats(format!("{guid:?}").to_lowercase()));
    }
    let mut clips = clips;
    let mut data = match (mode, clips.len()) {
        (_, 0) => Formats::new(),
        (PasteMode::Text(transform), _) => {
            return transform_formats(&clips, transform, settings);
        }
        (_, 1) => clips.pop().unwrap_or_default(),
        (PasteMode::Images { horizontal }, _) => {
            let mut images: Vec<_> = clips.iter().filter_map(preview::clipboard_image).collect();
            if settings.multi_paste_reverse {
                images.reverse();
            }
            if images.is_empty() {
                clips.remove(0)
            } else {
                encode_image(&combine_images(images, horizontal)?)?
            }
        }
        _ => aggregate(&clips, settings),
    };
    if mode == PasteMode::AsImage
        && let Some(path) = data.get(&Format::UnicodeText)
        && let Ok(image) = read_image(Path::new(String::from_utf8_lossy(path).trim()))
    {
        data = encode_image(&image)?;
    }
    Ok(data)
}

fn text_formats(text: String) -> Formats {
    Formats::from([(Format::UnicodeText, text.into_bytes())])
}

fn path_text(format: &Formats) -> Option<Vec<u8>> {
    let paths = preview::file_paths(format.get(&Format::FileDrop)?)?;
    (!paths.is_empty()).then(|| {
        paths
            .into_iter()
            .map(|path| format!("{path}\r\n"))
            .collect::<String>()
            .into_bytes()
    })
}

fn transform_formats(
    clips: &[Formats],
    transform: TextTransform,
    settings: &Settings,
) -> Result<Formats> {
    let parts: Vec<_> = clips
        .iter()
        .map(|clip| {
            clip.get(&Format::UnicodeText)
                .cloned()
                .or_else(|| path_text(clip))
        })
        .collect();
    let separator = separator(&settings.multi_paste_separator);
    let now = if transform == CurrentTime {
        local_time()?
    } else {
        String::new()
    };
    let mut formats = join(&parts, separator.as_bytes(), settings.multi_paste_reverse).map_or_else(
        Formats::new,
        |text| {
            text_formats(transform.apply(
                &String::from_utf8_lossy(&text),
                &now,
                &settings.slugify_separator,
                |len| rand::random_range(0..len),
            ))
        },
    );
    if let [clip] = clips
        && let Some(data) = clip.get(&Format::Rtf)
        && let Some(rtf) = transform_rtf(data, transform, &now)
    {
        formats.insert(Format::Rtf, rtf);
    }
    Ok(formats)
}

fn transform_rtf(data: &[u8], transform: TextTransform, now: &str) -> Option<Vec<u8>> {
    let data = rtf_body(data)?;
    let mut result = match transform {
        RemoveLineFeeds => {
            let mut result = Vec::new();
            let mut rest = data;
            while !rest.is_empty() {
                if let Some(tail) = rest
                    .strip_prefix(b"\\par\r\n")
                    .or_else(|| rest.strip_prefix(b"\\par "))
                    .or_else(|| rest.strip_prefix(b"\\line "))
                {
                    result.push(b' ');
                    rest = tail;
                } else {
                    result.push(rest[0]);
                    rest = &rest[1..];
                }
            }
            result
        }
        AddLineFeeds(_) | CurrentTime => {
            let end = data.iter().rposition(|&b| b == b'}')?;
            let mut result = data[..end].to_vec();
            match transform {
                AddLineFeeds(count) => result.extend(b"\\par\r\n".repeat(count.into())),
                _ => {
                    result.extend_from_slice(b"\\par\r\n\\par\r\n");
                    append_rtf_text(&mut result, now);
                }
            }
            result.extend_from_slice(&data[end..]);
            result
        }
        _ => return None,
    };
    result.push(0);
    Some(result)
}

fn local_time() -> Result<String> {
    let mut date = [0; 128];
    let mut time = [0; 128];
    let null = PCWSTR::null();
    let date_len = unsafe {
        GetDateFormatEx(
            null,
            ENUM_DATE_FORMATS_FLAGS::default(),
            None,
            null,
            Some(&mut date),
            null,
        )
    };
    let time_len = unsafe {
        GetTimeFormatEx(
            null,
            TIME_FORMAT_FLAGS::default(),
            None,
            null,
            Some(&mut time),
        )
    };
    anyhow::ensure!(
        date_len > 0 && time_len > 0,
        "Could not format the current time."
    );
    Ok(format!(
        "{} {}",
        String::from_utf16_lossy(&date[..date_len as usize - 1]),
        String::from_utf16_lossy(&time[..time_len as usize - 1])
    ))
}

fn aggregate(clips: &[Formats], settings: &Settings) -> Formats {
    let sep = separator(&settings.multi_paste_separator);
    let mut result = Formats::new();
    for format in [
        Format::UnicodeText,
        Format::Rtf,
        Format::Html,
        Format::FileDrop,
    ] {
        let parts: Vec<_> = clips
            .iter()
            .map(|clip| clip.get(&format).map(Vec::as_slice))
            .collect();
        let combined = match format {
            Format::UnicodeText => join(&parts, sep.as_bytes(), settings.multi_paste_reverse),
            Format::Rtf => join_rtf(&parts, &sep, settings.multi_paste_reverse),
            Format::Html => join_html(&parts, &sep, settings.multi_paste_reverse),
            Format::FileDrop => join_files(&parts, settings.multi_paste_reverse),
            _ => unreachable!(),
        };
        result.extend(combined.map(|bytes| (format, bytes)));
    }
    if result.is_empty() {
        return clips[0].clone();
    }
    result
}

fn rtf_body(data: &[u8]) -> Option<&[u8]> {
    let prefix = data.split(|&b| b == 0).next()?;
    prefix.starts_with(b"{\\rtf").then_some(prefix)
}

fn append_rtf_text(result: &mut Vec<u8>, text: &str) {
    for unit in text.encode_utf16() {
        match unit {
            92 | 123 | 125 => result.extend([b'\\', unit as u8]),
            32..=126 => result.push(unit as u8),
            _ => result.extend(format!("\\u{}?", unit as i16).bytes()),
        }
    }
}

fn join_rtf(parts: &[Option<&[u8]>], sep: &str, reverse: bool) -> Option<Vec<u8>> {
    let mut separator = Vec::new();
    for (position, line) in sep.split("\r\n").enumerate() {
        if position > 0 {
            separator.extend_from_slice(b"\\par ");
        }
        append_rtf_text(&mut separator, line);
    }
    let parts: Vec<_> = parts
        .iter()
        .map(|part| {
            let data = rtf_body((*part)?)?;
            let end = data.iter().rposition(|&b| b == b'}')?;
            Some(&data[..end])
        })
        .collect();
    let first = if reverse {
        parts.iter().rposition(Option::is_some)
    } else {
        parts.iter().position(Option::is_some)
    }?;
    let parts: Vec<_> = parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            let data = (*part)?;
            if index == first {
                Some(data)
            } else {
                data.get(6..)
            }
        })
        .collect();
    let mut data = join(&parts, &separator, reverse)?;
    data.extend_from_slice(b"}\0");
    Some(data)
}

fn html_field<'a>(data: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    data.split(|&b| b == b'\n').take(12).find_map(|line| {
        let line = line.strip_prefix(key)?;
        Some(line.strip_suffix(b"\r").unwrap_or(line))
    })
}

fn html_fragment(data: &[u8]) -> Option<&[u8]> {
    let number = |key: &[u8]| {
        std::str::from_utf8(html_field(data, key)?)
            .ok()?
            .trim()
            .parse::<usize>()
            .ok()
    };
    let fragment = data
        .get(number(b"StartFragment:")?..number(b"EndFragment:")?)?
        .trim_ascii();
    (!fragment.is_empty()).then_some(fragment)
}

fn join_html(parts: &[Option<&[u8]>], separator: &str, reverse: bool) -> Option<Vec<u8>> {
    let sep = separator
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace("\r\n", "<br>");
    let fragments: Vec<_> = parts.iter().map(|part| html_fragment((*part)?)).collect();
    let fragment = join(&fragments, sep.as_bytes(), reverse)?;
    let mut ordered: Vec<_> = parts.iter().flatten().copied().collect();
    if reverse {
        ordered.reverse();
    }
    let field = |key| {
        ordered.iter().find_map(|part| {
            let value = std::str::from_utf8(html_field(part, key)?).ok()?;
            (!value.is_empty()).then_some(value)
        })
    };
    let version = field(b"Version:").unwrap_or("0.9");
    let url = field(b"SourceURL:").unwrap_or("");
    let header = |start_html: usize, end_html: usize, start: usize, end: usize| {
        format!(
            "Version:{version}\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start:010}\r\nEndFragment:{end:010}\r\nSourceURL:{url}\r\n"
        )
    };
    let before = b"<html><body>\r\n<!--StartFragment-->";
    let after = b"<!--EndFragment-->\r\n</body></html>";
    let start_html = header(0, 0, 0, 0).len();
    let start = start_html + before.len();
    let end = start + fragment.len();
    let mut result = header(start_html, end + after.len(), start, end).into_bytes();
    result.extend_from_slice(before);
    result.extend(fragment);
    result.extend_from_slice(after);
    result.push(0);
    Some(result)
}

fn join_files(parts: &[Option<&[u8]>], reverse: bool) -> Option<Vec<u8>> {
    let parts: Vec<_> = parts
        .iter()
        .map(|part| {
            let paths = preview::file_paths((*part)?)?;
            (!paths.is_empty()).then(|| {
                paths
                    .into_iter()
                    .flat_map(|name| {
                        name.encode_utf16()
                            .chain([0])
                            .flat_map(u16::to_le_bytes)
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut result = vec![0; 20];
    result[0] = 20;
    result[16] = 1;
    result.extend(join(&parts, b"", reverse)?);
    result.extend([0; 2]);
    Some(result)
}

fn read_image(path: &Path) -> Result<DynamicImage> {
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    reader.limits(limits);
    Ok(reader.decode()?)
}

fn encode_image(image: &DynamicImage) -> Result<Formats> {
    let mut bmp = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(image.to_rgb8()).write_to(&mut bmp, ImageFormat::Bmp)?;
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png)?;
    Ok(Formats::from([
        (Format::Dib, bmp.into_inner().split_off(14)),
        (Format::Png, png.into_inner()),
    ]))
}

fn combine_images(images: Vec<DynamicImage>, horizontal: bool) -> Result<DynamicImage> {
    let dimensions = images.iter().map(|image| (image.width(), image.height()));
    let (width, height) = dimensions.fold((0u64, 0u64), |(w, h), (iw, ih)| {
        let (iw, ih) = (u64::from(iw), u64::from(ih));
        if horizontal {
            (w + iw, h.max(ih))
        } else {
            (w.max(iw), h + ih)
        }
    });
    anyhow::ensure!(
        width <= 16_384 && height <= 16_384 && width * height <= 32_000_000,
        "The combined image is too large."
    );
    let mut canvas = DynamicImage::new_rgb8(width as u32, height as u32);
    let (mut x, mut y) = (0, 0);
    for image in images {
        canvas.copy_from(&image, x, y)?;
        if horizontal {
            x += image.width();
        } else {
            y += image.height();
        }
    }
    Ok(canvas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepares_slug_with_configured_separator() -> Result<()> {
        for (separator, expected) in [("__", "one__two"), ("", "onetwo")] {
            let settings = Settings {
                slugify_separator: separator.into(),
                ..Settings::default()
            };
            assert_eq!(
                prepare(
                    vec![text_formats("One Two".into())],
                    PasteMode::Text(Slugify),
                    &settings,
                )?,
                text_formats(expected.into())
            );
        }
        Ok(())
    }

    #[test]
    fn plain_text_and_transforms_do_not_republish_rich_formats() -> Result<()> {
        let mut first = text_formats("nEW".into());
        first.insert(Format::Rtf, b"{\\rtf1 nEW}\0".to_vec());
        let second = text_formats("old".into());
        let clips = vec![first, second];
        let plain = prepare(clips.clone(), PasteMode::Text(Plain), &Settings::default())?;
        assert_eq!(plain, text_formats("old\r\nnEW".into()));
        let transformed = prepare(
            clips,
            PasteMode::Text(RemoveLineFeeds),
            &Settings::default(),
        )?;
        assert_eq!(transformed, text_formats("old nEW".into()));
        Ok(())
    }

    #[test]
    fn combines_native_rich_formats_with_valid_offsets_and_terminators() {
        let html = b"StartFragment:00000046\r\nEndFragment:00000054\r\n<b>x</b>\0";
        assert_eq!(html_fragment(html), Some(b"<b>x</b>".as_slice()));
        let combined = join_html(&[Some(html), Some(html)], "\r\n", false).unwrap();
        assert_eq!(
            html_fragment(&combined),
            Some(b"<b>x</b><br><b>x</b>".as_slice())
        );
        let rtf = join_rtf(
            &[Some(b"{\\rtf1 one}\0"), Some(b"{\\rtf1 two}\0")],
            "\r\n",
            false,
        );
        assert_eq!(rtf.unwrap(), b"{\\rtf1 one\\par  two}\0");
    }

    #[test]
    fn combines_images_in_either_direction_and_creates_a_guid() -> Result<()> {
        let a = DynamicImage::new_rgb8(2, 3);
        let b = DynamicImage::new_rgb8(4, 2);
        let h = combine_images(vec![a.clone(), b.clone()], true)?;
        assert_eq!((h.width(), h.height()), (6, 3));
        let v = combine_images(vec![a, b], false)?;
        assert_eq!((v.width(), v.height()), (4, 5));
        let output = prepare(vec![], PasteMode::Guid, &Settings::default())?;
        let guid = std::str::from_utf8(&output[&Format::UnicodeText])?;
        assert_eq!(
            guid.split('-').map(str::len).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        Ok(())
    }

    #[test]
    fn rgba_image_produces_a_bi_rgb_dib_and_preserves_png_alpha() -> Result<()> {
        let pixel = image::Rgba([46, 139, 87, 128]);
        let formats = encode_image(&DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            2, 1, pixel,
        )))?;
        let dib = &formats[&Format::Dib];
        assert_eq!(&dib[0..4], &40u32.to_le_bytes());
        assert_eq!(&dib[14..16], &24u16.to_le_bytes());
        assert_eq!(&dib[16..20], &0u32.to_le_bytes());
        assert_eq!(&dib[40..43], &[87, 139, 46]);
        assert_eq!(
            image::load_from_memory(&formats[&Format::Png])?
                .to_rgba8()
                .get_pixel(0, 0),
            &pixel
        );
        Ok(())
    }
}
