//! QR code pictures for Export To QR Code, drawn like original Ditto's
//! viewer: black modules on white with a quiet zone around them.

use std::io::Cursor;

use qrcode::{Color, QrCode};

/// Pixels per module.
const SCALE: u32 = 6;
/// Light modules around the code, as the QR standard asks.
const QUIET_ZONE: u32 = 4;

/// Draws `text` as a QR code PNG. Fails when the text is too long for one.
pub fn png(text: &str) -> anyhow::Result<Vec<u8>> {
    let code = QrCode::new(text.as_bytes()).map_err(|error| anyhow::anyhow!("{error}"))?;
    let width = u32::try_from(code.width())?;
    let colors = code.to_colors();
    let size = (width + 2 * QUIET_ZONE) * SCALE;
    let picture = image::GrayImage::from_fn(size, size, |x, y| {
        let column = (x / SCALE).checked_sub(QUIET_ZONE);
        let row = (y / SCALE).checked_sub(QUIET_ZONE);
        let dark = match (column, row) {
            (Some(column), Some(row)) if column < width && row < width => {
                colors[(row * width + column) as usize] == Color::Dark
            }
            _ => false,
        };
        image::Luma([if dark { 0 } else { 255 }])
    });
    let mut bytes = Vec::new();
    picture.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_square_png_with_a_quiet_zone() -> anyhow::Result<()> {
        let bytes = png("https://github.com/ara-hwang/ditto")?;
        let picture = image::load_from_memory(&bytes)?.to_luma8();
        assert_eq!(picture.width(), picture.height());
        assert_eq!(picture.width() % SCALE, 0);
        // The quiet zone is white and the finder pattern's corner is black.
        assert_eq!(picture.get_pixel(0, 0).0, [255]);
        let corner = QUIET_ZONE * SCALE;
        assert_eq!(picture.get_pixel(corner, corner).0, [0]);
        Ok(())
    }

    #[test]
    fn text_too_long_for_a_qr_code_fails() {
        assert!(png(&"x".repeat(8000)).is_err());
    }
}
