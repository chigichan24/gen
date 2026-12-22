//! Developing a camera sensor's RAW frame into a photo, on the CPU.
//!
//! The Pixel 8's cameras write packed MIPI RAW10 (four pixels in five
//! bytes, the low two bits of each in the fifth). The Samsung sensors' colour
//! filter is GRBG (green on the diagonal; measured: the two diagonal sites
//! of each 2x2 cell are equal and the brightest), the ultra wide IMX386's
//! RGGB (green off the diagonal, measured the same way). A photo is made the simplest way
//! that looks right: each 2x2 cell becomes one RGB pixel (no demosaic
//! beyond that), sampled down to the size asked for, the black level
//! subtracted, the lens's darkening toward the corners undone (`Look`),
//! white balance from the pixels that did not clip (half grey world, half
//! the brightest of them), a colour matrix (`Look`), the brightest 0.5%
//! clipped, and a gamma of 1/2.
//!
//! Pure (no hardware), so the host build tests it (`verify/`).

use alloc::vec;
use alloc::vec::Vec;

/// The sensor's black level in RAW10 counts (the GN2 with the lens dark).
pub const BLACK: u16 = 64;

/// A RAW10 count at or above this clipped (the sensor's white).
const CLIP: u16 = 1000;

/// How a camera's frames are corrected.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    /// The gain toward the corners, 1 + a r^2 + b r^4 with r = 1 at a
    /// corner: [a, b].
    pub shading: [f32; 2],
    /// Camera RGB (white balanced) to output RGB; each row sums to 1, so
    /// grey stays grey.
    pub matrix: [[f32; 3]; 3],
}

impl Look {
    /// No correction.
    pub const PLAIN: Look = Look { shading: [0.0, 0.0], matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] };
    /// The Pixel 8's cameras. Shading: measured on the three cameras
    /// looking at a ceiling, each about a quarter as bright at the
    /// corners as in the middle; this undoes the lens's part of it to
    /// about 0.4 (some of the rest was the room's light). Matrix: a
    /// moderate, generic one (no calibration): the raw colours are dull.
    pub const PHONE: Look = Look {
        shading: [1.2, 0.3],
        matrix: [[1.5, -0.35, -0.15], [-0.25, 1.45, -0.2], [-0.05, -0.45, 1.5]],
    };
}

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
        self.last_line_fits(self.line_start(self.height as usize - 1), len)
    }

    /// Where line `y` starts. No overflow: y and the stride are below 2^32
    /// and a usize has 64 bits.
    fn line_start(&self, y: usize) -> usize {
        y * self.stride as usize
    }

    /// Does `len` bytes hold a last line that starts at `start`?
    fn last_line_fits(&self, start: usize, len: usize) -> Result<(), &'static str> {
        match start.checked_add(self.line_bytes()) {
            Some(n) if n <= len => Ok(()),
            _ => Err("the frame is larger than its buffer"),
        }
    }

    /// Where the five bytes holding pixel `x` start, in the line at `start`.
    fn group(start: usize, x: usize) -> usize {
        start + x / 4 * 5
    }

    /// The pixel at (x, y); `check` must have passed and x, y be inside.
    fn pixel(&self, data: &[u8], x: usize, y: usize) -> u16 {
        let group = Self::group(self.line_start(y), x);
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
pub fn develop(data: &[u8], raw: Raw10, look: Look, out_w: u32, out_h: u32) -> Result<Vec<u8>, &'static str> {
    raw.check(data.len())?;
    let (cells_w, cells_h) = (raw.width / 2, raw.height / 2);
    if out_w == 0 || out_h == 0 || out_w > cells_w || out_h > cells_h {
        return Err("the photo is not between 1x1 and half the frame");
    }
    let n = out_w as usize * out_h as usize;
    // Linear RGB with the black level taken off and the shading undone.
    let mut lin = vec![0f32; n * 3];
    // Cells that clipped or are too near black to tell a colour (judged
    // before the shading gain, which lifts the corners' noise too).
    let mut unusable = vec![false; n];
    let (half_w, half_h) = (cells_w as f32 / 2.0, cells_h as f32 / 2.0);
    for oy in 0..out_h as usize {
        let cy = (oy as u64 * cells_h as u64 / out_h as u64) as usize;
        let v = (cy as f32 + 0.5 - half_h) / half_h;
        for ox in 0..out_w as usize {
            let cx = (ox as u64 * cells_w as u64 / out_w as u64) as usize;
            let u = (cx as f32 + 0.5 - half_w) / half_w;
            let rr = (u * u + v * v) / 2.0;
            let gain = 1.0 + look.shading[0] * rr + look.shading[1] * rr * rr;
            let at = |(dx, dy): (usize, usize)| raw.pixel(data, cx * 2 + dx, cy * 2 + dy);
            let [r, g1, g2, b] = raw.cfa.sites().map(at);
            let i = oy * out_w as usize + ox;
            let max = r.max(g1).max(g2).max(b);
            unusable[i] = max >= CLIP || max < BLACK + DARK;
            let px = [r, (g1 + g2) / 2, b].map(|p| p.saturating_sub(BLACK) as f32 * gain);
            lin[3 * i..3 * i + 3].copy_from_slice(&px);
        }
    }
    let gains = white_balance(&lin, &unusable);
    // Balanced and through the matrix, on a 14-bit scale for the histogram
    // (gains can take a count of 959 past 4095).
    const BINS: usize = 16384;
    let mut hist = vec![0u32; BINS];
    let mut out12 = vec![0u16; n * 3];
    for (p, o) in lin.chunks_exact(3).zip(out12.chunks_exact_mut(3)) {
        let c = [p[0] * gains[0], p[1], p[2] * gains[2]];
        for k in 0..3 {
            let m = look.matrix[k];
            let v = m[0] * c[0] + m[1] * c[1] + m[2] * c[2];
            o[k] = (v.max(0.0) as u32).min(BINS as u32 - 1) as u16;
        }
        hist[*o.iter().max().expect("three") as usize] += 1;
    }
    let lin = out12;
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

/// Counts above black a cell needs before its colour counts.
const DARK: u16 = 16;

/// Red's and blue's gains (green's is 1) from the cells that are not
/// `unusable`: the mean of the gains that make their average grey (grey
/// world) and that make the brightest 2% of them grey (white patch). 1
/// where there is nothing to go by (fewer than 1% of the cells).
fn white_balance(lin: &[f32], unusable: &[bool]) -> [f32; 3] {
    let level = |p: &[f32]| p[0].max(p[1]).max(p[2]);
    let usable = |i: usize| !unusable[i];
    if unusable.iter().filter(|&&u| !u).count() * 100 < unusable.len() {
        return [1.0; 3];
    }
    // The level the brightest 2% of the usable cells reach.
    const BINS: usize = 1024;
    let mut hist = [0u32; BINS];
    let mut count = 0u64;
    for i in (0..unusable.len()).filter(|&i| usable(i)) {
        hist[(level(&lin[3 * i..3 * i + 3]) as usize / 4).min(BINS - 1)] += 1;
        count += 1;
    }
    let mut bright = BINS - 1;
    let mut above = hist[bright] as u64;
    while bright > 0 && above * 50 < count {
        bright -= 1;
        above += hist[bright] as u64;
    }
    let (mut all, mut top) = ([0f64; 3], [0f64; 3]);
    for i in (0..unusable.len()).filter(|&i| usable(i)) {
        let p = &lin[3 * i..3 * i + 3];
        for c in 0..3 {
            all[c] += p[c] as f64;
            if level(p) as usize / 4 >= bright {
                top[c] += p[c] as f64;
            }
        }
    }
    let gain = |sums: &[f64; 3], c: usize| if sums[c] > 0.0 && sums[1] > 0.0 { (sums[1] / sums[c]).clamp(0.25, 16.0) } else { 1.0 };
    let both = |c: usize| ((gain(&all, c) + gain(&top, c)) / 2.0) as f32;
    [both(0), 1.0, both(2)]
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
    ///
    /// Where lines start is a product of two unknowns, and comparing two
    /// such products is out of reach for Kani's SAT solvers (this harness
    /// once ran for hours). So the line starts are any two numbers in the
    /// right order here, and proofs/Gen/Layout.lean proves that order:
    /// y < height gives y * stride <= (height - 1) * stride, below 2^64.
    #[kani::proof]
    fn pixels_stay_inside() {
        let raw = Raw10 { width: kani::any(), height: kani::any(), stride: kani::any(), cfa: Cfa::Grbg };
        let (len, x): (usize, usize) = (kani::any(), kani::any());
        let (line, last_line): (usize, usize) = (kani::any(), kani::any());
        kani::assume(raw.width % 4 == 0 && x < raw.width as usize);
        kani::assume(line <= last_line);
        if raw.last_line_fits(last_line, len).is_ok() {
            let last = Raw10::group(line, x) + 4;
            assert!(last < len);
            kani::cover!(last + 1 == len, "the buffer's last byte is read");
            kani::cover!(line < last_line, "a line before the last");
        }
    }
}
