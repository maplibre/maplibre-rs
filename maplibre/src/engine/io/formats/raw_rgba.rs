//! Uncompressed RGBA8 tile bodies for in-process tile producers.
//!
//! A source that renders tiles itself hands back pixels rather than
//! an encoded image, so the raster pipeline must not run them through an image decoder. The body
//! is a fixed magic, width and height, then the pixels.

use image::RgbaImage;

const MAGIC: &[u8; 8] = b"\x89MLRGBA\n";
const HEADER: usize = 16;

/// Wraps `pixels` (`width × height × 4` bytes) as a raw tile body.
pub fn encode(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + pixels.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(pixels);
    out
}

/// The image in a raw tile body, or `None` when `body` is not one.
pub fn decode(body: &[u8]) -> Option<RgbaImage> {
    if body.get(..MAGIC.len())? != MAGIC {
        return None;
    }
    let width = u32::from_le_bytes(body.get(8..12)?.try_into().ok()?);
    let height = u32::from_le_bytes(body.get(12..16)?.try_into().ok()?);
    RgbaImage::from_raw(width, height, body.get(HEADER..)?.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects_other_bodies() {
        let pixels: Vec<u8> = (0..16).collect();
        let image = decode(&encode(2, 2, &pixels)).unwrap();
        assert_eq!(image.dimensions(), (2, 2));
        assert_eq!(image.as_raw(), &pixels);
        assert!(decode(b"\x89PNG\r\n\x1a\n").is_none());
        assert!(decode(&encode(3, 3, &pixels)).is_none());
    }
}
