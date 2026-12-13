//! Drawing on a 0x00RRGGBB framebuffer: rectangles and anti-aliased text.

use alloc::string::String;
use alloc::vec::Vec;

use crate::font::{fonts, Glyph, Lang};

pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: u32,
    pub height: u32,
}

/// How a run of text is drawn: its size in pixels (the em square) and the
/// language that picks its glyph shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub px: u32,
    pub lang: Lang,
}

impl Style {
    /// Height of one line, with leading. CJK text needs more air than Latin.
    pub fn line_height(self) -> u32 {
        self.px * 5 / 4
    }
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

    /// Draw one line of text with its em square's top at `y`. Characters no
    /// face has are drawn as the "missing glyph" box. Stops before a
    /// character that would cross `max_x`.
    pub fn text(&mut self, x: u32, y: u32, text: &str, style: Style, color: u32, max_x: u32) {
        let fonts = fonts();
        let baseline = y as i32 + fonts.ascent(style.px);
        let mut pen = x as f32;
        for ch in text.chars() {
            let glyph = fonts.glyph(ch, style.px, style.lang);
            if pen + glyph.advance > max_x as f32 + 0.5 {
                break;
            }
            self.blit(libm::roundf(pen) as i32, baseline, glyph, color, max_x);
            pen += glyph.advance;
        }
    }

    fn blit(&mut self, pen_x: i32, baseline: i32, glyph: &Glyph, color: u32, max_x: u32) {
        let right = max_x.min(self.width) as i32;
        for gy in 0..glyph.height as i32 {
            let y = baseline - glyph.top + gy;
            if y < 0 || y >= self.height as i32 {
                continue;
            }
            for gx in 0..glyph.width as i32 {
                let x = pen_x + glyph.left + gx;
                if x < 0 || x >= right {
                    continue;
                }
                let a = glyph.coverage[(gy * glyph.width as i32 + gx) as usize] as u32;
                if a == 0 {
                    continue;
                }
                let i = (y as u32 * self.width + x as u32) as usize;
                self.pixels[i] = blend(self.pixels[i], color, a);
            }
        }
    }
}

/// Mix `fg` over `bg` with coverage `a` out of 255.
fn blend(bg: u32, fg: u32, a: u32) -> u32 {
    let mut out = 0;
    for shift in [0, 8, 16] {
        let b = (bg >> shift) & 0xff;
        let f = (fg >> shift) & 0xff;
        out |= ((f * a + b * (255 - a) + 127) / 255) << shift;
    }
    out
}

/// Width of `text` in pixels.
pub fn measure(text: &str, style: Style) -> f32 {
    let fonts = fonts();
    text.chars().map(|ch| fonts.advance(ch, style.px, style.lang)).sum()
}

/// Split `text` into lines that fit `width` pixels. Lines break at spaces,
/// and between CJK characters where line-breaking rules (kinsoku) allow:
/// closing brackets and small kana never start a line, opening brackets
/// never end one. Korean text breaks only at spaces, as Korean usually does.
pub fn wrap(text: &str, width: u32, style: Style) -> Vec<String> {
    let width = width as f32;
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut line_w = 0.0;
        for (spaces, word) in segments(paragraph, style.lang) {
            let space_w = measure(spaces, style);
            let word_w = measure(word, style);
            if !line.is_empty() && line_w + space_w + word_w > width {
                lines.push(core::mem::take(&mut line));
                line_w = 0.0;
            } else {
                line.push_str(spaces);
                line_w += space_w;
            }
            if line_w + word_w <= width {
                line.push_str(word);
                line_w += word_w;
                continue;
            }
            // Longer than a whole line: break anywhere.
            for ch in word.chars() {
                let w = measure(ch.encode_utf8(&mut [0; 4]), style);
                if !line.is_empty() && line_w + w > width {
                    lines.push(core::mem::take(&mut line));
                    line_w = 0.0;
                }
                line.push(ch);
                line_w += w;
            }
        }
        lines.push(line);
    }
    lines
}

/// Break `paragraph` into (spaces before, unbreakable piece) pairs.
fn segments(paragraph: &str, lang: Lang) -> Vec<(&str, &str)> {
    // Korean keeps words whole, Hanja included ("keep-all").
    let keep_all = lang == Lang::Ko;
    let mut out = Vec::new();
    let mut spaces_start = 0;
    let mut word_start: Option<usize> = None;
    let mut prev = ' ';
    for (i, ch) in paragraph.char_indices() {
        if ch == ' ' {
            if let Some(start) = word_start.take() {
                out.push((&paragraph[spaces_start..start], &paragraph[start..i]));
                spaces_start = i;
            }
        } else {
            match word_start {
                None => word_start = Some(i),
                Some(start) if !keep_all && can_break_between(prev, ch) => {
                    out.push((&paragraph[spaces_start..start], &paragraph[start..i]));
                    spaces_start = i;
                    word_start = Some(i);
                }
                Some(_) => {}
            }
        }
        prev = ch;
    }
    if let Some(start) = word_start {
        out.push((&paragraph[spaces_start..start], &paragraph[start..]));
    }
    out
}

fn can_break_between(before: char, after: char) -> bool {
    (is_cjk(before) || is_cjk(after)) && !NO_LINE_START.contains(after) && !NO_LINE_END.contains(before)
}

/// Characters a line may break around without a space: Han, kana, CJK
/// punctuation and full-width forms. Not Hangul (see [`wrap`]).
fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x2E80..=0x2FFF      // radicals, ideographic description
        | 0x3000..=0x30FF    // CJK punctuation, hiragana, katakana
        | 0x31F0..=0x31FF    // katakana phonetic extensions
        | 0x3400..=0x4DBF    // Extension A
        | 0x4E00..=0x9FFF    // unified ideographs
        | 0xF900..=0xFAFF    // compatibility ideographs
        | 0xFF00..=0xFFEF    // full-width and half-width forms
        | 0x20000..=0x3FFFF) // Extensions B and later
}

/// May not begin a line (JIS X 4051 line-start prohibition, simplified).
const NO_LINE_START: &str = concat!(
    ",.:;!?)]}'\"»‐–—―…‥",
    "、。，．：；！？）］｝〕〉》」』】〙〗〟’”｠｣・",
    "ゝゞヽヾー々〻ぁぃぅぇぉっゃゅょゎゕゖァィゥェォッャュョヮヵヶㇰㇱㇲㇳㇴㇵㇶㇷㇸㇹㇺㇻㇼㇽㇾㇿ",
    "ｧｨｩｪｫｬｭｮｯｰ｡､",
);

/// May not end a line.
const NO_LINE_END: &str = "([{'\"«（［｛〔〈《「『【〘〖〝‘“｟｢";
