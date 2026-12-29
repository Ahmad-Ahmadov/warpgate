//! Re-encoding for backends that only emit raw framebuffer tiles.
//!
//! A raw tile costs 4 bytes per pixel, so a full-screen update is several megabytes on
//! the wire and in the recording. A tile that is mostly flat colour, as text, window
//! chrome and icons are, goes as [`DesktopEvent::PngImage`]: pixel for pixel what the
//! target drew, and still small. Anything else, photographs and video for the most part,
//! goes as [`DesktopEvent::JpegImage`] and is sent again losslessly once it stops
//! changing (see `dirty`). The browser canvas and the recording player decode both.

use bytes::Bytes;
use jpeg_encoder::{ColorType, Encoder};
use warpgate_core::{DesktopEvent, DesktopRect, encode_png_rgba};

/// For the moving pictures that are not sent losslessly. At 90 and above the encoder
/// keeps colour at full resolution, so coloured edges do not bleed.
const QUALITY: u8 = 95;

/// Below this, a tile is cheaper to ship raw: an image format's headers and tables cost
/// several hundred bytes, so re-encoding a small update (a cursor trail, a caret blink)
/// makes it bigger. 4 KiB is a 32x32 tile.
const MIN_RAW_BYTES: usize = 4096;

enum Encoded {
    Png(Bytes),
    Jpeg(Bytes),
}

/// Re-encode a raw BGRA tile as PNG or JPEG, leaving every other event untouched.
///
/// A re-encoded tile is returned together with its original BGRA payload, so the recorder
/// can composite its keyframe surface from the pixels directly instead of decoding the
/// image back. Falls back to the original event (with no raw copy) if encoding fails — a
/// degraded-but-correct frame beats dropping it.
pub async fn encode_raw_images(event: DesktopEvent) -> (DesktopEvent, Option<Bytes>) {
    let DesktopEvent::RawImage { rect, data } = event else {
        return (event, None);
    };

    // Tiles below the size floor come back unchanged from `encode`; skip the blocking-pool
    // round-trip for them entirely (they dominate during small-update floods).
    if data.len() < MIN_RAW_BYTES {
        return (DesktopEvent::RawImage { rect, data }, None);
    }

    // `Bytes` clones are refcount bumps, so the fallback copy is free. Encoding is
    // CPU-bound: run it off the async worker.
    let encoded = tokio::task::spawn_blocking({
        let data = data.clone();
        move || encode(rect, &data)
    })
    .await;

    match encoded {
        Ok(Some(Encoded::Png(png))) => (DesktopEvent::PngImage { rect, data: png }, Some(data)),
        Ok(Some(Encoded::Jpeg(jpeg))) => (DesktopEvent::JpegImage { rect, data: jpeg }, Some(data)),
        _ => (DesktopEvent::RawImage { rect, data }, None),
    }
}

fn encode(rect: DesktopRect, data: &[u8]) -> Option<Encoded> {
    // A tile whose payload doesn't match its geometry is not something we can encode;
    // pass it through rather than handing the encoder a short buffer.
    let expected = usize::from(rect.width)
        .checked_mul(usize::from(rect.height))?
        .checked_mul(4)?;
    if expected == 0 || data.len() != expected || expected < MIN_RAW_BYTES {
        return None;
    }

    if is_mostly_flat(data) {
        encode_png(rect, data).map(Encoded::Png)
    } else {
        encode_jpeg(rect, data).map(Encoded::Jpeg)
    }
}

/// Whether at least two pixels in three repeat the one to their left, as on a page of text
/// and unlike in a photograph, whose neighbouring pixels nearly all differ a little.
fn is_mostly_flat(bgra: &[u8]) -> bool {
    let (pixels, _) = bgra.as_chunks::<4>();
    let repeats = pixels
        .iter()
        .zip(pixels.iter().skip(1))
        .filter(|(left, right)| left == right)
        .count();
    repeats * 3 >= pixels.len() * 2
}

fn encode_png(rect: DesktopRect, bgra: &[u8]) -> Option<Bytes> {
    let mut rgba = bgra.to_vec();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    let mut out = Vec::new();
    encode_png_rgba(rect.width.into(), rect.height.into(), &rgba, &mut out).ok()?;
    Some(out.into())
}

fn encode_jpeg(rect: DesktopRect, bgra: &[u8]) -> Option<Bytes> {
    let mut out = Vec::new();
    // Raw desktop tiles are BGRA on the wire — the browser's `drawRaw` and the recorder's
    // `blit_bgra` both read them that way. Encoding as RGBA would swap red and blue.
    Encoder::new(&mut out, QUALITY)
        .encode(bgra, rect.width, rect.height, ColorType::Bgra)
        .ok()?;
    Some(out.into())
}

#[cfg(test)]
mod tests {
    use warpgate_core::decode_png_rgba;
    use zune_jpeg::zune_core::bytestream::ZCursor;

    use super::*;

    fn rect(width: u16, height: u16) -> DesktopRect {
        DesktopRect {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// A 64x64 tile with no two neighbouring pixels alike, as a photograph has few.
    fn noisy_tile() -> Vec<u8> {
        (0..64u32 * 64)
            .flat_map(|i| {
                let [a, b, ..] = i.wrapping_mul(2_654_435_761).to_le_bytes();
                [a, b, a ^ b, 255]
            })
            .collect()
    }

    #[test]
    fn a_flat_tile_is_sent_exactly() {
        // BGRA red with one row of blue, as text on a window.
        let mut tile: Vec<u8> = [0u8, 0, 255, 255].repeat(64 * 64);
        tile[..64 * 4].copy_from_slice(&[255u8, 0, 0, 255].repeat(64));

        let Some(Encoded::Png(png)) = encode(rect(64, 64), &tile) else {
            panic!("a flat tile is sent as PNG");
        };
        let (width, height, rgba) = decode_png_rgba(&png).unwrap();
        assert_eq!((width, height), (64, 64));
        // Decoded as RGBA: the first row is blue, the rest red.
        assert_eq!(&rgba[..4], &[0, 0, 255, 255]);
        assert_eq!(&rgba[64 * 4..64 * 4 + 4], &[255, 0, 0, 255]);
    }

    #[test]
    fn a_busy_tile_is_sent_as_jpeg() {
        let tile = noisy_tile();
        let Some(Encoded::Jpeg(jpeg)) = encode(rect(64, 64), &tile) else {
            panic!("a busy tile is sent as JPEG");
        };
        // SOI marker — proves we produced an actual JPEG, not an empty buffer.
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
    }

    /// A grey tile would pass whatever the channel order is; a saturated colour is what
    /// catches an RGBA/BGRA mix-up.
    #[test]
    fn preserves_channel_order() {
        // BGRA red: blue=0, green=0, red=255.
        let tile: Vec<u8> = [0u8, 0, 255, 255].repeat(64 * 64);
        let jpeg = encode_jpeg(rect(64, 64), &tile).unwrap();

        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(
            ZCursor::from(&jpeg[..]),
            zune_jpeg::zune_core::options::DecoderOptions::default()
                .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGB),
        );
        let pixels = decoder.decode().unwrap();
        // Decoded as RGB, so red must dominate. Swapped channels would put it in blue.
        let (r, g, b) = (pixels[0], pixels[1], pixels[2]);
        assert!(r > 200, "expected red channel to dominate, got {r},{g},{b}");
        assert!(b < 60, "blue channel leaked, got {r},{g},{b}");
    }

    #[test]
    fn rejects_mismatched_payload() {
        assert!(encode(rect(64, 64), &[0u8; 64 * 64 * 4 - 1]).is_none());
        assert!(encode(rect(0, 0), &[]).is_none());
    }

    #[test]
    fn leaves_small_tiles_raw() {
        // A tile this size would grow under an image format's header overhead.
        assert!(encode(rect(16, 16), &[0xffu8; 16 * 16 * 4]).is_none());
    }

    #[tokio::test]
    async fn passes_through_non_raw_events() {
        let event = DesktopEvent::Bell;
        assert!(matches!(
            encode_raw_images(event).await,
            (DesktopEvent::Bell, None)
        ));
    }

    #[tokio::test]
    async fn falls_back_to_raw_when_encoding_fails() {
        // Above the size floor, but too short for its geometry.
        let event = DesktopEvent::RawImage {
            rect: rect(64, 64),
            data: Bytes::from_static(&[0u8; MIN_RAW_BYTES]),
        };
        assert!(matches!(
            encode_raw_images(event).await,
            (DesktopEvent::RawImage { .. }, None)
        ));
    }

    #[tokio::test]
    async fn returns_the_raw_pixels_alongside_a_reencoded_tile() {
        let tile = Bytes::from(noisy_tile());
        let (event, raw) = encode_raw_images(DesktopEvent::RawImage {
            rect: rect(64, 64),
            data: tile.clone(),
        })
        .await;
        assert!(matches!(event, DesktopEvent::JpegImage { .. }));
        assert_eq!(raw, Some(tile));
    }
}
