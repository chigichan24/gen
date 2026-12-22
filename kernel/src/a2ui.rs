//! A2UI 1.0 renderer: surfaces drawn natively from JSON messages.
//!
//! Supported agent-to-renderer messages: `createSurface`, `updateComponents`,
//! `updateDataModel`, `deleteSurface`. Supported Basic Catalog components:
//! Column, Row, Card, Text, Button, Divider, TextField, CheckBox, Icon,
//! Image (only `gen-photo:` URLs, gen's own photos: see `photo.rs`; gen
//! fetches nothing from the network).
//! Anything else draws as a labelled placeholder, as the spec asks for
//! progressive rendering. Taps on a Button with an `event` action produce an
//! A2UI `action` message for the agent.
//!
//! Text language: CJK text needs to know its language to pick the right
//! glyphs (see `font.rs`). gen reads it from the `gen_locale` extension, a
//! BCP 47 tag, in `createSurface.metadata.extensions` for a whole surface or
//! in a component's `@metadata.extensions` for that component and its
//! children. Without one, text is drawn as Japanese.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::{json, Map, Value};

use crate::a2ui_process::{Catalog, Validation, BASIC_CATALOG_ID};
use crate::font::Lang;
use crate::gfx::{wrap, Canvas, Style};

pub const BACKGROUND: u32 = 0xf7f7f5;
pub const INK: u32 = 0x1f1f1f;
pub const QUIET: u32 = 0x6b6b6b;
pub const BORDER: u32 = 0xd0d0d0;
pub const ACCENT: u32 = 0x2f6feb;
pub const ON_ACCENT: u32 = 0xffffff;

const MARGIN: u32 = 16;
const GAP: u32 = 10;
const PAD: u32 = 12;

/// Text sizes in pixels.
const HEADING: u32 = 24;
const BODY: u32 = 16;
const CAPTION: u32 = 12;

/// Extension key that names the language of text (see the module docs).
const LOCALE_EXTENSION: &str = "gen_locale";

pub struct Surface {
    pub id: String,
    pub(crate) components: BTreeMap<String, Value>,
    pub(crate) data: Value,
    /// The catalog components and calls use unless they name their own.
    pub(crate) default_catalog: Option<String>,
    pub(crate) send_data_model: bool,
    pub(crate) metadata: Option<Value>,
}

struct Hit {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    component: String,
}

pub struct Renderer {
    pub(crate) surfaces: Vec<Surface>,
    hits: Vec<Hit>,
    /// Catalogs this renderer accepts; `None` means the built-in Basic
    /// Catalog only.
    pub(crate) catalogs: Option<Vec<Catalog>>,
    /// Graph and schema rules; `None` is permissive, for progressive
    /// rendering of model output.
    pub(crate) validation: Option<Validation>,
}

impl Renderer {
    pub const fn new() -> Self {
        Renderer { surfaces: Vec::new(), hits: Vec::new(), catalogs: None, validation: None }
    }

    /// Replace the catalogs and the validation rules (the conformance
    /// harness sets them per case).
    #[cfg_attr(not(feature = "conformance"), allow(dead_code))]
    pub fn configure(&mut self, catalogs: Option<Vec<Catalog>>, validation: Option<Validation>) {
        self.catalogs = catalogs;
        self.validation = validation;
    }

    pub(crate) fn catalog(&self, id: &str) -> Option<&Catalog> {
        match &self.catalogs {
            Some(list) => list.iter().find(|c| c.id == id),
            None => {
                static mut BASIC: Option<Catalog> = None;
                // SAFETY: single core; initialised once, never moved.
                let basic = unsafe { (*(&raw mut BASIC)).get_or_insert_with(|| Catalog::basic(BASIC_CATALOG_ID, true)) };
                (basic.id == id).then_some(&*basic)
            }
        }
    }

    /// Apply an agent-to-renderer payload: one message, a list, or a
    /// `{"messages": [...]}` wrapper. Messages are checked as the A2UI
    /// reference SDKs check them (see `a2ui_process`); an error names its
    /// category, such as `IntegrityError: ...`.
    pub fn apply(&mut self, message: &str) -> Result<(), String> {
        if crate::a2ui_process::raw_depth(message) > crate::a2ui_process::RAW_DEPTH_LIMIT {
            return Err(String::from("RecursionError: Global recursion limit exceeded: the payload nests too deeply"));
        }
        let payload: Value = serde_json::from_str(message).map_err(|e| format!("ParseError: {e}"))?;
        crate::a2ui_process::process(self, &payload).map_err(|e| e.to_string())
    }

    /// The top surface as a `createSurface` message: its components and its
    /// data model, so it can be saved and applied again after a reboot.
    /// A system surface (a permission prompt or a contract) is never saved:
    /// what it waits for does not survive a reboot.
    pub fn export(&self) -> Option<Value> {
        let surface = self.surfaces.iter().rev().find(|s| !crate::permission::is_system_surface(&s.id))?;
        let mut create = json!({
            "surfaceId": surface.id,
            "dataModel": surface.data,
            "components": surface.components.values().collect::<Vec<_>>(),
        });
        if let Some(catalog) = &surface.default_catalog {
            create["catalogId"] = json!(catalog);
        }
        if let Some(metadata) = &surface.metadata {
            create["metadata"] = metadata.clone();
        }
        Some(json!({ "version": "1.0", "createSurface": create }))
    }

    /// Every surface, by id, with its components and data model. The
    /// conformance harness compares this with the A2UI reference suite.
    #[cfg_attr(not(feature = "conformance"), allow(dead_code))]
    pub fn state(&self) -> Value {
        let mut surfaces = Map::new();
        for s in &self.surfaces {
            let components: Vec<&Value> = s.components.values().collect();
            let mut state = json!({ "components": components, "dataModel": s.data, "sendDataModel": s.send_data_model });
            if let Some(meta) = &s.metadata {
                state["metadata"] = meta.clone();
            }
            surfaces.insert(s.id.clone(), state);
        }
        Value::Object(surfaces)
    }

    /// Draw the top surface over the whole canvas.
    pub fn render(&mut self, canvas: &mut Canvas) {
        canvas.fill(0, 0, canvas.width, canvas.height, BACKGROUND);
        self.hits.clear();
        let Some(surface) = self.surfaces.last() else {
            return;
        };
        let width = canvas.width - 2 * MARGIN;
        let lang = surface.lang();
        let mut layout = Layout { surface, canvas, hits: &mut self.hits, dry: false, lang };
        layout.draw("root", MARGIN, MARGIN + 8, width, INK);
    }

    /// Height in pixels the top surface needs at `width`, measured without
    /// drawing. Used to tell the agent when a screen does not fit.
    pub fn content_height(&self, width: u32) -> u32 {
        let Some(surface) = self.surfaces.last() else {
            return 0;
        };
        let mut nothing: [u32; 0] = [];
        let mut canvas = Canvas { pixels: &mut nothing, width, height: 0 };
        let mut hits = Vec::new();
        let lang = surface.lang();
        let mut layout = Layout { surface, canvas: &mut canvas, hits: &mut hits, dry: true, lang };
        MARGIN + 8 + layout.draw("root", MARGIN, MARGIN + 8, width - 2 * MARGIN, INK) + MARGIN
    }

    /// Turn a tap at (x, y) into an A2UI `action` message, if it hit a
    /// Button whose action sends an event to the agent.
    pub fn tap(&self, x: u32, y: u32) -> Option<String> {
        let surface = self.surfaces.last()?;
        let hit = self
            .hits
            .iter()
            .rev()
            .find(|h| x >= h.x && x < h.x + h.w && y >= h.y && y < h.y + h.h)?;
        let component = surface.components.get(&hit.component)?;
        let event = component.get("action")?.get("event")?;
        let mut context = Map::new();
        if let Some(ctx) = event.get("context").and_then(Value::as_object) {
            for (key, value) in ctx {
                context.insert(key.clone(), surface.resolve(value));
            }
        }
        let mut action = json!({
            "name": event.get("name")?.clone(),
            "surfaceId": surface.id,
            "sourceComponentId": hit.component,
            "timestamp": crate::rtc::iso8601(),
            "context": context,
        });
        if let Some(message) = event.get("userMessage") {
            action["userMessage"] = surface.resolve(message);
        }
        Some(json!({ "version": "1.0", "action": action }).to_string())
    }
}

impl Surface {
    /// The language of the surface's text unless a component says otherwise.
    fn lang(&self) -> Lang {
        self.metadata.as_ref().and_then(locale).unwrap_or(Lang::DEFAULT)
    }

    /// Resolve a dynamic value: a literal, or `{"@path": "/a/b"}`.
    fn resolve(&self, value: &Value) -> Value {
        match value.get("@path").and_then(Value::as_str) {
            Some(path) => self.data.pointer(path).cloned().unwrap_or(Value::Null),
            None => value.clone(),
        }
    }

    fn text(&self, value: &Value) -> String {
        match self.resolve(value) {
            Value::String(s) => s,
            Value::Null => String::new(),
            other => other.to_string(),
        }
    }
}

/// The language named by a `metadata` object's `gen_locale` extension.
fn locale(metadata: &Value) -> Option<Lang> {
    let tag = metadata.get("extensions")?.get(LOCALE_EXTENSION)?.as_str()?;
    Lang::from_tag(tag)
}

struct Layout<'a, 'c> {
    surface: &'a Surface,
    canvas: &'a mut Canvas<'c>,
    hits: &'a mut Vec<Hit>,
    /// When set, compute sizes without drawing (used to size containers
    /// before drawing their background).
    dry: bool,
    /// Language of the component being drawn, inherited by its children.
    lang: Lang,
}

impl Layout<'_, '_> {
    fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, color: u32) {
        if !self.dry {
            self.canvas.fill(x, y, w, h, color);
        }
    }

    fn outline(&mut self, x: u32, y: u32, w: u32, h: u32, color: u32) {
        if !self.dry {
            self.canvas.outline(x, y, w, h, color);
        }
    }

    fn style(&self, px: u32) -> Style {
        Style { px, lang: self.lang }
    }

    fn text(&mut self, x: u32, y: u32, text: &str, px: u32, color: u32, max_x: u32) {
        if !self.dry {
            let style = self.style(px);
            self.canvas.text(x, y, text, style, color, max_x);
        }
    }

    /// Height of component `id` at width `w`, without drawing it.
    fn measure(&mut self, id: &str, w: u32) -> u32 {
        let was = core::mem::replace(&mut self.dry, true);
        let h = self.draw(id, 0, 0, w, INK);
        self.dry = was;
        h
    }

    /// Draw component `id` at (x, y) in `w` pixels of width; return its height.
    fn draw(&mut self, id: &str, x: u32, y: u32, w: u32, ink: u32) -> u32 {
        let Some(c) = self.surface.components.get(id) else {
            return 0; // not arrived yet: progressive rendering
        };
        let outer = self.lang;
        if let Some(lang) = c.get("@metadata").and_then(locale) {
            self.lang = lang;
        }
        let h = self.draw_component(id, c, x, y, w, ink);
        self.lang = outer;
        h
    }

    fn draw_component(&mut self, id: &str, c: &Value, x: u32, y: u32, w: u32, ink: u32) -> u32 {
        let kind = c["component"].as_str().unwrap_or("");
        match kind {
            "Column" | "List" => {
                let mut h = 0;
                for child in children(c) {
                    let ch = self.draw(&child, x, y + h, w, ink);
                    if ch > 0 {
                        h += ch + GAP;
                    }
                }
                h.saturating_sub(GAP)
            }
            "Row" => {
                let kids = children(c);
                if kids.is_empty() {
                    return 0;
                }
                let n = kids.len() as u32;
                let cw = (w - GAP * (n - 1)) / n;
                let mut h = 0;
                for (i, child) in kids.iter().enumerate() {
                    h = h.max(self.draw(child, x + i as u32 * (cw + GAP), y, cw, ink));
                }
                h
            }
            "Card" => {
                let child = c["child"].as_str().unwrap_or("");
                // Draw the child first to learn the height, then the border.
                let h = self.draw(child, x + PAD, y + PAD, w - 2 * PAD, ink) + 2 * PAD;
                self.outline(x, y, w, h, BORDER);
                h
            }
            "Text" => {
                let mut text = self.surface.text(&c["text"]);
                let variant = c["variant"].as_str().unwrap_or("body");
                let (px, color) = if text.starts_with("# ") {
                    text = text[2..].to_string();
                    (HEADING, ink)
                } else {
                    match variant {
                        "caption" => (CAPTION, if ink == INK { QUIET } else { ink }),
                        _ => (BODY, ink),
                    }
                };
                let style = self.style(px);
                let line_h = style.line_height();
                let lines = wrap(&text, w, style);
                for (i, line) in lines.iter().enumerate() {
                    self.text(x, y + i as u32 * line_h, line, px, color, x + w);
                }
                lines.len() as u32 * line_h - (line_h - px)
            }
            "Button" => {
                let primary = c["variant"].as_str() == Some("primary");
                let child = c["child"].as_str().unwrap_or("");
                let label_ink = if primary { ON_ACCENT } else { ACCENT };
                let h = self.measure(child, w - 2 * PAD).max(BODY) + 2 * PAD;
                if primary {
                    self.fill(x, y, w, h, ACCENT);
                } else {
                    self.outline(x, y, w, h, ACCENT);
                }
                self.draw(child, x + PAD, y + PAD, w - 2 * PAD, label_ink);
                if !self.dry {
                    self.hits.push(Hit { x, y, w, h, component: String::from(id) });
                }
                h
            }
            "Divider" => {
                self.fill(x, y + 4, w, 1, BORDER);
                9
            }
            "TextField" => {
                let label = self.surface.text(&c["label"]);
                let value = self.surface.text(&c["value"]);
                self.text(x, y, &label, CAPTION, QUIET, x + w);
                let top = CAPTION + 4;
                let bh = BODY + 2 * 8;
                self.outline(x, y + top, w, bh, BORDER);
                self.text(x + 8, y + top + 8, &value, BODY, ink, x + w - 8);
                top + bh
            }
            "CheckBox" => {
                let label = self.surface.text(&c["label"]);
                let checked = self.surface.resolve(&c["value"]) == Value::Bool(true);
                self.outline(x, y, 16, 16, QUIET);
                if checked {
                    self.fill(x + 4, y + 4, 8, 8, ACCENT);
                }
                // Long labels wrap beside the box instead of being cut off.
                let style = self.style(BODY);
                let line_h = style.line_height();
                let lines = wrap(&label, w.saturating_sub(24), style);
                for (i, line) in lines.iter().enumerate() {
                    self.text(x + 24, y + i as u32 * line_h, line, BODY, ink, x + w);
                }
                (lines.len() as u32 * line_h).saturating_sub(line_h - BODY).max(16)
            }
            "Image" => {
                let url = self.surface.text(&c["url"]);
                // `variant` hints at the size; a photo is never taller
                // than it is wide on screen, nor taller than this.
                let max_h = match c["variant"].as_str() {
                    Some("icon") => 24,
                    Some("avatar") => 48,
                    Some("smallFeature") => 120,
                    Some("largeFeature" | "header") => 480,
                    _ => 240,
                };
                let Some(photo) = crate::photo::album().get(&url) else {
                    let label = self.surface.text(&c["description"]);
                    let label = if label.is_empty() { url } else { label };
                    self.outline(x, y, w, 28, BORDER);
                    self.text(x + 6, y + 8, &format!("[{label}]"), CAPTION, QUIET, x + w);
                    return 28;
                };
                let (pw, ph) = crate::photo::fit(photo.width, photo.height, w, max_h.min(w));
                if !self.dry {
                    let (width, height) = (self.canvas.width, self.canvas.height);
                    crate::photo::blit(self.canvas.pixels, width, height, x + (w - pw) / 2, y, pw, ph, photo);
                }
                ph
            }
            "Icon" => {
                let name = self.surface.text(&c["name"]);
                self.text(x, y, &format!("[{name}]"), BODY, QUIET, x + w);
                16
            }
            other => {
                self.outline(x, y, w, 28, BORDER);
                self.text(x + 6, y + 8, &format!("[{other}]"), CAPTION, QUIET, x + w);
                28
            }
        }
    }
}

fn children(c: &Value) -> Vec<String> {
    c["children"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default()
}
