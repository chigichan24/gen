//! Drawing on a 0x00RRGGBB framebuffer: rectangles and 8x8 bitmap text.

use font8x8::UnicodeFonts;

pub const GLYPH: u32 = 8;

pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: u32,
    pub height: u32,
}

impl Canvas<'_> {
    pub fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, color: u32) {
        let x1 = (x + w).min(self.width);
        let y1 = (y + h).min(self.height);
        for row in y.min(y1)..y1 {
            let start = (row * self.width) as usize;
            self.pixels[start + x.min(x1) as usize..start + x1 as usize].fill(color);
        }
    }

    pub fn outline(&mut self, x: u32, y: u32, w: u32, h: u32, color: u32) {
        self.fill(x, y, w, 1, color);
        self.fill(x, y + h.saturating_sub(1), w, 1, color);
        self.fill(x, y, 1, h, color);
        self.fill(x + w.saturating_sub(1), y, 1, h, color);
    }

    /// Draw one line of text at `scale` (1 = 8 px glyphs). Characters the
    /// font lacks are drawn as `?`. Stops at `max_x`.
    pub fn text(&mut self, x: u32, y: u32, text: &str, scale: u32, color: u32, max_x: u32) {
        let mut cx = x;
        for ch in text.chars() {
            if cx + GLYPH * scale > max_x {
                break;
            }
            let glyph = font8x8::BASIC_FONTS
                .get(ch)
                .or_else(|| font8x8::LATIN_FONTS.get(ch))
                .unwrap_or_else(|| font8x8::BASIC_FONTS.get('?').unwrap());
            for (gy, bits) in glyph.iter().enumerate() {
                for gx in 0..8 {
                    if bits & (1 << gx) != 0 {
                        self.fill(cx + gx * scale, y + gy as u32 * scale, scale, scale, color);
                    }
                }
            }
            cx += GLYPH * scale;
        }
    }
}

/// Split `text` into lines that fit `width` pixels at `scale`, breaking at
/// spaces where possible.
pub fn wrap(text: &str, width: u32, scale: u32) -> alloc::vec::Vec<alloc::string::String> {
    use alloc::string::String;
    let per_line = (width / (GLYPH * scale)).max(1) as usize;
    let mut lines = alloc::vec::Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let needed = if line.is_empty() { word.chars().count() } else { line.chars().count() + 1 + word.chars().count() };
            if needed > per_line && !line.is_empty() {
                lines.push(core::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
            while line.chars().count() > per_line {
                let rest: String = line.chars().skip(per_line).collect();
                line = line.chars().take(per_line).collect();
                lines.push(core::mem::replace(&mut line, rest));
            }
        }
        lines.push(line);
    }
    lines
}
