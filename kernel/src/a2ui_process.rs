//! A2UI 1.0 message processing: checks every message the way the A2UI
//! reference SDKs do before it changes a surface.
//!
//! The rules follow the v1.0 protocol (`specification/v1_0/docs/
//! a2ui_protocol.md`) and the reference message processor in the A2UI
//! repository. They are checked by the A2UI conformance suite; see
//! `docs/compatibility.md`.
//!
//! Errors carry the reference SDKs' categories (`ValidationError`,
//! `IntegrityError`, `CatalogError`, `RecursionError`) as a prefix, so an
//! agent, the Generator, or the conformance harness can tell them apart.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::{json, Map, Value};

use crate::a2ui::{Renderer, Surface};
use crate::a2ui_schema::{common_types, is_identifier, kind, Checker, Doc};

pub const BASIC_CATALOG_ID: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";
const MAX_DEPTH: usize = 50;

/// A failed message, with the reference SDKs' error category.
pub struct Fail {
    pub category: &'static str,
    pub message: String,
}

impl Fail {
    fn validation(message: String) -> Fail {
        Fail { category: "ValidationError", message }
    }
    fn integrity(message: String) -> Fail {
        Fail { category: "IntegrityError", message }
    }
    fn catalog(message: String) -> Fail {
        Fail { category: "CatalogError", message }
    }
    fn recursion(message: String) -> Fail {
        Fail { category: "RecursionError", message }
    }
    fn data(message: String) -> Fail {
        Fail { category: "DataError", message }
    }
}

impl core::fmt::Display for Fail {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}: {}", self.category, self.message)
    }
}

/// A catalog the renderer knows: components and functions as JSON Schema.
pub struct Catalog {
    pub id: String,
    pub version: String,
    /// `{"components": {...}, "functions": {...}, "$defs": {...}}`
    pub doc: Value,
}

impl Catalog {
    /// The A2UI 1.0 Basic Catalog, built into the kernel.
    pub fn basic(id: &str, with_functions: bool) -> Catalog {
        let mut doc: Value = serde_json::from_str(include_str!("../spec/a2ui/basic_catalog_v1.json")).unwrap_or(json!({}));
        if !with_functions {
            if let Some(m) = doc.as_object_mut() {
                m.remove("functions");
            }
        }
        Catalog { id: String::from(id), version: String::from("1.0"), doc }
    }

    fn component(&self, name: &str) -> Option<&Value> {
        self.doc.get("components")?.get(name)
    }

    fn function(&self, name: &str) -> Option<&Value> {
        self.doc.get("functions")?.get(name)
    }

    /// Whether the component's schema declares `prop` (one of `metadata`,
    /// `catalogId`, `accessibility`, `checks`) as a property of its own. If
    /// not, a bare key of that name is the legacy form of the `@` envelope
    /// key. Follows the reference SDKs' `get_custom_envelope_properties`.
    fn declares(&self, component: &str, prop: &str) -> bool {
        let Some(schema) = self.component(component) else {
            return false;
        };
        let mut blocks = Vec::new();
        property_blocks(self, schema, &mut blocks, 0);
        blocks.iter().any(|props| match props.get(prop) {
            Some(p) => !is_standard_mixin(prop, p, props.contains_key("id")),
            None => false,
        })
    }
}

/// Every `properties` block of a schema, through `allOf`/`anyOf`/`oneOf`
/// and local `$defs` (not the standard ComponentCommon/Checkable mixins).
fn property_blocks<'a>(catalog: &'a Catalog, schema: &'a Value, out: &mut Vec<&'a Map<String, Value>>, depth: u32) {
    if depth > 8 {
        return;
    }
    if let Some(p) = schema.get("properties").and_then(Value::as_object) {
        out.push(p);
    }
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        if let Some(name) = r.strip_prefix("#/$defs/") {
            if name != "ComponentCommon" && name != "Checkable" {
                if let Some(def) = catalog.doc.pointer(&format!("/$defs/{name}")) {
                    property_blocks(catalog, def, out, depth + 1);
                }
            }
        }
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        for branch in schema.get(key).and_then(Value::as_array).into_iter().flatten() {
            property_blocks(catalog, branch, out, depth + 1);
        }
    }
}

fn is_standard_mixin(prop: &str, schema: &Value, inline_id: bool) -> bool {
    let r = schema.get("$ref").and_then(Value::as_str).unwrap_or("");
    match prop {
        "accessibility" => r.ends_with("/AccessibilityAttributes"),
        "checks" => r.ends_with("/Checkable") || schema.pointer("/items/$ref").and_then(Value::as_str).is_some_and(|i| i.ends_with("/CheckRule")),
        "metadata" => {
            r.ends_with("/ComponentCommonMetadata")
                || (inline_id
                    && schema["type"] == "object"
                    && schema.get("properties").and_then(Value::as_object).is_some_and(|p| p.len() == 1 && p.contains_key("extensions")))
        }
        "catalogId" => inline_id && schema["type"] == "string",
        _ => false,
    }
}

/// `_schema_has_property` in the reference SDKs: any `$ref` may declare it.
fn schema_has_property(schema: &Value, prop: &str) -> bool {
    if schema.get("$ref").is_some() || schema.get("properties").and_then(|p| p.get(prop)).is_some() {
        return true;
    }
    ["allOf", "anyOf", "oneOf"]
        .iter()
        .any(|k| schema.get(*k).and_then(Value::as_array).is_some_and(|b| b.iter().any(|s| schema_has_property(s, prop))))
}

/// Which graph rules a surface's components must follow. `None` on the
/// renderer means permissive (progressive rendering, as the shell needs).
#[derive(Clone, Copy, Default)]
pub struct Validation {
    pub allow_orphans: bool,
    pub allow_dangling: bool,
    pub allow_missing_root: bool,
    pub allow_unknown_elements: bool,
}

/// `v0.9`, `0.9.1`, `1.0` -> major.minor.
fn canonical(version: &str) -> String {
    let v = version.trim_start_matches('v').replace('_', ".");
    let mut parts = v.split('.');
    let major = parts.next().unwrap_or("");
    let minor = parts.next().unwrap_or("0");
    format!("{major}.{minor}")
}

fn compatible(a: &str, b: &str) -> bool {
    canonical(a) == canonical(b)
}

/// Process a payload: one message, an array of messages, or a
/// `{"messages": [...]}` wrapper. Stops at the first failing message;
/// messages before it stay applied.
pub fn process(renderer: &mut Renderer, payload: &Value) -> Result<(), Fail> {
    let mut items = Vec::new();
    unwrap(payload, &mut items);
    // Every message is checked for depth and path syntax before any runs.
    for item in &items {
        check_depth_and_paths(item, 0)?;
    }
    items.into_iter().try_for_each(|m| message(renderer, m))
}

fn unwrap<'a>(payload: &'a Value, out: &mut Vec<&'a Value>) {
    match payload {
        Value::Array(list) => list.iter().for_each(|m| unwrap(m, out)),
        Value::Object(m) if m.get("messages").is_some_and(Value::is_array) => unwrap(&m["messages"], out),
        _ => out.push(payload),
    }
}

/// The reference SDKs' `validate_recursion_and_paths`: no value deeper than
/// the global limit, and every `path` / `@path` a valid JSON Pointer (each
/// `~` followed by `0` or `1`).
fn check_depth_and_paths(value: &Value, depth: usize) -> Result<(), Fail> {
    if depth > MAX_DEPTH {
        return Err(Fail::recursion(format!("Global recursion limit exceeded: Depth > {MAX_DEPTH}")));
    }
    match value {
        Value::Array(items) => items.iter().try_for_each(|v| check_depth_and_paths(v, depth + 1)),
        Value::Object(map) => {
            for key in ["path", "@path"] {
                if let Some(Value::String(p)) = map.get(key) {
                    let bad = p.split('~').skip(1).any(|rest| !(rest.starts_with('0') || rest.starts_with('1')));
                    if bad {
                        return Err(Fail::validation(format!("Invalid path syntax: '{p}'")));
                    }
                }
            }
            map.values().try_for_each(|v| check_depth_and_paths(v, depth + 1))
        }
        _ => Ok(()),
    }
}

/// Nesting depth of raw JSON text, without parsing it, so that a payload
/// too deep to parse safely is refused before it reaches the parser.
pub fn raw_depth(text: &str) -> usize {
    let (mut depth, mut max, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for b in text.bytes() {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                max = max.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

/// Deeper than any valid payload can be: the message limit plus a list and
/// a wrapper around it, plus slack.
pub const RAW_DEPTH_LIMIT: usize = MAX_DEPTH + 8;

const OPS: [&str; 6] = ["createSurface", "updateComponents", "updateDataModel", "deleteSurface", "callRendererFunction", "agentFunctionResponse"];

fn message(r: &mut Renderer, msg: &Value) -> Result<(), Fail> {
    let m = msg.as_object().ok_or_else(|| Fail::validation(String::from("a message must be an object")))?;
    match m.get("version") {
        None => return Err(Fail::validation(String::from("Missing required version field"))),
        Some(Value::String(v)) if v == "1.0" => {}
        Some(v) => {
            let v = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
            return Err(Fail::validation(format!("Unsupported protocol version '{v}' (gen speaks A2UI 1.0)")));
        }
    }
    let ops: Vec<&str> = m.keys().map(String::as_str).filter(|k| *k != "version").collect();
    if ops.len() != 1 {
        return Err(Fail::validation(format!("Message contains multiple conflicting update actions: {ops:?}")));
    }
    let op = ops[0];
    if !OPS.contains(&op) {
        return Err(Fail::validation(format!("action '{op}' is not supported in protocol version 1.0")));
    }
    let body = m[op].as_object().ok_or_else(|| Fail::validation(format!("{op} must be an object")))?;
    let surface_id = || -> Result<String, Fail> {
        match body.get("surfaceId") {
            Some(Value::String(s)) => Ok(s.clone()),
            Some(v) => Err(Fail::validation(format!("{op}.surfaceId must be a string, got {}", kind(v)))),
            None => Err(Fail::validation(format!("{op}.surfaceId is required"))),
        }
    };
    match op {
        "createSurface" => create_surface(r, body, surface_id()?),
        "updateComponents" => {
            let id = surface_id()?;
            let components = body.get("components").ok_or_else(|| Fail::validation(String::from("updateComponents.components is required")))?;
            update_components(r, &id, components)
        }
        "updateDataModel" => {
            let id = surface_id()?;
            let surface = find(r, &id)?;
            let path = match body.get("path") {
                None => "/",
                Some(Value::String(p)) => p.as_str(),
                Some(v) => return Err(Fail::validation(format!("updateDataModel.path must be a string, got {}", kind(v)))),
            };
            if !path.is_empty() && !path.starts_with('/') {
                return Err(Fail::validation(format!("/path: '{path}' is not a valid JSON Pointer path")));
            }
            if let Some(bad) = path.split('/').find(|seg| matches!(*seg, "__proto__" | "constructor" | "prototype")) {
                return Err(Fail::data(format!("forbidden data model path segment '{bad}' in '{path}'")));
            }
            let value = body.get("value").cloned().unwrap_or(Value::Null);
            // Apply to a copy so a failed write leaves no half-made objects behind.
            let mut data = surface.data.clone();
            set_path(&mut data, path, value)?;
            surface.data = data;
            Ok(())
        }
        "deleteSurface" => {
            let id = surface_id()?;
            r.surfaces.retain(|s| s.id != id);
            Ok(())
        }
        other => Err(Fail::validation(format!("{other} is not supported by gen yet"))),
    }
}

fn find<'a>(r: &'a mut Renderer, id: &str) -> Result<&'a mut Surface, Fail> {
    r.surfaces
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or_else(|| Fail::integrity(format!("Surface not found for message: {id}")))
}

fn check_metadata(meta: &Value, context: &str) -> Result<(), Fail> {
    let m = meta.as_object().ok_or_else(|| Fail::validation(format!("{context} must be an object")))?;
    for (key, value) in m {
        if key != "extensions" {
            return Err(Fail::validation(format!("Unexpected property '{key}' in {context}; only 'extensions' is allowed.")));
        }
        let ext = value.as_object().ok_or_else(|| Fail::validation(format!("{context}.extensions must be an object")))?;
        if let Some(bad) = ext.keys().find(|k| !is_identifier(k)) {
            return Err(Fail::validation(format!("Invalid UAX #31 extension identifier '{bad}' in {context}.extensions.")));
        }
    }
    Ok(())
}

fn create_surface(r: &mut Renderer, body: &Map<String, Value>, id: String) -> Result<(), Fail> {
    const KNOWN: [&str; 6] = ["surfaceId", "catalogId", "sendDataModel", "components", "dataModel", "metadata"];
    let default_catalog = match body.get("catalogId") {
        None => None,
        Some(Value::String(c)) => {
            let catalog = r.catalog(c).ok_or_else(|| Fail::catalog(format!("Catalog not found: {c}")))?;
            if !compatible(&catalog.version, "1.0") {
                return Err(Fail::catalog(format!(
                    "Surface '{id}' catalog '{c}' specification version ({}) does not match message protocol version (1.0).",
                    catalog.version
                )));
            }
            Some(c.clone())
        }
        Some(v) => return Err(Fail::validation(format!("createSurface.catalogId must be a string, got {}", kind(v)))),
    };
    if r.surfaces.iter().any(|s| s.id == id) {
        return Err(Fail::integrity(format!("Surface {id} already exists.")));
    }
    if r.validation.is_some() {
        if let Some(extra) = body.keys().find(|k| !KNOWN.contains(&k.as_str())) {
            return Err(Fail::validation(format!("createSurface.{extra} is not an allowed property")));
        }
    }
    let send_data_model = match body.get("sendDataModel") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(v) => return Err(Fail::validation(format!("createSurface.sendDataModel must be a boolean, got {}", kind(v)))),
    };
    let metadata = body.get("metadata").cloned();
    if let Some(meta) = &metadata {
        check_metadata(meta, &format!("surface '{id}' metadata"))?;
    }
    let data = match body.get("dataModel") {
        None => json!({}),
        Some(Value::Object(d)) => Value::Object(d.clone()),
        Some(v) => return Err(Fail::validation(format!("createSurface.dataModel must be an object, got {}", kind(v)))),
    };
    r.surfaces.push(Surface {
        id: id.clone(),
        components: BTreeMap::new(),
        data,
        default_catalog,
        send_data_model,
        metadata,
    });
    if let Some(components) = body.get("components") {
        if let Err(e) = update_components(r, &id, components) {
            r.surfaces.retain(|s| s.id != id);
            return Err(e);
        }
    }
    Ok(())
}

/// A component after catalog resolution, before it is stored.
struct Incoming {
    id: String,
    kind: String,
    catalog: String,
    /// The component as stored: properties plus `@metadata`/`@catalogId`.
    stored: Value,
    /// The same, before `@@` escapes are undone: what the schemas describe.
    wire: Value,
}

fn update_components(r: &mut Renderer, surface_id: &str, list: &Value) -> Result<(), Fail> {
    let surface = r.surfaces.iter().find(|s| s.id == surface_id).ok_or_else(|| Fail::integrity(format!("Surface not found for message: {surface_id}")))?;
    let list = list.as_array().ok_or_else(|| Fail::validation(String::from("Components payload must be a list.")))?;

    let mut incoming = Vec::new();
    for (i, c) in list.iter().enumerate() {
        incoming.push(resolve_component(r, surface, c, i)?);
    }
    for c in &incoming {
        check_calls(r, surface, &c.wire, &format!("/components/{}", c.id))?;
    }
    let mut seen = BTreeSet::new();
    for (i, c) in incoming.iter().enumerate() {
        if !seen.insert(c.id.as_str()) {
            return Err(Fail::integrity(format!("Duplicate component ID '{}' in update payload (/components/{i}/id).", c.id)));
        }
    }
    if let Some(rules) = r.validation {
        for (i, c) in incoming.iter().enumerate() {
            check_component_schema(r, c, i, rules)?;
        }
    }
    let mut prospective: BTreeMap<String, (String, String, Value)> = surface
        .components
        .iter()
        .map(|(id, v)| (id.clone(), (component_kind(v), component_catalog(surface, v), v.clone())))
        .collect();
    for c in &incoming {
        prospective.insert(c.id.clone(), (c.kind.clone(), c.catalog.clone(), c.stored.clone()));
    }
    let edges: BTreeMap<&str, Vec<(String, String)>> = prospective
        .iter()
        .map(|(id, (kind_name, catalog, v))| (id.as_str(), child_refs(r, kind_name, catalog, v)))
        .collect();
    check_composition(r, &prospective, &edges)?;
    if let Some(rules) = r.validation {
        check_graph(&prospective, &edges, rules)?;
    }

    let surface = r.surfaces.iter_mut().find(|s| s.id == surface_id).unwrap();
    for c in incoming {
        surface.components.insert(c.id, c.stored);
    }
    Ok(())
}

fn component_kind(v: &Value) -> String {
    String::from(v["component"].as_str().unwrap_or(""))
}

fn component_catalog(surface: &Surface, v: &Value) -> String {
    v.get("@catalogId")
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| surface.default_catalog.clone())
        .unwrap_or_default()
}

fn resolve_component(r: &Renderer, surface: &Surface, c: &Value, index: usize) -> Result<Incoming, Fail> {
    let map = c.as_object().ok_or_else(|| Fail::validation(format!("/components/{index}: a component must be an object")))?;
    let id = match map.get("id") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => return Err(Fail::validation(format!("/components/{index}/id: Component update payload is missing an 'id'"))),
    };
    if !is_identifier(&id) {
        return Err(Fail::validation(format!("/components/{index}/id: Component id '{id}' must be a valid UAX #31 identifier")));
    }
    let kind_name = match map.get("component") {
        Some(Value::String(s)) => s.clone(),
        _ => return Err(Fail::validation(format!("Component {id} is missing the required 'component' field."))),
    };
    if !is_identifier(&kind_name) {
        return Err(Fail::validation(format!("/components/{index}/component: Component type '{kind_name}' must be a valid UAX #31 identifier")));
    }
    let default = surface.default_catalog.as_deref().and_then(|c| r.catalog(c));
    let bare_catalog_is_prop = default.is_some_and(|d| d.declares(&kind_name, "catalogId"));
    let named = if map.contains_key("@catalogId") {
        if map.contains_key("catalogId") && !bare_catalog_is_prop {
            return Err(Fail::validation(format!("Component '{id}' cannot specify both '@catalogId' and legacy 'catalogId'.")));
        }
        Some(("@catalogId", &map["@catalogId"]))
    } else if map.contains_key("catalogId") && !bare_catalog_is_prop {
        Some(("catalogId", &map["catalogId"]))
    } else {
        None
    };
    let catalog_id = match named {
        Some((key, value)) => {
            let name = value.as_str().ok_or_else(|| Fail::validation(format!("Component {id} has a non-string '{key}'.")))?;
            match r.catalog(name) {
                Some(c) if compatible(&c.version, "1.0") => String::from(name),
                Some(c) => {
                    return Err(Fail::catalog(format!(
                        "Component {id} catalog '{name}' has different protocol version {} than surface {} (1.0).",
                        c.version, surface.id
                    )));
                }
                None => return Err(Fail::catalog(format!("Catalog not found: {name}"))),
            }
        }
        None => surface
            .default_catalog
            .clone()
            .ok_or_else(|| Fail::catalog(format!("Component {id} names no catalogId and surface {} has no default catalogId.", surface.id)))?,
    };
    let catalog = r.catalog(&catalog_id).unwrap();

    // Envelope keys: `@metadata`, `@catalogId`, and their legacy bare forms
    // unless the component's schema declares a property of that name.
    let mut stored = Map::new();
    let mut wire = Map::new();
    for (key, value) in map {
        // A bare `catalogId` that routed the component is the envelope key,
        // even if the target catalog declares a property of that name.
        let routed = key == "catalogId" && named.is_some_and(|(k, _)| k == "catalogId");
        let legacy = routed || (matches!(key.as_str(), "metadata" | "catalogId" | "accessibility" | "checks") && !catalog.declares(&kind_name, key));
        let at = format!("@{key}");
        if legacy && map.contains_key(&at) {
            return Err(Fail::validation(format!("Component '{id}' cannot specify both '{at}' and legacy '{key}'.")));
        }
        let key = if legacy { at } else { key.clone() };
        if key == "@metadata" {
            if value.is_null() {
                return Err(Fail::validation(format!("Component '{id}' {key} cannot be null.")));
            }
            check_metadata(value, &format!("component '{id}' metadata"))?;
        }
        if key == "@catalogId" && named.is_none() {
            continue;
        }
        let plain = if key.starts_with('@') { value.clone() } else { unescape_at(value) };
        wire.insert(key.clone(), value.clone());
        stored.insert(key, plain);
    }
    Ok(Incoming { id, kind: kind_name, catalog: catalog_id, stored: Value::Object(stored), wire: Value::Object(wire) })
}

fn check_component_schema(r: &Renderer, c: &Incoming, index: usize, rules: Validation) -> Result<(), Fail> {
    let catalog = r.catalog(&c.catalog).unwrap();
    let Some(schema) = catalog.component(&c.kind) else {
        if rules.allow_unknown_elements {
            return Ok(());
        }
        return Err(Fail::validation(format!("Unknown component '{}' in catalog {} (/components/{index}).", c.kind, c.catalog)));
    };
    // Envelope keys belong to the message, not the component, so a schema
    // that does not declare one does not see it.
    let mut props = c.wire.clone();
    let required: Vec<&str> = schema.get("required").and_then(Value::as_array).map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    if let Some(m) = props.as_object_mut() {
        m.remove("@catalogId");
        m.remove("@metadata");
        for key in ["id", "component", "catalogId", "metadata"] {
            if !schema_has_property(schema, key) && !required.contains(&key) {
                m.remove(key);
            }
        }
    }
    let checker = Checker { catalog: &catalog.doc };
    checker
        .check(schema, Doc::Catalog(&catalog.doc), &props, &format!("/components/{index}"))
        .map_err(|e| Fail::validation(format!("Validation failed for component '{}': {e}", c.kind)))?;
    // The published `Component` schema closes the envelope
    // (`unevaluatedProperties: false`): every key must be declared by the
    // component's schema or be an envelope key.
    if !rules.allow_unknown_elements {
        let mut declared = Vec::new();
        declared_keys(catalog, schema, Doc::Catalog(&catalog.doc), &mut declared, 0);
        if let Some(m) = c.stored.as_object() {
            for key in m.keys() {
                let envelope = matches!(key.as_str(), "id" | "component" | "@catalogId" | "@metadata" | "@accessibility");
                if !envelope && !declared.iter().any(|d| d == key) {
                    return Err(Fail::validation(format!("/components/{index}/{key}: '{key}' is not a property of '{}'", c.kind)));
                }
            }
        }
    }
    Ok(())
}

/// Every property name a schema declares, through `$ref` (catalog-local and
/// common_types.json) and `allOf`/`anyOf`/`oneOf`.
fn declared_keys(catalog: &Catalog, schema: &Value, doc: Doc, out: &mut Vec<String>, depth: u32) {
    if depth > 12 {
        return;
    }
    if let Some(p) = schema.get("properties").and_then(Value::as_object) {
        out.extend(p.keys().cloned());
    }
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        if let Some((file, pointer)) = r.split_once('#') {
            let (root, d) = match (file, doc) {
                ("common_types.json", _) | ("", Doc::Common) => (common_types(), Doc::Common),
                _ => (&catalog.doc, Doc::Catalog(&catalog.doc)),
            };
            if let Some(target) = root.pointer(pointer) {
                declared_keys(catalog, target, d, out, depth + 1);
            }
        }
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        for branch in schema.get(key).and_then(Value::as_array).into_iter().flatten() {
            declared_keys(catalog, branch, doc, out, depth + 1);
        }
    }
}

/// `@@key` is the escape for a literal `@key` in a property value (A2UI 1.0
/// reserves `@`-prefixed keys such as `@path` and `@call`).
fn unescape_at(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(unescape_at).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let k = if k.starts_with("@@") { String::from(&k[1..]) } else { k.clone() };
                    let v = if k.starts_with('@') && !m.contains_key(&format!("@{k}")) { v.clone() } else { unescape_at(v) };
                    (k, v)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Check every function call (`{"@call": ...}`) in a component against the
/// catalog it resolves to.
fn check_calls(r: &Renderer, surface: &Surface, value: &Value, path: &str) -> Result<(), Fail> {
    match value {
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                check_calls(r, surface, v, &format!("{path}/{i}"))?;
            }
        }
        Value::Object(map) => {
            if map.contains_key("@call") {
                check_call(r, surface, map, path)?;
                if let Some(args) = map.get("args") {
                    check_calls(r, surface, args, &format!("{path}/args"))?;
                }
            } else {
                for (k, v) in map {
                    check_calls(r, surface, v, &format!("{path}/{k}"))?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_call(r: &Renderer, surface: &Surface, call: &Map<String, Value>, path: &str) -> Result<(), Fail> {
    let name = match call.get("@call") {
        Some(Value::String(n)) if is_identifier(n.strip_prefix('@').unwrap_or(n)) => n.as_str(),
        Some(Value::String(n)) => return Err(Fail::validation(format!("{path}: function name '{n}' is not a valid UAX #31 identifier"))),
        _ => return Err(Fail::validation(format!("{path}/@call: must be a string"))),
    };
    if let Some(system) = name.strip_prefix('@') {
        if system != "index" {
            return Err(Fail::validation(format!("{path}: Unrecognized system function '{name}'")));
        }
        let schema = common_types().pointer("/$defs/IndexSystemFunction").unwrap();
        let checker = Checker { catalog: &Value::Null };
        return checker.check(schema, Doc::Common, &Value::Object(call.clone()), path).map_err(Fail::validation);
    }
    let catalog_id = match call.get("catalogId") {
        Some(Value::String(c)) if c.is_empty() => return Err(Fail::catalog(format!("{path}: Catalog not found: (empty catalogId)"))),
        Some(Value::String(c)) => c.clone(),
        Some(v) => return Err(Fail::validation(format!("{path}/catalogId: must be a string, got {}", kind(v)))),
        None => surface
            .default_catalog
            .clone()
            .ok_or_else(|| Fail::catalog(format!("{path}: call to '{name}' names no catalogId and surface {} has no default catalogId", surface.id)))?,
    };
    let catalog = match r.catalog(&catalog_id) {
        Some(c) if compatible(&c.version, "1.0") => c,
        Some(c) => return Err(Fail::catalog(format!("{path}: Catalog not found: {catalog_id} (it is for protocol version {})", c.version))),
        None => return Err(Fail::catalog(format!("{path}: Catalog not found: {catalog_id}"))),
    };
    let Some(def) = catalog.function(name) else {
        if r.validation.is_some_and(|v| !v.allow_unknown_elements) {
            return Err(Fail::validation(format!("{path}: Unrecognized function '{name}' in catalog {catalog_id}")));
        }
        return Ok(());
    };
    // A binding or check is a call from the renderer, so a function only the
    // agent may call cannot appear here.
    if def.get("allowedCallers").and_then(Value::as_str) == Some("agentOnly") {
        return Err(Fail::validation(format!("{path}: '{name}' is agentOnly and cannot be called by the renderer")));
    }
    let args = call.get("args").cloned().unwrap_or(json!({}));
    if !args.is_object() {
        return Err(Fail::validation(format!("{path}/args: arguments of '{name}' must be an object")));
    }
    let Some(args_schema) = def.pointer("/properties/args") else {
        return Ok(());
    };
    let checker = Checker { catalog: &catalog.doc };
    checker
        .check(args_schema, Doc::Catalog(&catalog.doc), &args, &format!("{path}/args"))
        .map_err(|e| Fail::validation(format!("invalid arguments for '{name}': {e}")))
}

/// The component ids a component refers to as children: values whose
/// schema is `Child`, `ComponentId` or `ChildList` in common_types.json.
fn child_refs(r: &Renderer, kind_name: &str, catalog_id: &str, component: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    match r.catalog(catalog_id).and_then(|c| c.component(kind_name).map(|s| (c, s))) {
        Some((catalog, schema)) => {
            if let Some(m) = component.as_object() {
                for (key, value) in m {
                    if let Some(sub) = prop_schema(catalog, schema, key, 0) {
                        refs_in(catalog, sub, value, key, &mut out, 0);
                    }
                }
            }
        }
        None => {
            // Unknown to the catalog: the Basic Catalog's conventions.
            if let Some(c) = component["child"].as_str() {
                out.push((String::from(c), String::from("child")));
            }
            refs_in_child_list(&component["children"], "children", &mut out);
        }
    }
    out
}

fn prop_schema<'a>(catalog: &'a Catalog, schema: &'a Value, key: &str, depth: u32) -> Option<&'a Value> {
    if depth > 8 {
        return None;
    }
    if let Some(s) = schema.get("properties").and_then(|p| p.get(key)) {
        return Some(s);
    }
    for branch in schema.get("allOf").and_then(Value::as_array).into_iter().flatten() {
        let branch = follow(catalog, branch).unwrap_or(branch);
        if let Some(s) = prop_schema(catalog, branch, key, depth + 1) {
            return Some(s);
        }
    }
    None
}

fn follow<'a>(catalog: &'a Catalog, schema: &'a Value) -> Option<&'a Value> {
    let r = schema.get("$ref")?.as_str()?;
    let (file, pointer) = r.split_once('#')?;
    match file {
        "common_types.json" => common_types().pointer(pointer),
        "" | "catalog.json" => catalog.doc.pointer(pointer),
        _ => None,
    }
}

fn refs_in(catalog: &Catalog, schema: &Value, value: &Value, field: &str, out: &mut Vec<(String, String)>, depth: u32) {
    if depth > 16 {
        return;
    }
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        if r.ends_with("/Child") || r.ends_with("/ComponentId") {
            if let Some(id) = value.as_str() {
                out.push((String::from(id), String::from(field)));
            }
            return;
        }
        if r.ends_with("/ChildList") {
            refs_in_child_list(value, field, out);
            return;
        }
        if let Some(target) = follow(catalog, schema) {
            refs_in(catalog, target, value, field, out, depth + 1);
        }
    }
    if let (Some(items), Value::Array(values)) = (schema.get("items"), value) {
        for (i, v) in values.iter().enumerate() {
            refs_in(catalog, items, v, &format!("{field}[{i}]"), out, depth + 1);
        }
    }
    if let (Some(props), Value::Object(m)) = (schema.get("properties").and_then(Value::as_object), value) {
        for (k, v) in m {
            if let Some(s) = props.get(k) {
                refs_in(catalog, s, v, &format!("{field}.{k}"), out, depth + 1);
            }
        }
    }
}

fn refs_in_child_list(value: &Value, field: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::Array(ids) => {
            for (i, id) in ids.iter().enumerate() {
                if let Some(id) = id.as_str() {
                    out.push((String::from(id), format!("{field}[{i}]")));
                }
            }
        }
        Value::Object(t) => {
            if let Some(id) = t.get("componentId").and_then(Value::as_str) {
                out.push((String::from(id), format!("{field}.componentId")));
            }
        }
        _ => {}
    }
}

/// `allowedParents` / `allowedChildren` from the catalog (A2UI 1.0
/// "Composition validation rules"). The surface is the root's parent.
fn check_composition(r: &Renderer, components: &BTreeMap<String, (String, String, Value)>, edges: &BTreeMap<&str, Vec<(String, String)>>) -> Result<(), Fail> {
    let schema_of = |id: &str| components.get(id).and_then(|(k, c, _)| r.catalog(c).and_then(|cat| cat.component(k)));
    let names = |v: Option<&Value>| -> Option<Vec<String>> { v?.as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()) };
    for (parent, refs) in edges {
        let parent_kind = &components[*parent].0;
        let allowed_children = names(schema_of(parent).and_then(|s| s.get("allowedChildren")));
        for (child, field) in refs {
            let Some((child_kind, _, _)) = components.get(child) else { continue };
            if let Some(allowed) = &allowed_children {
                if !allowed.contains(child_kind) {
                    return Err(Fail::validation(format!(
                        "UNALLOWED_CHILD: Component '{parent}' ({parent_kind}) cannot contain '{child}' ({child_kind}) in field '{field}'. Allowed children: {allowed:?}."
                    )));
                }
            }
            if let Some(allowed) = names(schema_of(child).and_then(|s| s.get("allowedParents"))) {
                if !allowed.contains(parent_kind) {
                    return Err(Fail::validation(format!(
                        "UNALLOWED_PARENT: Component '{child}' ({child_kind}) cannot be placed under parent '{parent}' ({parent_kind}). Allowed parents: {allowed:?}."
                    )));
                }
            }
        }
    }
    if let Some((kind_name, _, _)) = components.get("root") {
        if let Some(allowed) = names(schema_of("root").and_then(|s| s.get("allowedParents"))) {
            if !allowed.iter().any(|p| p == "Surface") {
                return Err(Fail::validation(format!(
                    "UNALLOWED_PARENT: Component 'root' ({kind_name}) cannot be placed under parent 'Surface'. Allowed parents: {allowed:?}."
                )));
            }
        }
    }
    Ok(())
}

/// Root, references, cycles and reachability, as the reference SDKs'
/// `validate_component_integrity` and `analyze_topology`.
fn check_graph(components: &BTreeMap<String, (String, String, Value)>, edges: &BTreeMap<&str, Vec<(String, String)>>, rules: Validation) -> Result<(), Fail> {
    const ROOT: &str = "root";
    if !rules.allow_missing_root && !components.contains_key(ROOT) {
        return Err(Fail::integrity(String::from("Missing root component: No component has id='root'")));
    }
    for (id, refs) in edges {
        for (child, field) in refs {
            if child == id {
                return Err(Fail::recursion(format!("Self-reference detected: Component '{id}' references itself in field '{field}'")));
            }
            if !rules.allow_dangling && !components.contains_key(child) {
                return Err(Fail::integrity(format!(
                    "Dangling reference: Component '{id}' references non-existent component '{child}' in field '{field}'"
                )));
            }
        }
    }
    // Depth-first search for cycles, from the root or from every component.
    let mut visited = BTreeSet::new();
    let mut stack = BTreeSet::new();
    fn dfs<'a>(
        node: &'a str,
        depth: usize,
        edges: &'a BTreeMap<&'a str, Vec<(String, String)>>,
        visited: &mut BTreeSet<&'a str>,
        stack: &mut BTreeSet<&'a str>,
    ) -> Result<(), Fail> {
        if depth > MAX_DEPTH {
            return Err(Fail::recursion(format!("Global recursion limit exceeded: logical depth > {MAX_DEPTH}")));
        }
        visited.insert(node);
        stack.insert(node);
        for (next, _) in edges.get(node).into_iter().flatten() {
            let Some((&next, _)) = edges.get_key_value(next.as_str()) else {
                continue;
            };
            if stack.contains(next) {
                return Err(Fail::recursion(format!("Circular reference detected involving component '{next}'")));
            }
            if !visited.contains(next) {
                dfs(next, depth + 1, edges, visited, stack)?;
            }
        }
        stack.remove(node);
        Ok(())
    }
    if rules.allow_missing_root {
        for id in edges.keys() {
            if !visited.contains(id) {
                dfs(id, 0, edges, &mut visited, &mut stack)?;
            }
        }
    } else {
        if edges.contains_key(ROOT) {
            dfs(ROOT, 0, edges, &mut visited, &mut stack)?;
        }
        if !rules.allow_orphans {
            if let Some(orphan) = edges.keys().find(|id| !visited.contains(*id)) {
                return Err(Fail::integrity(format!("Component '{orphan}' is not reachable from '{ROOT}'")));
            }
        }
    }
    Ok(())
}

/// Write `value` at JSON Pointer `path`; `null` deletes the key there.
fn set_path(root: &mut Value, path: &str, value: Value) -> Result<(), Fail> {
    if path == "/" || path.is_empty() {
        *root = if value.is_null() { json!({}) } else { value };
        return Ok(());
    }
    let parts: Vec<String> = path
        .trim_start_matches('/')
        .split('/')
        .map(|p| p.replace("~1", "/").replace("~0", "~"))
        .collect();
    let mut node = root;
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        if let Value::Array(items) = node {
            // RFC 6901 §4: array indices are decimal without leading zeros; "-" appends.
            let index = if part == "-" {
                items.len()
            } else if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) && (part == "0" || !part.starts_with('0')) {
                part.parse::<usize>().map_err(|_| Fail::data(format!("Cannot set path '{path}': index '{part}' is out of range")))?
            } else {
                return Err(Fail::data(format!("Cannot set path '{path}': non-numeric segment '{part}' on an array")));
            };
            if index > items.len() {
                return Err(Fail::data(format!("Cannot set path '{path}': index {index} is out of range")));
            }
            if last {
                // Null clears the element but keeps the array's shape.
                if index == items.len() {
                    items.push(value);
                } else {
                    items[index] = value;
                }
                return Ok(());
            }
            if index == items.len() {
                if value.is_null() {
                    return Ok(());
                }
                items.push(json!({}));
            }
            node = &mut items[index];
            continue;
        }
        match node {
            Value::Object(_) => {}
            Value::Null => {
                if value.is_null() {
                    return Ok(());
                }
                *node = json!({});
            }
            other => {
                return Err(Fail::data(format!("Cannot set path '{path}': '{part}' is inside a {}", kind(other))));
            }
        }
        let map = node.as_object_mut().unwrap();
        if last {
            if value.is_null() {
                map.remove(part.as_str());
            } else {
                map.insert(part.to_string(), value);
            }
            return Ok(());
        }
        if value.is_null() && !map.contains_key(part.as_str()) {
            return Ok(());
        }
        node = map.entry(part.to_string()).or_insert(json!({}));
    }
    Ok(())
}
