//! Drawing into a framebuffer the bootloader left scanning out
//! (`board::FRAMEBUFFER`).
//!
//! The memory may be mapped as device memory (on the Pixel 4 it shares a
//! 1 GiB block with firmware regions that must never be read
//! speculatively), so every access is an aligned, volatile 32-bit store.

use crate::board::Framebuffer;

fn row(fb: &Framebuffer, y: u32) -> *mut u32 {
    (fb.base + (y * fb.stride) as usize) as *mut u32
}

/// Fill the whole framebuffer with one colour.
pub fn clear(fb: &Framebuffer, color: u32) {
    for y in 0..fb.height {
        let r = row(fb, y);
        for x in 0..fb.width as usize {
            // SAFETY: inside the board's framebuffer.
            unsafe { r.add(x).write_volatile(color) };
        }
    }
}

/// The largest whole factor that fits `width` x `height` into `fb`, and the
/// offset that centers it.
pub fn fit(fb: &Framebuffer, width: u32, height: u32) -> (u32, u32, u32) {
    let scale = (fb.width / width).min(fb.height / height).max(1);
    ((fb.width - width * scale) / 2, (fb.height - height * scale) / 2, scale)
}

/// Copy `pixels` (`width` x `height`), each pixel as a `scale`-sized
/// square, centered.
pub fn blit_scaled(fb: &Framebuffer, pixels: &[u32], width: u32, height: u32) {
    let (x0, y0, scale) = fit(fb, width, height);
    for y in 0..height {
        let src = &pixels[(y * width) as usize..((y + 1) * width) as usize];
        for dy in 0..scale {
            let r = row(fb, y0 + y * scale + dy);
            let mut x = x0 as usize;
            for &p in src {
                for _ in 0..scale {
                    // SAFETY: `fit` keeps every write inside the framebuffer.
                    unsafe { r.add(x).write_volatile(p) };
                    x += 1;
                }
            }
        }
    }
}

/// Draw `text` with the 8x8 font at (`x`, `y`) in framebuffer pixels, each
/// font pixel `scale` wide, clipped to the framebuffer. Returns the x after
/// the last character.
pub fn text(fb: &Framebuffer, x: u32, y: u32, scale: u32, text: &str, fg: u32, bg: u32) -> u32 {
    let mut cx = x;
    for c in text.chars() {
        if cx + 8 * scale > fb.width {
            break;
        }
        let glyph = crate::font8x8::glyph(c);
        for (gy, bits) in glyph.iter().enumerate() {
            for sy in 0..scale {
                let py = y + gy as u32 * scale + sy;
                if py >= fb.height {
                    continue;
                }
                let r = row(fb, py);
                for gx in 0..8 {
                    let color = if bits >> gx & 1 != 0 { fg } else { bg };
                    for sx in 0..scale {
                        // SAFETY: clipped to the framebuffer above.
                        unsafe { r.add((cx + gx * scale + sx) as usize).write_volatile(color) };
                    }
                }
            }
        }
        cx += 8 * scale;
    }
    cx
}
