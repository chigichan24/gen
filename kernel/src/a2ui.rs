//! A2UI 1.0 renderer: surfaces drawn natively from JSON messages.
//!
//! Supported agent-to-renderer messages: `createSurface`, `updateComponents`,
//! `updateDataModel`, `deleteSurface`. Supported Basic Catalog components:
//! Column, Row, Card, Text, Button, Divider, TextField, CheckBox, Icon.
//! Anything else draws as a labelled placeholder, as the spec asks for
//! progressive rendering. Taps on a Button with an `event` action produce an
//! A2UI `action` message for the agent.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::{json, Map, Value};

use crate::gfx::{wrap, Canvas, GLYPH};

const BACKGROUND: u32 = 0xf7f7f5;
const INK: u32 = 0x1f1f1f;
const QUIET: u32 = 0x6b6b6b;
const BORDER: u32 = 0xd0d0d0;
const ACCENT: u32 = 0x2f6feb;
const ON_ACCENT: u32 = 0xffffff;

const BASIC_CATALOG: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";
const MARGIN: u32 = 16;
const GAP: u32 = 10;
const PAD: u32 = 12;

pub struct Surface {
    pub id: String,
    components: BTreeMap<String, Value>,
    data: Value,
}

struct Hit {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    component: String,
}

pub struct Renderer {
    surfaces: Vec<Surface>,
    hits: Vec<Hit>,
}

impl Renderer {
    pub const fn new() -> Self {
        Renderer { surfaces: Vec::new(), hits: Vec::new() }
    }

    fn surface(&mut self, id: &str) -> Result<&mut Surface, String> {
        self.surfaces
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| format!("no surface {id}"))
    }

    /// Apply one agent-to-renderer message (a JSON object).
    pub fn apply(&mut self, message: &str) -> Result<(), String> {
        let msg: Value = serde_json::from_str(message).map_err(|e| e.to_string())?;
        if msg["version"] != "1.0" {
            return Err(String::from("only A2UI version 1.0 is supported"));
        }
        if let Some(m) = msg.get("createSurface") {
            let id = str_field(m, "surfaceId")?;
            if self.surfaces.iter().any(|s| s.id == id) {
                return Err(format!("INTEGRITY_ERROR: surface {id} exists"));
            }
            let mut surface = Surface {
                id: String::from(id),
                components: BTreeMap::new(),
                data: m.get("dataModel").cloned().unwrap_or(json!({})),
            };
            if let Some(list) = m.get("components") {
                surface.put_components(list)?;
            }
            self.surfaces.push(surface);
        } else if let Some(m) = msg.get("updateComponents") {
            let surface = self.surface(str_field(m, "surfaceId")?)?;
            surface.put_components(&m["components"])?;
        } else if let Some(m) = msg.get("updateDataModel") {
            let surface = self.surface(str_field(m, "surfaceId")?)?;
            let path = m.get("path").and_then(Value::as_str).unwrap_or("/");
            let value = m.get("value").cloned().unwrap_or(Value::Null);
            set_path(&mut surface.data, path, value);
        } else if let Some(m) = msg.get("deleteSurface") {
            let id = str_field(m, "surfaceId")?;
            self.surfaces.retain(|s| s.id != id);
        } else {
            return Err(String::from("unknown message"));
        }
        Ok(())
    }

    /// The top surface as a `createSurface` message: its components and its
    /// data model, so it can be saved and applied again after a reboot.
    pub fn export(&self) -> Option<Value> {
        let surface = self.surfaces.last()?;
        Some(json!({
            "version": "1.0",
            "createSurface": {
                "surfaceId": surface.id,
                "catalogId": BASIC_CATALOG,
                "dataModel": surface.data,
                "components": surface.components.values().collect::<Vec<_>>(),
            }
        }))
    }

    /// Every surface, by id, with its components and data model. The
    /// conformance harness compares this with the A2UI reference suite.
    #[cfg_attr(not(feature = "conformance"), allow(dead_code))]
    pub fn state(&self) -> Value {
        let mut surfaces = Map::new();
        for s in &self.surfaces {
            let components: Vec<&Value> = s.components.values().collect();
            surfaces.insert(s.id.clone(), json!({ "components": components, "dataModel": s.data }));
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
        let mut layout = Layout { surface, canvas, hits: &mut self.hits, dry: false };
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
        let mut layout = Layout { surface, canvas: &mut canvas, hits: &mut hits, dry: true };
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
    fn put_components(&mut self, list: &Value) -> Result<(), String> {
        let list = list.as_array().ok_or("components must be an array")?;
        for c in list {
            let id = str_field(c, "id")?;
            self.components.insert(String::from(id), c.clone());
        }
        Ok(())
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

fn str_field<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v.get(key).and_then(Value::as_str).ok_or_else(|| format!("missing {key}"))
}

fn set_path(root: &mut Value, path: &str, value: Value) {
    if path == "/" || path.is_empty() {
        *root = value;
        return;
    }
    let mut node = root;
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        if !node.is_object() {
            *node = json!({});
        }
        let map = node.as_object_mut().unwrap();
        if i + 1 == parts.len() {
            map.insert(part.to_string(), value);
            return;
        }
        node = map.entry(part.to_string()).or_insert(json!({}));
    }
}

struct Layout<'a, 'c> {
    surface: &'a Surface,
    canvas: &'a mut Canvas<'c>,
    hits: &'a mut Vec<Hit>,
    /// When set, compute sizes without drawing (used to size containers
    /// before drawing their background).
    dry: bool,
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

    fn text(&mut self, x: u32, y: u32, text: &str, scale: u32, color: u32, max_x: u32) {
        if !self.dry {
            self.canvas.text(x, y, text, scale, color, max_x);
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
                let (scale, color) = if text.starts_with("# ") {
                    text = text[2..].to_string();
                    (3, ink)
                } else {
                    match variant {
                        "h1" | "h2" => (3, ink),
                        "caption" => (1, if ink == INK { QUIET } else { ink }),
                        _ => (2, ink),
                    }
                };
                let line_h = GLYPH * scale + 4;
                let lines = wrap(&text, w, scale);
                for (i, line) in lines.iter().enumerate() {
                    self.text(x, y + i as u32 * line_h, line, scale, color, x + w);
                }
                lines.len() as u32 * line_h - 4
            }
            "Button" => {
                let primary = c["variant"].as_str() == Some("primary");
                let child = c["child"].as_str().unwrap_or("");
                let label_ink = if primary { ON_ACCENT } else { ACCENT };
                let h = self.measure(child, w - 2 * PAD).max(GLYPH * 2) + 2 * PAD;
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
                self.text(x, y, &label, 1, QUIET, x + w);
                let bh = GLYPH * 2 + 2 * 8;
                self.outline(x, y + 12, w, bh, BORDER);
                self.text(x + 8, y + 20, &value, 2, ink, x + w - 8);
                12 + bh
            }
            "CheckBox" => {
                let label = self.surface.text(&c["label"]);
                let checked = self.surface.resolve(&c["value"]) == Value::Bool(true);
                self.outline(x, y, 16, 16, QUIET);
                if checked {
                    self.fill(x + 4, y + 4, 8, 8, ACCENT);
                }
                // Long labels wrap beside the box instead of being cut off.
                let line_h = GLYPH * 2 + 4;
                let lines = wrap(&label, w.saturating_sub(24), 2);
                for (i, line) in lines.iter().enumerate() {
                    self.text(x + 24, y + i as u32 * line_h, line, 2, ink, x + w);
                }
                (lines.len() as u32 * line_h).saturating_sub(4).max(16)
            }
            "Icon" => {
                let name = self.surface.text(&c["name"]);
                self.text(x, y, &format!("[{name}]"), 2, QUIET, x + w);
                16
            }
            other => {
                self.outline(x, y, w, 28, BORDER);
                self.text(x + 6, y + 10, &format!("[{other}]"), 1, QUIET, x + w);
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
