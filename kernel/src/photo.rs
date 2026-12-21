//! Photos: frames from a camera, kept in memory and drawn by the A2UI
//! `Image` component.
//!
//! A capture (`camera#capture`, `camera.rs`) checks a frame here, stores
//! it, and hands the model a URL for it, `gen-photo:N`. The model puts
//! that URL in an `Image` component like any other; the renderer finds
//! the pixels here. Photos never leave gen: the model only ever sees the
//! URL and the size, never the pixels.
//!
//! Everything here is pure (no hardware), so the same source is built on
//! the host, where the harnesses at the bottom are model-checked with
//! Kani (`verify/`): a frame is accepted only if its size adds up, and
//! scaling never reads outside the frame or writes outside the canvas.

use alloc::string::String;
use alloc::vec::Vec;

/// The largest frame gen accepts. gen's heap is 16 MiB on the Pixel 8;
/// four 640 x 480 RGB frames take 3.5 MiB.
pub const MAX_WIDTH: u32 = 640;
pub const MAX_HEIGHT: u32 = 480;
/// How many photos are kept; the oldest goes first.
pub const KEEP: usize = 4;
/// The URL scheme of a kept photo.
pub const SCHEME: &str = "gen-photo:";

/// Is a frame of this size, `len` bytes of 8-bit RGB, one gen accepts?
pub fn check(width: u32, height: u32, len: usize) -> Result<(), &'static str> {
    if width == 0 || height == 0 {
        return Err("the frame is empty");
    }
    if width > MAX_WIDTH || height > MAX_HEIGHT {
        return Err("the frame is larger than 640 x 480");
    }
    // Cannot overflow: both are at most 640 x 480 here.
    if len != width as usize * height as usize * 3 {
        return Err("the frame's data does not match its size");
    }
    Ok(())
}

/// Standard base64 (RFC 4648, with padding), as the camera protocol sends
/// frames. Anything else is refused.
pub fn decode_base64(text: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = text.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err("base64 length is not a multiple of 4");
    }
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let quads = bytes.len() / 4;
    for (i, quad) in bytes.chunks_exact(4).enumerate() {
        let last = i + 1 == quads;
        let pad = if last { quad.iter().rev().take_while(|&&c| c == b'=').count() } else { 0 };
        if pad > 2 {
            return Err("bad base64 padding");
        }
        let mut n = 0u32;
        for (j, &c) in quad.iter().enumerate() {
            let v = if j >= 4 - pad { 0 } else { value(c).ok_or("bad base64 character")? };
            n = n << 6 | v;
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

/// The size a `width` x `height` photo is drawn at in a box `max_w` wide
/// and at most `max_h` tall, keeping its shape. At least 1 x 1.
pub fn fit(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (width, height) = (width.max(1) as u64, height.max(1) as u64);
    let (max_w, max_h) = (max_w.max(1) as u64, max_h.max(1) as u64);
    // Scale to the width; if that is too tall, to the height.
    let (w, h) = if height * max_w / width <= max_h {
        (max_w, height * max_w / width)
    } else {
        (width * max_h / height, max_h)
    };
    (w.clamp(1, max_w) as u32, h.clamp(1, max_h) as u32)
}

/// The source pixel shown at `d` of `dst` drawn pixels, from `src` source
/// pixels (nearest neighbour). Always less than `src` when `d < dst`.
pub fn source_index(d: u32, dst: u32, src: u32) -> u32 {
    if dst == 0 || src == 0 {
        return 0;
    }
    ((d as u64 * src as u64) / dst as u64).min(src as u64 - 1) as u32
}

/// Draw `photo` scaled to `w` x `h` at (`x`, `y`) on a 0x00RRGGBB
/// framebuffer `stride` pixels wide and `rows` tall. Clipped to it.
pub fn blit(pixels: &mut [u32], stride: u32, rows: u32, x: u32, y: u32, w: u32, h: u32, photo: &Photo) {
    for dy in 0..h {
        let py = y.saturating_add(dy);
        if py >= rows {
            break;
        }
        let sy = source_index(dy, h, photo.height);
        for dx in 0..w {
            let px = x.saturating_add(dx);
            if px >= stride {
                break;
            }
            let sx = source_index(dx, w, photo.width);
            let at = ((sy * photo.width + sx) * 3) as usize;
            let Some(rgb) = photo.rgb.get(at..at + 3) else { return };
            let Some(out) = pixels.get_mut((py * stride + px) as usize) else { return };
            *out = (rgb[0] as u32) << 16 | (rgb[1] as u32) << 8 | rgb[2] as u32;
        }
    }
}

pub struct Photo {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    /// 8-bit RGB, row by row.
    pub rgb: Vec<u8>,
    /// Which camera took it.
    pub camera: String,
}

impl Photo {
    pub fn url(&self) -> String {
        alloc::format!("{SCHEME}{}", self.id)
    }
}

/// The kept photos, newest last.
pub struct Album {
    photos: Vec<Photo>,
    next: u32,
}

impl Album {
    pub const fn new() -> Self {
        Album { photos: Vec::new(), next: 1 }
    }

    /// Keep a checked frame; the oldest photo goes if there are too many.
    pub fn add(&mut self, width: u32, height: u32, rgb: Vec<u8>, camera: &str) -> Result<&Photo, &'static str> {
        check(width, height, rgb.len())?;
        if self.photos.len() >= KEEP {
            self.photos.remove(0);
        }
        let id = self.next;
        self.next += 1;
        self.photos.push(Photo { id, width, height, rgb, camera: String::from(camera) });
        Ok(self.photos.last().expect("just pushed"))
    }

    /// The photo a `gen-photo:N` URL names, if it is still kept.
    pub fn get(&self, url: &str) -> Option<&Photo> {
        let id: u32 = url.strip_prefix(SCHEME)?.parse().ok()?;
        self.photos.iter().find(|p| p.id == id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Photo> {
        self.photos.iter()
    }
}

static mut ALBUM: Album = Album::new();

/// gen's photos.
pub fn album() -> &'static mut Album {
    // SAFETY: only the boot core runs kernel code, never re-entrantly (in
    // the browser build, one thread).
    unsafe { &mut *(&raw mut ALBUM) }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// A frame is accepted only if its bytes are exactly its pixels.
    #[kani::proof]
    fn check_accepts_only_whole_frames() {
        let (w, h, len): (u32, u32, usize) = (kani::any(), kani::any(), kani::any());
        if check(w, h, len).is_ok() {
            assert!(w >= 1 && w <= MAX_WIDTH && h >= 1 && h <= MAX_HEIGHT);
            assert!(len == w as usize * h as usize * 3);
        }
        kani::cover!(check(w, h, len).is_ok(), "some frame is accepted");
        kani::cover!(w == 1 && h == 1 && len == 4 && check(w, h, len).is_err(), "a short frame is refused");
    }

    /// Scaling never picks a source pixel outside the frame.
    #[kani::proof]
    fn source_index_in_bounds() {
        let (d, dst, src): (u32, u32, u32) = (kani::any(), kani::any(), kani::any());
        kani::assume(d < dst && src > 0);
        assert!(source_index(d, dst, src) < src);
        kani::cover!(src > dst && source_index(d, dst, src) > 0, "downscaling skips pixels");
        kani::cover!(src < dst && d > 0 && source_index(d, dst, src) == source_index(d - 1, dst, src), "upscaling repeats pixels");
    }

    /// A fitted photo stays inside its box and keeps at least one pixel.
    #[kani::proof]
    fn fit_stays_in_box() {
        let (w, h, mw, mh): (u32, u32, u32, u32) = (kani::any(), kani::any(), kani::any(), kani::any());
        kani::assume(w >= 1 && w <= MAX_WIDTH && h >= 1 && h <= MAX_HEIGHT);
        kani::assume(mw >= 1 && mw <= 4096 && mh >= 1 && mh <= 4096);
        let (fw, fh) = fit(w, h, mw, mh);
        assert!(fw >= 1 && fw <= mw && fh >= 1 && fh <= mh);
        kani::cover!(fw == mw && fh < mh, "limited by width");
        kani::cover!(fh == mh && fw < mw, "limited by height");
    }

    /// Drawing a stored photo writes only inside the framebuffer and reads
    /// only inside the photo (Kani checks every index and slice).
    #[kani::proof]
    #[kani::unwind(4)]
    fn blit_stays_inside() {
        let (pw, ph): (u32, u32) = (kani::any(), kani::any());
        kani::assume(pw >= 1 && pw <= 2 && ph >= 1 && ph <= 2);
        let rgb = alloc::vec![0x80u8; (pw * ph * 3) as usize];
        let photo = Photo { id: 1, width: pw, height: ph, rgb, camera: String::new() };
        let mut pixels = [0u32; 6];
        let (x, y, w, h): (u32, u32, u32, u32) = (kani::any(), kani::any(), kani::any(), kani::any());
        kani::assume(w <= 3 && h <= 3);
        blit(&mut pixels, 3, 2, x, y, w, h, &photo);
        kani::cover!(pixels[5] != 0, "the last pixel is drawn");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64() {
        assert_eq!(decode_base64("").unwrap(), b"");
        assert_eq!(decode_base64("Zg==").unwrap(), b"f");
        assert_eq!(decode_base64("Zm8=").unwrap(), b"fo");
        assert_eq!(decode_base64("Zm9v").unwrap(), b"foo");
        assert_eq!(decode_base64("Zm9vYmFy").unwrap(), b"foobar");
        assert!(decode_base64("Zm9").is_err());
        assert!(decode_base64("Z===").is_err());
        assert!(decode_base64("Zm9v!A==").is_err());
        assert!(decode_base64("Zg==Zm9v").is_err());
    }

    #[test]
    fn album_keeps_the_newest() {
        let mut album = Album::new();
        for _ in 0..(KEEP + 2) {
            album.add(1, 1, alloc::vec![1, 2, 3], "back").unwrap();
        }
        assert!(album.get("gen-photo:1").is_none());
        assert!(album.get(&alloc::format!("gen-photo:{}", KEEP + 2)).is_some());
        assert!(album.add(2, 1, alloc::vec![0; 3], "back").is_err());
        assert!(album.get("https://example.com/a.png").is_none());
    }

    #[test]
    fn fit_keeps_shape() {
        assert_eq!(fit(640, 480, 320, 1000), (320, 240));
        assert_eq!(fit(480, 640, 320, 240), (180, 240));
    }

    #[test]
    fn blit_scales() {
        let photo = Photo { id: 1, width: 2, height: 1, rgb: alloc::vec![255, 0, 0, 0, 0, 255], camera: String::new() };
        let mut px = [0u32; 8];
        blit(&mut px, 4, 2, 0, 0, 4, 2, &photo);
        assert_eq!(px, [0xff0000, 0xff0000, 0x0000ff, 0x0000ff, 0xff0000, 0xff0000, 0x0000ff, 0x0000ff]);
    }
}
