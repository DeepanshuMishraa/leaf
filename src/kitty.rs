//! Kitty graphics drawn as direct placements.
//!
//! ratatui-image draws kitty images through unicode placeholders, which some
//! terminals (Den among them) show as glyphs around and through the image.
//! Placing images at the cursor needs nothing written into the cells.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use base64::Engine;
use image::RgbaImage;
use ratatui::layout::Rect;

/// Bytes of base64 per escape sequence, as the protocol allows.
const CHUNK: usize = 4096;

/// An image the terminal holds, and the cells it's drawn over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Image {
    pub id: u32,
    pub cols: u16,
    pub rows: u16,
    /// Images with a higher layer are drawn over those below.
    pub layer: i32,
}

#[derive(Default)]
pub struct Kitty {
    next_id: u32,
    /// Uploads and deletions waiting for the next flush.
    pending: Vec<u8>,
    placed: Vec<(u32, Rect)>,
    /// Images to drop once what replaces them is on screen.
    freed: Vec<u32>,
    /// Images replaced on screen, left under their successor until it has
    /// had time to show, and since when the successor has been placed.
    retired: Vec<(u32, Option<Instant>)>,
}

/// How long a replaced image stays under its successor. A terminal may draw
/// nothing for a new image until it has turned it into a texture, so taking
/// the old one away at once shows a blink on every frame of a drag.
const LINGER: Duration = Duration::from_millis(250);

/// Pixels compressed and encoded for upload, made apart from `Kitty` so the
/// work can happen on another thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoded {
    width: u32,
    height: u32,
    /// 32 for RGBA, 24 for RGB.
    format: u8,
    base64: String,
}

impl Encoded {
    // Raw pixels, zlib-compressed, rather than PNG: about as small for a
    // board, cheaper to make, and several times quicker for the terminal
    // to take in (Rex: under 1ms against 3-4ms a frame), which matters
    // as the board is redrawn on every step of a drag or zoom.
    fn new(width: u32, height: u32, format: u8, raw: &[u8]) -> Option<Encoded> {
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        zlib.write_all(raw).ok()?;
        let compressed = zlib.finish().ok()?;
        Some(Encoded {
            width,
            height,
            format,
            base64: base64::engine::general_purpose::STANDARD.encode(compressed),
        })
    }

    pub fn rgba(pixels: &RgbaImage) -> Option<Encoded> {
        let (width, height) = pixels.dimensions();
        Encoded::new(width, height, 32, pixels.as_raw())
    }

    /// Opaque BGRA pixels, as macOS keeps them, sent as RGB: a quarter
    /// fewer bytes to compress.
    pub fn bgra(width: u32, height: u32, bgra: &[u8]) -> Option<Encoded> {
        if bgra.len() != width as usize * height as usize * 4 {
            return None;
        }
        let rgb: Vec<u8> = bgra
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[b, g, r, _]| [r, g, b])
            .collect();
        Encoded::new(width, height, 24, &rgb)
    }
}

impl Kitty {
    /// Queues `pixels` for upload, to be drawn over `cols` × `rows` cells in `layer`.
    pub fn upload(
        &mut self,
        pixels: &RgbaImage,
        cols: u16,
        rows: u16,
        layer: i32,
    ) -> Option<Image> {
        Some(self.upload_encoded(&Encoded::rgba(pixels)?, cols, rows, layer))
    }

    /// Queues pixels already encoded, to be drawn over `cols` × `rows` cells in `layer`.
    pub fn upload_encoded(&mut self, encoded: &Encoded, cols: u16, rows: u16, layer: i32) -> Image {
        let Encoded {
            width,
            height,
            format,
            ..
        } = *encoded;
        self.next_id += 1;
        let id = self.next_id;
        let chunks: Vec<&[u8]> = encoded.base64.as_bytes().chunks(CHUNK).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let more = u8::from(i + 1 < chunks.len());
            let _ = if i == 0 {
                write!(
                    self.pending,
                    "\x1b_Ga=t,f={format},o=z,s={width},v={height},i={id},q=2,m={more};"
                )
            } else {
                write!(self.pending, "\x1b_Gm={more};")
            };
            self.pending.extend_from_slice(chunk);
            self.pending.extend_from_slice(b"\x1b\\");
        }
        Image {
            id,
            cols,
            rows,
            layer,
        }
    }

    /// Frees an uploaded image and its placements at the next flush, after
    /// whatever replaces it is placed, so the screen never shows a gap.
    pub fn free(&mut self, image: Image) {
        self.freed.push(image.id);
    }

    /// Frees an image a successor replaces on screen, leaving it in place
    /// beneath for a moment. The successor must sit in a higher layer.
    pub fn retire(&mut self, image: Image) {
        // The wait starts once the successor is placed, not now: uploading
        // it can take longer than the wait itself.
        self.retired.push((image.id, None));
    }

    /// Forgets what's on screen, so the next flush places everything again.
    pub fn reset(&mut self) {
        self.placed.clear();
        self.pending.extend_from_slice(b"\x1b_Ga=d,d=a,q=2\x1b\\");
        for (id, _) in self.retired.drain(..) {
            let _ = write!(self.pending, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
        }
    }

    /// Sends queued uploads, then makes `wanted` the images on screen.
    /// Called with nothing new, it drops replaced images whose time is up.
    pub fn flush(&mut self, out: &mut impl Write, wanted: &[(Image, Rect)]) -> io::Result<()> {
        self.flush_at(out, wanted, Instant::now())
    }

    fn flush_at(
        &mut self,
        out: &mut impl Write,
        wanted: &[(Image, Rect)],
        now: Instant,
    ) -> io::Result<()> {
        let ids: Vec<(u32, Rect)> = wanted
            .iter()
            .map(|(image, rect)| (image.id, *rect))
            .collect();
        if ids != self.placed {
            // New placements go up before old ones come down; deleting first
            // leaves the screen empty while a large upload is still arriving,
            // which shows as a flicker. Each showing of an image keeps its
            // placement id, so re-placing one moves it rather than drawing it
            // twice, while a second showing of the same image stays its own.
            self.pending.extend_from_slice(b"\x1b7");
            for (n, (image, rect)) in wanted.iter().enumerate() {
                let placement = 1 + wanted[..n]
                    .iter()
                    .filter(|(earlier, _)| earlier.id == image.id)
                    .count();
                let _ = write!(
                    self.pending,
                    "\x1b[{};{}H\x1b_Ga=p,i={},c={},r={},z={},C=1,p={placement},q=2\x1b\\",
                    rect.y + 1,
                    rect.x + 1,
                    image.id,
                    rect.width,
                    rect.height,
                    image.layer
                );
            }
            self.pending.extend_from_slice(b"\x1b8");
            for (n, (id, _)) in self.placed.iter().enumerate() {
                let kept = ids.iter().filter(|(kept, _)| kept == id).count();
                let going =
                    self.freed.contains(id) || self.retired.iter().any(|(old, _)| old == id);
                let placement = 1 + self.placed[..n]
                    .iter()
                    .filter(|(earlier, _)| earlier == id)
                    .count();
                if going {
                    continue;
                }
                if kept == 0 {
                    // One deletion takes every placement of the image.
                    if placement == 1 {
                        let _ = write!(self.pending, "\x1b_Ga=d,d=i,i={id},q=2\x1b\\");
                    }
                } else if placement > kept {
                    // Shown fewer times than before: the extra placements,
                    // numbered as they were placed, come down.
                    let _ = write!(self.pending, "\x1b_Ga=d,d=i,i={id},p={placement},q=2\x1b\\");
                }
            }
            self.placed = ids;
        }
        for id in self.freed.drain(..) {
            let _ = write!(self.pending, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
        }
        // With nothing left to cover them, replaced images go at once.
        let everything = wanted.is_empty();
        let pending = &mut self.pending;
        self.retired.retain_mut(|(id, at)| {
            let since = *at.get_or_insert(now);
            let keep = !everything && now.duration_since(since) < LINGER;
            if !keep {
                let _ = write!(pending, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
            }
            keep
        });
        if self.pending.is_empty() {
            return Ok(());
        }
        out.write_all(&self.pending)?;
        self.pending.clear();
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flushed(kitty: &mut Kitty, wanted: &[(Image, Rect)]) -> String {
        let mut out = Vec::new();
        kitty.flush(&mut out, wanted).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn uploads_go_out_before_the_placement_and_nothing_goes_twice() {
        let mut kitty = Kitty::default();
        let image = kitty.upload(&RgbaImage::new(4, 4), 2, 1, 0).unwrap();
        let rect = Rect::new(3, 5, 2, 1);
        let first = flushed(&mut kitty, &[(image, rect)]);
        let (upload, place) = (
            first.find("a=t,f=32,o=z,s=4,v=4,i=1").unwrap(),
            first.find("\x1b[6;4H\x1b_Ga=p,i=1,c=2,r=1").unwrap(),
        );
        assert!(upload < place);
        assert_eq!(flushed(&mut kitty, &[(image, rect)]), "");
    }

    #[test]
    fn an_upload_carries_the_pixels_zlib_compressed() {
        use std::io::Read as _;
        let mut kitty = Kitty::default();
        let pixels = RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8, y as u8, 7, 255]));
        kitty.upload(&pixels, 2, 1, 0).unwrap();
        let out = flushed(&mut kitty, &[]);
        let payload = out
            .split_once(';')
            .and_then(|(_, rest)| rest.split_once("\x1b\\"))
            .map(|(payload, _)| payload)
            .unwrap();
        let compressed = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(compressed.as_slice())
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(raw, pixels.into_raw());
    }

    #[test]
    fn placements_are_redrawn_once_the_screen_is_reset() {
        let mut kitty = Kitty::default();
        let image = kitty.upload(&RgbaImage::new(4, 4), 2, 1, 0).unwrap();
        let wanted = [(image, Rect::new(0, 0, 2, 1))];
        flushed(&mut kitty, &wanted);
        kitty.reset();
        assert!(flushed(&mut kitty, &wanted).contains("a=p,i=1"));
    }

    #[test]
    fn a_replaced_image_is_dropped_only_after_its_successor_is_placed() {
        let mut kitty = Kitty::default();
        let rect = Rect::new(0, 0, 4, 4);
        let old = kitty.upload(&RgbaImage::new(8, 8), 4, 4, 0).unwrap();
        flushed(&mut kitty, &[(old, rect)]);
        kitty.free(old);
        let new = kitty.upload(&RgbaImage::new(8, 8), 4, 4, 0).unwrap();
        let out = flushed(&mut kitty, &[(new, rect)]);
        let upload = out.find("a=t,f=32,o=z,s=8,v=8,i=2").unwrap();
        let place = out.find("a=p,i=2").unwrap();
        let drop = out.find("a=d,d=I,i=1").unwrap();
        assert!(upload < place && place < drop);
        assert!(!out.contains("d=a"));
    }

    #[test]
    fn a_retired_image_stays_under_its_successor_until_its_time_is_up() {
        let mut kitty = Kitty::default();
        let rect = Rect::new(0, 0, 4, 4);
        let old = kitty.upload(&RgbaImage::new(8, 8), 4, 4, 0).unwrap();
        flushed(&mut kitty, &[(old, rect)]);
        kitty.retire(old);
        let new = kitty.upload(&RgbaImage::new(8, 8), 4, 4, 1).unwrap();
        let out = flushed(&mut kitty, &[(new, rect)]);
        assert!(out.contains("a=p,i=2"));
        assert!(
            !out.contains("i=1,"),
            "the old image is left alone: {out:?}"
        );
        let mut later = Vec::new();
        kitty
            .flush_at(&mut later, &[(new, rect)], Instant::now() + LINGER)
            .unwrap();
        assert_eq!(
            String::from_utf8(later).unwrap(),
            "\x1b_Ga=d,d=I,i=1,q=2\x1b\\"
        );
    }

    #[test]
    fn the_linger_starts_when_the_successor_is_placed_not_when_retired() {
        let mut kitty = Kitty::default();
        let rect = Rect::new(0, 0, 4, 4);
        let old = kitty.upload(&RgbaImage::new(8, 8), 4, 4, 0).unwrap();
        flushed(&mut kitty, &[(old, rect)]);
        kitty.retire(old);
        let new = kitty.upload(&RgbaImage::new(8, 8), 4, 4, 1).unwrap();
        // A slow upload: the successor is placed well after the retirement.
        let placed = Instant::now() + LINGER * 4;
        let mut out = Vec::new();
        kitty.flush_at(&mut out, &[(new, rect)], placed).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("a=p,i=2") && !out.contains("d=I,i=1"),
            "{out:?}"
        );
        let mut later = Vec::new();
        kitty
            .flush_at(&mut later, &[(new, rect)], placed + LINGER)
            .unwrap();
        assert!(String::from_utf8(later).unwrap().contains("d=I,i=1"));
    }

    #[test]
    fn two_showings_of_one_image_get_their_own_placements() {
        let mut kitty = Kitty::default();
        let image = kitty.upload(&RgbaImage::new(4, 4), 2, 1, 0).unwrap();
        let out = flushed(
            &mut kitty,
            &[
                (image, Rect::new(0, 0, 2, 1)),
                (image, Rect::new(0, 5, 2, 1)),
            ],
        );
        assert!(out.contains("i=1,c=2,r=1,z=0,C=1,p=1,"), "{out:?}");
        assert!(out.contains("i=1,c=2,r=1,z=0,C=1,p=2,"), "{out:?}");
    }

    #[test]
    fn an_image_shown_once_instead_of_twice_loses_its_second_placement() {
        let mut kitty = Kitty::default();
        let image = kitty.upload(&RgbaImage::new(4, 4), 2, 1, 0).unwrap();
        let (top, low) = (Rect::new(0, 0, 2, 1), Rect::new(0, 5, 2, 1));
        flushed(&mut kitty, &[(image, top), (image, low)]);
        let out = flushed(&mut kitty, &[(image, low)]);
        assert!(out.contains("a=p,i=1,c=2,r=1,z=0,C=1,p=1,"), "{out:?}");
        assert!(out.contains("a=d,d=i,i=1,p=2,"), "{out:?}");
        assert!(!out.contains("a=d,d=i,i=1,q"), "the image stays: {out:?}");
    }

    #[test]
    fn retired_images_go_at_once_when_nothing_is_shown() {
        let mut kitty = Kitty::default();
        let rect = Rect::new(0, 0, 4, 4);
        let old = kitty.upload(&RgbaImage::new(8, 8), 4, 4, 0).unwrap();
        flushed(&mut kitty, &[(old, rect)]);
        kitty.retire(old);
        assert!(flushed(&mut kitty, &[]).contains("a=d,d=I,i=1"));
    }

    #[test]
    fn no_placeholder_glyphs_are_written() {
        let mut kitty = Kitty::default();
        let image = kitty.upload(&RgbaImage::new(64, 64), 4, 4, 0).unwrap();
        assert!(!flushed(&mut kitty, &[(image, Rect::new(0, 0, 4, 4))]).contains('\u{10EEEE}'));
    }
}
