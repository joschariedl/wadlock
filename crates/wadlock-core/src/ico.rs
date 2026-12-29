//! Windows shortcut icon (.ico) generation from a profile's PNG icon.
//!
//! The ICO container holds several PNG-compressed sizes (Windows Vista+ reads
//! PNG entries in ICO files) so Explorer, Start Menu and taskbar pick a crisp
//! size instead of scaling one bitmap.

use std::io::Cursor;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::util::atomic_write;

/// Icon sizes embedded in the generated `.ico`, in ICO directory order.
const ICON_SIZES: [u32; 6] = [16, 32, 48, 64, 128, 256];

/// Convert a square-ish PNG icon into a multi-size `.ico` file using PNG
/// frames. Non-square images are centre-cropped before resizing.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn write_shortcut_icon(png_path: &Path, ico_path: &Path) -> Result<()> {
    let image = image::open(png_path)
        .with_context(|| format!("Couldn't read profile icon {}", png_path.display()))?
        .to_rgba8();
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        bail!("Profile icon has no pixels.");
    }
    if width > 4096 || height > 4096 {
        bail!(
            "Profile icon is too large for a shortcut icon ({}x{} px).",
            width,
            height
        );
    }
    let side = width.min(height);
    let cropped =
        image::imageops::crop_imm(&image, (width - side) / 2, (height - side) / 2, side, side)
            .to_image();

    let mut frames: Vec<(u32, Vec<u8>)> = Vec::with_capacity(ICON_SIZES.len());
    for size in ICON_SIZES {
        let resized =
            image::imageops::resize(&cropped, size, size, image::imageops::FilterType::Lanczos3);
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(resized)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .with_context(|| format!("Couldn't encode the {size}px shortcut icon"))?;
        frames.push((size, png));
    }

    let header_len = 6 + 16 * frames.len();
    let total_len = frames
        .iter()
        .try_fold(header_len, |sum, (_, png)| sum.checked_add(png.len()))
        .context("Shortcut icon is too large.")?;
    if total_len > u32::MAX as usize {
        bail!("Shortcut icon is too large.");
    }

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&(frames.len() as u16).to_le_bytes());
    let mut offset = header_len as u32;
    for (size, png) in &frames {
        let dimension = if *size >= 256 { 0 } else { *size as u8 };
        out.push(dimension);
        out.push(dimension);
        out.push(0); // palette count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset = offset
            .checked_add(png.len() as u32)
            .context("Shortcut icon is too large.")?;
    }
    for (_, png) in &frames {
        out.extend_from_slice(png);
    }
    atomic_write(ico_path, &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_icon_has_png_frames_for_every_size() {
        let dir = tempfile::tempdir().unwrap();
        let png_path = dir.path().join("icon.png");
        let icon = image::RgbaImage::from_fn(64, 64, |x, y| {
            image::Rgba([(x * 4) as u8, (y * 4) as u8, 120, 255])
        });
        image::DynamicImage::ImageRgba8(icon)
            .save(&png_path)
            .unwrap();
        let ico_path = dir.path().join("shortcut.ico");
        write_shortcut_icon(&png_path, &ico_path).unwrap();

        let bytes = std::fs::read(&ico_path).unwrap();
        assert_eq!(&bytes[0..2], &0u16.to_le_bytes());
        assert_eq!(&bytes[2..4], &1u16.to_le_bytes());
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 6);
        let mut offset = 6;
        for size in ICON_SIZES {
            let entry = &bytes[offset..offset + 16];
            let expected_dim = if size >= 256 { 0 } else { size as u8 };
            assert_eq!(entry[0], expected_dim);
            assert_eq!(entry[1], expected_dim);
            assert_eq!(u16::from_le_bytes([entry[4], entry[5]]), 1);
            assert_eq!(u16::from_le_bytes([entry[6], entry[7]]), 32);
            let len = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let data_offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            let png = &bytes[data_offset..data_offset + len];
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            let decoded = image::load_from_memory(png).unwrap();
            assert_eq!(decoded.width(), size);
            assert_eq!(decoded.height(), size);
            offset += 16;
        }
    }

    #[test]
    fn shortcut_icon_centre_crops_non_square_icons() {
        let dir = tempfile::tempdir().unwrap();
        let png_path = dir.path().join("wide.png");
        let icon = image::RgbaImage::from_pixel(80, 40, image::Rgba([200, 50, 20, 255]));
        image::DynamicImage::ImageRgba8(icon)
            .save(&png_path)
            .unwrap();
        let ico_path = dir.path().join("wide.ico");
        write_shortcut_icon(&png_path, &ico_path).unwrap();
        let bytes = std::fs::read(&ico_path).unwrap();
        let entry = &bytes[6..22];
        let len = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let data_offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        let decoded = image::load_from_memory(&bytes[data_offset..data_offset + len]).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (16, 16));
    }
}
