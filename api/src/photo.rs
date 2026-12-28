//! Receipt photos are kept as WebP: the same picture at the same size in pixels, in a much smaller file. Done here rather
//! than in the browser because Safari can't write WebP.

use std::io::Cursor;

use axum::body::Bytes;
use image::{metadata::Orientation, DynamicImage, ImageDecoder, ImageReader, Limits};
use tokio::sync::Semaphore;

/// High enough that small print on a receipt stays sharp.
const QUALITY: f32 = 82.0;
/// WebP can't go past 16383 a side; no phone photo comes near this.
const MAX_SIDE: u32 = 12_000;
/// A tiny file can claim to be an enormous picture. This is what one may take up once unpacked.
const MAX_MEMORY: u64 = 256 * 1024 * 1024;
/// Unpacked photos are big, so only this many are worked on at once.
static SLOTS: Semaphore = Semaphore::const_new(2);

fn to_webp(original: &[u8]) -> Option<Vec<u8>> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_MEMORY);
    let mut reader = ImageReader::new(Cursor::new(original))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    // Phones store photos sideways with a note saying how to turn them. The note isn't carried over, so turn it now.
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    let (w, h) = (img.width(), img.height());
    let out = if img.color().has_alpha() {
        webp::Encoder::from_rgba(&img.to_rgba8(), w, h).encode_simple(false, QUALITY)
    } else {
        webp::Encoder::from_rgb(&img.to_rgb8(), w, h).encode_simple(false, QUALITY)
    };
    out.ok().map(|b| b.to_vec())
}

/// The photo as WebP, or exactly what came in when it isn't a JPEG or PNG, can't be read, or wouldn't get smaller.
pub async fn shrink(body: Bytes, ctype: &'static str) -> (Bytes, &'static str) {
    if !matches!(ctype, "image/jpeg" | "image/png") {
        return (body, ctype);
    }
    let Ok(_slot) = SLOTS.acquire().await else {
        return (body, ctype);
    };
    let original = body.clone();
    match tokio::task::spawn_blocking(move || to_webp(&original)).await {
        Ok(Some(small)) if small.len() < body.len() => (small.into(), "image/webp"),
        _ => (body, ctype),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(w: u32, h: u32) -> DynamicImage {
        // Red on the left, noisy blue on the right.
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| {
            if x < w / 2 {
                image::Rgb([220, 20, 20])
            } else {
                image::Rgb([20, (x * 7 + y * 13) as u8 % 40, 220])
            }
        }))
    }

    fn jpeg(img: &DynamicImage) -> Vec<u8> {
        let mut out = vec![];
        img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)
            .unwrap();
        out
    }

    #[tokio::test]
    async fn photos_become_smaller_webp_of_the_same_size() {
        let original = jpeg(&photo(400, 300));
        let (out, ctype) = shrink(original.clone().into(), "image/jpeg").await;
        assert_eq!(ctype, "image/webp");
        assert!(out.len() < original.len());
        let back = webp::Decoder::new(&out).decode().unwrap();
        assert_eq!((back.width(), back.height()), (400, 300));
    }

    #[tokio::test]
    async fn sideways_phone_photos_are_turned_upright() {
        let plain = jpeg(&photo(400, 300));
        // An EXIF block saying "turn 90 degrees clockwise" (orientation 6), right after the start marker.
        let exif = b"\xFF\xE1\x00\x22Exif\0\0MM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let sideways = [&plain[..2], exif, &plain[2..]].concat();
        let (out, ctype) = shrink(sideways.into(), "image/jpeg").await;
        assert_eq!(ctype, "image/webp");
        let back = webp::Decoder::new(&out).decode().unwrap();
        assert_eq!((back.width(), back.height()), (300, 400));
        // The left half ends up on top.
        assert!(back[0] > 150 && back[2] < 100);
    }

    #[tokio::test]
    async fn anything_else_is_kept_as_it_came() {
        for (body, ctype) in [
            (&b"%PDF-1.7 not a picture"[..], "application/pdf"),
            (&b"\xFF\xD8\xFF\xE0 broken"[..], "image/jpeg"),
        ] {
            let (out, kept) = shrink(Bytes::from_static(body), ctype).await;
            assert_eq!((&out[..], kept), (body, ctype));
        }
    }
}
