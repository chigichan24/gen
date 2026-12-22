//! Developing a camera sensor's RAW frame into a photo, on the CPU.
//!
//! The Pixel 8's cameras write packed MIPI RAW10 (four pixels in five
//! bytes, the low two bits of each in the fifth). The Samsung sensors' colour
//! filter is GRBG (green on the diagonal; measured: the two diagonal sites
//! of each 2x2 cell are equal and the brightest), the ultra wide IMX386's
//! RGGB (green off the diagonal, measured the same way). A photo is made the simplest way
//! that looks right: each 2x2 cell becomes one RGB pixel (no demosaic
//! beyond that), sampled down to the size asked for, the black level
//! subtracted, grey-world white balance, the brightest 0.5% clipped, and a
//! gamma of 1/2.
//!
//! Pure (no hardware), so the host build tests it (`verify/`).

use alloc::vec;
use alloc::vec::Vec;

/// The sensor's black level in RAW10 counts (the GN2 with the lens dark).
pub const BLACK: u16 = 64;

/// The order of the colour filter's 2x2 cell, from its top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cfa {
    Grbg,
    Rggb,
}

impl Cfa {
    /// Where red, the two greens and blue sit in a cell, as (dx, dy).
    fn sites(self) -> [(usize, usize); 4] {
        match self {
            Cfa::Grbg => [(1, 0), (0, 0), (1, 1), (0, 1)],
            Cfa::Rggb => [(0, 0), (1, 0), (0, 1), (1, 1)],
        }
    }
}

/// How a frame lies in memory.
#[derive(Clone, Copy, Debug)]
pub struct Raw10 {
    pub width: u32,
    pub height: u32,
    /// Bytes from one line to the next.
    pub stride: u32,
    pub cfa: Cfa,
}

impl Raw10 {
    /// Bytes one line of pixels takes.
    pub fn line_bytes(&self) -> usize {
        self.width as usize / 4 * 5
    }

    /// Is this layout sane, and does `len` bytes hold all of it?
    pub fn check(&self, len: usize) -> Result<(), &'static str> {
        if self.width < 4 || self.height < 2 || self.width % 4 != 0 || self.height % 2 != 0 {
            return Err("the frame's size is not whole 2x2 cells of 4-pixel groups");
        }
        if (self.stride as usize) < self.line_bytes() {
            return Err("the frame's stride is shorter than a line");
        }
        let need = (self.stride as usize).checked_mul(self.height as usize - 1).and_then(|n| n.checked_add(self.line_bytes()));
        match need {
            Some(n) if n <= len => Ok(()),
            _ => Err("the frame is larger than its buffer"),
        }
    }

    /// The pixel at (x, y); `check` must have passed and x, y be inside.
    fn pixel(&self, data: &[u8], x: usize, y: usize) -> u16 {
        let group = y * self.stride as usize + x / 4 * 5;
        let i = x % 4;
        (data[group + i] as u16) << 2 | (data[group + 4] as u16 >> (2 * i)) & 3
    }
}

/// Integer square root (floor).
fn isqrt(n: u32) -> u32 {
    let mut x = n;
    let mut y = x.div_ceil(2).max(1);
    if n < 2 {
        return n;
    }
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

/// Develop `data` (laid out as `raw`) into 8-bit RGB of `out_w` x `out_h`
/// pixels, each from one 2x2 cell (`out_w` <= width / 2, `out_h` <=
/// height / 2).
pub fn develop(data: &[u8], raw: Raw10, out_w: u32, out_h: u32) -> Result<Vec<u8>, &'static str> {
    raw.check(data.len())?;
    let (cells_w, cells_h) = (raw.width / 2, raw.height / 2);
    if out_w == 0 || out_h == 0 || out_w > cells_w || out_h > cells_h {
        return Err("the photo is not between 1x1 and half the frame");
    }
    let n = out_w as usize * out_h as usize;
    // Linear RGB with the black level taken off.
    let mut lin = vec![0u16; n * 3];
    let mut sums = [0u64; 3];
    for oy in 0..out_h as usize {
        let cy = (oy as u64 * cells_h as u64 / out_h as u64) as usize * 2;
        for ox in 0..out_w as usize {
            let cx = (ox as u64 * cells_w as u64 / out_w as u64) as usize * 2;
            let at = |dx: usize, dy: usize| raw.pixel(data, cx + dx, cy + dy).saturating_sub(BLACK);
            let [r, g1, g2, b] = raw.cfa.sites().map(|(dx, dy)| at(dx, dy));
            let px = [r, (g1 + g2) / 2, b];
            for c in 0..3 {
                lin[3 * (oy * out_w as usize + ox) + c] = px[c];
                sums[c] += px[c] as u64;
            }
        }
    }
    // Grey world: scale red and blue (8.8 fixed point) so their means meet
    // green's.
    let gain = |c: usize| -> u64 {
        if sums[c] == 0 { 256 } else { (sums[1] * 256 / sums[c]).clamp(64, 4096) }
    };
    let gains = [gain(0), 256, gain(2)];
    const BINS: usize = 4096;
    let mut hist = vec![0u32; BINS];
    for p in lin.chunks_exact_mut(3) {
        for c in 0..3 {
            p[c] = ((p[c] as u64 * gains[c]) >> 8).min(BINS as u64 - 1) as u16;
        }
        hist[*p.iter().max().expect("three") as usize] += 1;
    }
    // White: the level only the brightest 0.5% of pixels reach.
    let mut white = BINS as u32 - 1;
    let mut above = 0u64;
    while white > 1 && (above + hist[white as usize] as u64) * 200 <= n as u64 {
        above += hist[white as usize] as u64;
        white -= 1;
    }
    let mut out = vec![0u8; n * 3];
    for (o, &v) in out.iter_mut().zip(lin.iter()) {
        let v = (v as u32).min(white);
        // 255 * sqrt(v / white)
        *o = isqrt(v * 65025 / white).min(255) as u8;
    }
    Ok(out)
}

/// How sharp the middle of a frame is, for focusing: the sum of squared
/// differences between neighbouring cells' green over the central half of
/// the frame (each way). Larger is sharper; only comparable between frames
/// of one scene and exposure.
pub fn sharpness(data: &[u8], raw: Raw10) -> Result<u64, &'static str> {
    raw.check(data.len())?;
    let (cells_w, cells_h) = (raw.width as usize / 2, raw.height as usize / 2);
    let [_, (g1x, g1y), (g2x, g2y), _] = raw.cfa.sites();
    let green = |cx: usize, cy: usize| -> i64 {
        (raw.pixel(data, cx * 2 + g1x, cy * 2 + g1y) + raw.pixel(data, cx * 2 + g2x, cy * 2 + g2y)) as i64
    };
    let (x0, x1) = (cells_w / 4, cells_w - cells_w / 4);
    let (y0, y1) = (cells_h / 4, cells_h - cells_h / 4);
    let mut sum = 0u64;
    for cy in y0..y1 {
        for cx in x0..x1 {
            let g = green(cx, cy);
            if cx + 1 < cells_w {
                let d = green(cx + 1, cy) - g;
                sum += (d * d) as u64;
            }
            if cy + 1 < cells_h {
                let d = green(cx, cy + 1) - g;
                sum += (d * d) as u64;
            }
        }
    }
    Ok(sum)
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// A layout that passes `check` never reads outside the buffer.
    #[kani::proof]
    fn pixels_stay_inside() {
        let raw = Raw10 { width: kani::any(), height: kani::any(), stride: kani::any(), cfa: Cfa::Grbg };
        let len: usize = kani::any();
        kani::assume(raw.width <= 1 << 14 && raw.height <= 1 << 14 && raw.stride <= 1 << 16);
        if raw.check(len).is_ok() {
            let (x, y): (usize, usize) = (kani::any(), kani::any());
            kani::assume(x < raw.width as usize && y < raw.height as usize);
            let last = y * raw.stride as usize + x / 4 * 5 + 4;
            assert!(last < len);
        }
        kani::cover!(raw.check(len).is_ok(), "some layout is accepted");
    }
}
