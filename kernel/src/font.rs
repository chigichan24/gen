//! Fonts: Noto Sans CJK outlines, rasterized on demand and cached.
//!
//! Han unification gives Japanese, Simplified Chinese, Traditional Chinese
//! and Korean one code point for many characters that each region draws
//! differently (直, 骨 and 誤, for example). So every run of text carries a
//! [`Lang`], and a character is looked up in that language's face first.
//! The faces are built by `tools/build_fonts.py`: `ja` is complete, and the
//! others hold only what differs from it, so lookups fall back to `ja`.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use ab_glyph_rasterizer::{point, Point, Rasterizer};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

/// The language a run of text is written in, as far as glyph shapes go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lang {
    Ja = 0,
    ZhHans = 1,
    ZhHant = 2,
    Ko = 3,
}

impl Lang {
    /// The language used when nothing says otherwise.
    pub const DEFAULT: Lang = Lang::Ja;

    /// Read a BCP 47 language tag. Chinese without a script picks the script
    /// by region (TW, HK and MO are Traditional). Other languages return
    /// `None`: they use the default faces.
    pub fn from_tag(tag: &str) -> Option<Lang> {
        let mut parts = tag.split(['-', '_']);
        let language = parts.next()?;
        let is = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        if is(language, "ja") {
            return Some(Lang::Ja);
        }
        if is(language, "ko") {
            return Some(Lang::Ko);
        }
        if is(language, "yue") {
            return Some(Lang::ZhHant);
        }
        if !is(language, "zh") {
            return None;
        }
        let mut lang = Lang::ZhHans;
        for part in parts {
            if is(part, "Hant") || is(part, "TW") || is(part, "HK") || is(part, "MO") {
                lang = Lang::ZhHant;
            }
            if is(part, "Hans") {
                return Some(Lang::ZhHans);
            }
        }
        Some(lang)
    }

    /// Faces to search, best first.
    fn chain(self) -> [Lang; 4] {
        match self {
            Lang::Ja => [Lang::Ja, Lang::ZhHant, Lang::ZhHans, Lang::Ko],
            Lang::ZhHans => [Lang::ZhHans, Lang::Ja, Lang::ZhHant, Lang::Ko],
            Lang::ZhHant => [Lang::ZhHant, Lang::Ja, Lang::ZhHans, Lang::Ko],
            Lang::Ko => [Lang::Ko, Lang::Ja, Lang::ZhHant, Lang::ZhHans],
        }
    }
}

static DATA: [&[u8]; 4] = [
    include_bytes!("../fonts/ja.ttf"),
    include_bytes!("../fonts/zh-Hans.ttf"),
    include_bytes!("../fonts/zh-Hant.ttf"),
    include_bytes!("../fonts/ko.ttf"),
];

/// One rasterized glyph: an 8-bit coverage map placed relative to the pen
/// position on the baseline.
pub struct Glyph {
    pub left: i32,
    /// Rows above the baseline (the bitmap's top edge).
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub advance: f32,
    pub coverage: Vec<u8>,
}

pub struct Fonts {
    faces: Vec<Face<'static>>,
    glyphs: BTreeMap<(u8, u16, u16), Glyph>,
}

static mut FONTS: Option<Fonts> = None;

/// The system fonts, parsed on first use. Single core, as for the registry.
pub fn fonts() -> &'static mut Fonts {
    // SAFETY: only the boot core runs kernel code, never re-entrantly.
    let fonts = unsafe { &mut *(&raw mut FONTS) };
    fonts.get_or_insert_with(|| Fonts {
        faces: DATA.iter().map(|d| Face::parse(d, 0).expect("embedded font")).collect(),
        glyphs: BTreeMap::new(),
    })
}

impl Fonts {
    /// Distance from the top of a line of `px` pixel text to its baseline.
    pub fn ascent(&self, px: u32) -> i32 {
        let face = &self.faces[Lang::Ja as usize];
        let ascent = face.typographic_ascender().unwrap_or(880) as f32;
        libm::roundf(ascent * px as f32 / face.units_per_em() as f32) as i32
    }

    /// Where `ch` comes from in `lang`: the first face in its chain that has
    /// it, or the base face's "missing glyph" box.
    fn find(&self, ch: char, lang: Lang) -> (Lang, GlyphId) {
        for face in lang.chain() {
            if let Some(id) = self.faces[face as usize].glyph_index(ch) {
                if id.0 != 0 {
                    return (face, id);
                }
            }
        }
        (Lang::Ja, GlyphId(0))
    }

    /// Horizontal advance of `ch` at `px` pixels, without rasterizing it.
    pub fn advance(&self, ch: char, px: u32, lang: Lang) -> f32 {
        if ch.is_control() {
            return 0.0;
        }
        let (face, id) = self.find(ch, lang);
        let face = &self.faces[face as usize];
        face.glyph_hor_advance(id).unwrap_or(0) as f32 * px as f32 / face.units_per_em() as f32
    }

    /// `ch` at `px` pixels as drawn in `lang`, rasterized once and cached.
    pub fn glyph(&mut self, ch: char, px: u32, lang: Lang) -> &Glyph {
        let (face, id) = if ch.is_control() { (Lang::Ja, None) } else {
            let (face, id) = self.find(ch, lang);
            (face, Some(id))
        };
        let key = (face as u8, id.map_or(u16::MAX, |g| g.0), px as u16);
        let faces = &self.faces;
        self.glyphs.entry(key).or_insert_with(|| match id {
            Some(id) => rasterize(&faces[face as usize], id, px),
            None => Glyph { left: 0, top: 0, width: 0, height: 0, advance: 0.0, coverage: Vec::new() },
        })
    }
}

fn rasterize(face: &Face, id: GlyphId, px: u32) -> Glyph {
    let scale = px as f32 / face.units_per_em() as f32;
    let advance = face.glyph_hor_advance(id).unwrap_or(0) as f32 * scale;
    let Some(bbox) = face.glyph_bounding_box(id) else {
        return Glyph { left: 0, top: 0, width: 0, height: 0, advance, coverage: Vec::new() };
    };
    let left = libm::floorf(bbox.x_min as f32 * scale) as i32;
    let right = libm::ceilf(bbox.x_max as f32 * scale) as i32;
    let top = libm::ceilf(bbox.y_max as f32 * scale) as i32;
    let bottom = libm::floorf(bbox.y_min as f32 * scale) as i32;
    let (width, height) = ((right - left).max(1) as u32, (top - bottom).max(1) as u32);

    let mut pen = Pen {
        raster: Rasterizer::new(width as usize, height as usize),
        scale,
        dx: -left as f32,
        top: top as f32,
        last: point(0.0, 0.0),
        start: point(0.0, 0.0),
    };
    face.outline_glyph(id, &mut pen);
    let mut coverage = vec![0u8; (width * height) as usize];
    pen.raster.for_each_pixel_2d(|x, y, a| {
        coverage[(y * width + x) as usize] = (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    });
    Glyph { left, top, width, height, advance, coverage }
}

/// Feeds a glyph outline (font units, y up) to the rasterizer (pixels, y down).
struct Pen {
    raster: Rasterizer,
    scale: f32,
    dx: f32,
    top: f32,
    last: Point,
    start: Point,
}

impl Pen {
    fn at(&self, x: f32, y: f32) -> Point {
        point(x * self.scale + self.dx, self.top - y * self.scale)
    }
}

impl OutlineBuilder for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.last = self.at(x, y);
        self.start = self.last;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.at(x, y);
        self.raster.draw_line(self.last, p);
        self.last = p;
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (c, p) = (self.at(x1, y1), self.at(x, y));
        self.raster.draw_quad(self.last, c, p);
        self.last = p;
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (c1, c2, p) = (self.at(x1, y1), self.at(x2, y2), self.at(x, y));
        self.raster.draw_cubic(self.last, c1, c2, p);
        self.last = p;
    }

    fn close(&mut self) {
        if self.last != self.start {
            self.raster.draw_line(self.last, self.start);
        }
        self.last = self.start;
    }
}
