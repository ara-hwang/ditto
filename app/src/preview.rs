use std::io::Cursor;

use ditto_core::rich_text::RichDocument;
use ditto_core::{Format, Formats};
use image::codecs::{bmp::BmpDecoder, png::PngDecoder};
use image::{DynamicImage, ImageDecoder, ImageFormat, Limits};
use windows::Win32::Globalization::{
    CP_ACP, GetLocaleInfoW, LOCALE_IDEFAULTANSICODEPAGE, LOCALE_RETURN_NUMBER,
    MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
};

pub fn description(formats: &Formats) -> String {
    if let Some(text) = formats.get(&Format::UnicodeText) {
        return String::from_utf8_lossy(text).into_owned();
    }
    if let Some(files) = formats.get(&Format::FileDrop)
        && let Some(description) = describe_files(files)
    {
        return description;
    }
    formats
        .first_key_value()
        .map_or_else(String::new, |(format, _)| format.name().into())
}

pub struct FullContent {
    pub text: String,
    pub image: Option<(Vec<u8>, u32, u32)>,
    pub rtf: Option<RichDocument>,
    pub html: Option<RichDocument>,
}

pub fn full_content(formats: &Formats, fallback: &str) -> FullContent {
    let rtf = formats
        .get(&Format::Rtf)
        .map(|bytes| RichDocument::from_rtf(bytes))
        .filter(|doc| !doc.runs.is_empty());
    let html = formats
        .get(&Format::Html)
        .map(|bytes| RichDocument::from_html(bytes))
        .filter(|doc| !doc.runs.is_empty());
    let text = formats
        .get(&Format::UnicodeText)
        .map(|text| String::from_utf8_lossy(text).into_owned())
        .or_else(|| rtf.as_ref().or(html.as_ref()).map(RichDocument::plain_text))
        .or_else(|| file_paths(formats.get(&Format::FileDrop)?).map(|paths| paths.join("\n")))
        .unwrap_or_else(|| fallback.to_owned());
    let image = clipboard_image(formats).and_then(|image| {
        let mut output = Cursor::new(Vec::new());
        image.write_to(&mut output, ImageFormat::Png).ok()?;
        Some((output.into_inner(), image.width(), image.height()))
    });
    FullContent {
        text,
        image,
        rtf,
        html,
    }
}

fn describe_files(data: &[u8]) -> Option<String> {
    let mut paths = file_paths(data)?.into_iter().take(5).peekable();
    let first = paths.next()?;
    let mut description = if paths.peek().is_some() {
        String::from("Copied Files - ")
    } else {
        String::from("Copied File - ")
    };
    for path in std::iter::once(first).chain(paths) {
        let filename = path.rsplit(['\\', '/']).next().unwrap_or(&path);
        description.push_str(filename);
        description.push_str(" - ");
        description.push_str(&path);
        description.push('\n');
    }
    Some(description)
}

pub fn file_paths(data: &[u8]) -> Option<Vec<String>> {
    let offset = u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize;
    let wide = data.get(16..20)? != [0; 4];
    if offset < 20 {
        return None;
    }
    let files = data.get(offset..)?;
    Some(if wide {
        let units: Vec<_> = files
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        units
            .split(|&unit| unit == 0)
            .take_while(|path| !path.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    } else {
        files
            .split(|&byte| byte == 0)
            .take_while(|path| !path.is_empty())
            .filter_map(decode_ansi_path)
            .collect()
    })
}

fn decode_ansi_path(bytes: &[u8]) -> Option<String> {
    decode_ansi(bytes, CP_ACP)
}

pub fn decode_legacy_ansi(bytes: &[u8], locale: Option<u32>) -> String {
    let code_page = locale
        .and_then(|locale| {
            let mut code_page = [0; 2];
            let count = unsafe {
                GetLocaleInfoW(
                    locale,
                    LOCALE_IDEFAULTANSICODEPAGE | LOCALE_RETURN_NUMBER,
                    Some(&mut code_page),
                )
            };
            (count == 2).then(|| u32::from(code_page[0]) | (u32::from(code_page[1]) << 16))
        })
        .unwrap_or(CP_ACP);
    decode_ansi(bytes, code_page).unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
}

fn decode_ansi(bytes: &[u8], code_page: u32) -> Option<String> {
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS::default();
    let count = unsafe { MultiByteToWideChar(code_page, flags, bytes, None) };
    if count <= 0 {
        return None;
    }
    let mut units = vec![0; count as usize];
    let count = unsafe { MultiByteToWideChar(code_page, flags, bytes, Some(&mut units)) };
    (count > 0).then(|| String::from_utf16_lossy(&units[..count as usize]))
}

pub fn thumbnail(formats: &Formats) -> Option<Vec<u8>> {
    let image = clipboard_image(formats)?;
    let mut output = Cursor::new(Vec::new());
    image
        .thumbnail(128, 64)
        .write_to(&mut output, ImageFormat::Png)
        .ok()?;
    Some(output.into_inner())
}

pub fn clipboard_image(formats: &Formats) -> Option<DynamicImage> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    formats
        .get(&Format::Dib)
        .and_then(|bytes| {
            let mut decoder = BmpDecoder::new_without_file_header(Cursor::new(bytes)).ok()?;
            decoder.set_limits(limits.clone()).ok()?;
            decode(decoder, &limits)
        })
        .or_else(|| {
            let bytes = formats.get(&Format::Png)?;
            let decoder = PngDecoder::with_limits(Cursor::new(bytes), limits.clone()).ok()?;
            decode(decoder, &limits)
        })
}

fn decode(decoder: impl ImageDecoder, limits: &Limits) -> Option<DynamicImage> {
    if decoder.total_bytes() > limits.max_alloc? {
        return None;
    }
    DynamicImage::from_decoder(decoder).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_content_exposes_both_rich_formats_and_a_plain_fallback() {
        let mut formats = Formats::from([
            (Format::Rtf, br"{\rtf1\b RTF}".to_vec()),
            (Format::Html, b"<em>HTML</em>".to_vec()),
        ]);
        let content = full_content(&formats, "fallback");
        assert_eq!(content.text, "RTF");
        assert!(content.rtf.unwrap().runs[0].style.bold);
        assert!(content.html.unwrap().runs[0].style.italic);
        formats.insert(Format::UnicodeText, b"plain".to_vec());
        assert_eq!(full_content(&formats, "fallback").text, "plain");
        formats.remove(&Format::UnicodeText);
        formats.insert(Format::Rtf, b"not RTF".to_vec());
        let content = full_content(&formats, "fallback");
        assert!(content.rtf.is_none());
        assert_eq!(content.text, "HTML");
        formats.insert(Format::Html, Vec::new());
        let content = full_content(&formats, "fallback");
        assert!(content.html.is_none());
        assert_eq!(content.text, "fallback");
    }

    #[test]
    fn decodes_legacy_ansi_with_the_stored_clipboard_locale() {
        assert_eq!(
            decode_legacy_ansi(b"\xcf\xf0\xe8\xe2\xe5\xf2", Some(0x0419)),
            "Привет"
        );
        assert_eq!(decode_legacy_ansi(b"", None), "");
    }

    #[test]
    fn previews_text_and_formats_like_ditto() {
        for format in [Format::Html, Format::Rtf] {
            let mut formats = Formats::from([(format.clone(), b"raw clipboard bytes".to_vec())]);
            assert_eq!(description(&formats), format.name());
            formats.insert(Format::UnicodeText, b"plain description".to_vec());
            assert_eq!(description(&formats), "plain description");
        }
    }

    #[test]
    fn shows_file_names_and_paths_for_unicode_and_ansi_drops() {
        let mut data = vec![0; 20];
        data[0] = 20;
        data[16] = 1;
        data.extend(
            "C:\\one\\첫째.txt\0D:\\two\\🚀.png\0\0ignored"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        );
        assert_eq!(
            describe_files(&data).as_deref(),
            Some("Copied Files - 첫째.txt - C:\\one\\첫째.txt\n🚀.png - D:\\two\\🚀.png\n")
        );
        data.truncate(20);
        data[16] = 0;
        data.extend_from_slice(b"C:\\abc.txt\0\0");
        assert_eq!(
            describe_files(&data).as_deref(),
            Some("Copied File - abc.txt - C:\\abc.txt\n")
        );
        data[0] = 8;
        assert_eq!(describe_files(&data), None);
    }

    #[test]
    fn decodes_packed_dib_and_falls_back_to_png() {
        let mut dib = vec![0; 40];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 1;
        dib[12] = 1;
        dib[14] = 24;
        dib.extend_from_slice(&[0, 0, 255, 0]);
        let mut formats = Formats::from([(Format::Dib, dib)]);
        let preview = thumbnail(&formats).unwrap();
        let decoded = image::load_from_memory(&preview).unwrap().into_rgb8();
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0]);

        formats.insert(Format::Dib, vec![0]);
        assert!(thumbnail(&formats).is_none());
        formats.insert(Format::Png, preview.clone());
        assert_eq!(thumbnail(&formats), Some(preview));
    }

    #[test]
    fn full_content_keeps_untruncated_text_and_original_image_dimensions() {
        let text = "Line with Unicode: 안녕하세요\n".repeat(20);
        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgba8(320, 180)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let mut formats = Formats::from([
            (Format::Png, png.into_inner()),
            (Format::UnicodeText, text.as_bytes().to_vec()),
        ]);
        let result = full_content(&formats, "truncated row");
        assert_eq!(result.text, text);
        let (png, width, height) = result.image.unwrap();
        assert_eq!((width, height), (320, 180));
        assert_eq!((image::load_from_memory(&png).unwrap().width()), 320);

        formats.insert(Format::Png, vec![0]);
        assert!(full_content(&formats, "fallback").image.is_none());
        formats.remove(&Format::UnicodeText);
        assert_eq!(full_content(&formats, "fallback").text, "fallback");
    }
}
