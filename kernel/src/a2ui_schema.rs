//! A small JSON Schema checker for A2UI catalogs.
//!
//! A2UI catalogs describe components and functions with JSON Schema (draft
//! 2020-12) that refers to `common_types.json`. This covers the keywords
//! those schemas use: `$ref`, `allOf`, `anyOf`, `oneOf`, `not`, `type`,
//! `const`, `enum`, `properties`, `required`, `additionalProperties`,
//! `unevaluatedProperties`, `patternProperties`, `items`, `minItems`,
//! `minimum` and `maximum`.
//!
//! Differences from a full validator, chosen to keep the kernel small:
//! - `oneOf` passes when at least one branch passes (A2UI's dynamic values
//!   overlap only where both branches mean the same value).
//! - `pattern` and `patternProperties` know only the patterns A2UI uses: the
//!   UAX #31 identifier pattern and `^@([^@]|$)`; others always match.
//! - A function call (`{"@call": ...}`) matches any schema here. Calls are
//!   checked on their own, against the catalog they name (see
//!   `a2ui_process`).
//! - `unevaluatedProperties: false` allows the properties named by the
//!   schema and by its `allOf` branches, not by `oneOf`/`anyOf` branches.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use serde_json::{Map, Value};

/// Where a schema lives, so that its `#/...` references resolve.
#[derive(Clone, Copy)]
pub enum Doc<'a> {
    Catalog(&'a Value),
    Common,
}

pub fn common_types() -> &'static Value {
    static mut COMMON: Option<Value> = None;
    // SAFETY: single core; initialised once, never moved.
    unsafe {
        let slot = &mut *(&raw mut COMMON);
        slot.get_or_insert_with(|| {
            serde_json::from_str(include_str!("../spec/a2ui/common_types_v1.json")).unwrap_or(Value::Null)
        })
    }
}

/// UAX #31 identifier, approximated with Unicode alphabetic and numeric
/// classes: a letter or `_`, then letters, digits or `_`.
pub fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric() || c == '_')
}

pub struct Checker<'a> {
    pub catalog: &'a Value,
}

impl<'a> Checker<'a> {
    /// Check `value` against `schema`; on failure return a message that
    /// starts with the JSON Pointer of the offending value.
    pub fn check(&self, schema: &'a Value, doc: Doc<'a>, value: &Value, path: &str) -> Result<(), String> {
        self.check_depth(schema, doc, value, path, 0)
    }

    fn resolve(&self, reference: &str, doc: Doc<'a>) -> Option<(&'a Value, Doc<'a>)> {
        let (file, pointer) = reference.split_once('#').unwrap_or((reference, ""));
        let target = match file {
            "" => doc,
            "common_types.json" => Doc::Common,
            "catalog.json" => Doc::Catalog(self.catalog),
            _ => return None,
        };
        let root = match target {
            Doc::Catalog(c) => c,
            Doc::Common => common_types(),
        };
        // A catalog may refer to common types as its own `#/$defs/...`, as
        // the reference SDKs bundle them into each catalog.
        root.pointer(pointer).map(|s| (s, target)).or_else(|| match target {
            Doc::Catalog(_) => common_types().pointer(pointer).map(|s| (s, Doc::Common)),
            Doc::Common => None,
        })
    }

    fn check_depth(&self, schema: &'a Value, doc: Doc<'a>, value: &Value, path: &str, depth: u32) -> Result<(), String> {
        if depth > 64 {
            return Err(format!("{path}: schema nests too deeply"));
        }
        let Some(s) = schema.as_object() else {
            return if schema == &Value::Bool(false) { Err(format!("{path}: no value is allowed here")) } else { Ok(()) };
        };
        if value.get("@call").is_some() {
            return Ok(());
        }
        let next = |sch: &'a Value, d: Doc<'a>, v: &Value, p: &str| self.check_depth(sch, d, v, p, depth + 1);

        if let Some(r) = s.get("$ref").and_then(Value::as_str) {
            let (target, d) = self.resolve(r, doc).ok_or_else(|| format!("{path}: unknown schema {r}"))?;
            next(target, d, value, path)?;
        }
        if let Some(all) = s.get("allOf").and_then(Value::as_array) {
            for branch in all {
                next(branch, doc, value, path)?;
            }
        }
        for key in ["anyOf", "oneOf"] {
            if let Some(any) = s.get(key).and_then(Value::as_array) {
                let mut first_error = None;
                let mut ok = false;
                for branch in any {
                    match next(branch, doc, value, path) {
                        Ok(()) => {
                            ok = true;
                            break;
                        }
                        Err(e) => {
                            first_error.get_or_insert(e);
                        }
                    }
                }
                if !ok {
                    return Err(first_error.unwrap_or_else(|| format!("{path}: matches no allowed form")));
                }
            }
        }
        if let Some(not) = s.get("not") {
            if next(not, doc, value, path).is_ok() {
                return Err(format!("{path}: has a form that is not allowed"));
            }
        }
        if let Some(t) = s.get("type") {
            let ok = match t {
                Value::String(t) => type_matches(t, value),
                Value::Array(ts) => ts.iter().filter_map(Value::as_str).any(|t| type_matches(t, value)),
                _ => true,
            };
            if !ok {
                return Err(format!("{path}: expected {t}, got {}", kind(value)));
            }
        }
        if let Some(c) = s.get("const") {
            if c != value {
                return Err(format!("{path}: must be {c}"));
            }
        }
        if let Some(e) = s.get("enum").and_then(Value::as_array) {
            if !e.contains(value) {
                return Err(format!("{path}: {value} is not one of {}", Value::Array(e.clone())));
            }
        }
        if let (Some(min), Some(n)) = (s.get("minimum").and_then(Value::as_f64), value.as_f64()) {
            if n < min {
                return Err(format!("{path}: {n} is below {min}"));
            }
        }
        if let (Some(max), Some(n)) = (s.get("maximum").and_then(Value::as_f64), value.as_f64()) {
            if n > max {
                return Err(format!("{path}: {n} is above {max}"));
            }
        }
        if let Some(pattern) = s.get("pattern").and_then(Value::as_str) {
            if let Some(text) = value.as_str() {
                if !pattern_matches(pattern, text) {
                    return Err(format!("{path}: {text:?} does not match {pattern}"));
                }
            }
        }
        if let Value::Array(items) = value {
            if let Some(min) = s.get("minItems").and_then(Value::as_u64) {
                if (items.len() as u64) < min {
                    return Err(format!("{path}: needs at least {min} items"));
                }
            }
            if let Some(item_schema) = s.get("items") {
                for (i, item) in items.iter().enumerate() {
                    next(item_schema, doc, item, &format!("{path}/{i}"))?;
                }
            }
        }
        if let Value::Object(map) = value {
            self.check_object(s, doc, map, path, depth)?;
        }
        Ok(())
    }

    fn check_object(&self, s: &'a Map<String, Value>, doc: Doc<'a>, map: &Map<String, Value>, path: &str, depth: u32) -> Result<(), String> {
        if let Some(required) = s.get("required").and_then(Value::as_array) {
            for key in required.iter().filter_map(Value::as_str) {
                if !map.contains_key(key) {
                    return Err(format!("{path}/{key}: is required"));
                }
            }
        }
        let props = s.get("properties").and_then(Value::as_object);
        if let Some(props) = props {
            for (key, sub) in props {
                if let Some(v) = map.get(key) {
                    self.check_depth(sub, doc, v, &format!("{path}/{key}"), depth + 1)?;
                }
            }
        }
        let patterns = s.get("patternProperties").and_then(Value::as_object);
        if let Some(patterns) = patterns {
            for (key, v) in map {
                for (pattern, sub) in patterns {
                    if pattern_matches(pattern, key) {
                        self.check_depth(sub, doc, v, &format!("{path}/{key}"), depth + 1)?;
                    }
                }
            }
        }
        if let Some(names) = s.get("propertyNames") {
            for key in map.keys() {
                self.check_depth(names, doc, &Value::String(key.clone()), &format!("{path}/{key}"), depth + 1)?;
            }
        }
        let extra = s.get("additionalProperties").or_else(|| s.get("unevaluatedProperties"));
        if let Some(extra) = extra {
            let mut known: Vec<&str> = props.map(|p| p.keys().map(String::as_str).collect()).unwrap_or_default();
            if s.contains_key("unevaluatedProperties") {
                self.collect_allof_props(s, doc, &mut known, 0);
            }
            for (key, v) in map {
                let named = known.contains(&key.as_str());
                let patterned = patterns.is_some_and(|p| p.keys().any(|pat| pattern_matches(pat, key)));
                if named || patterned {
                    continue;
                }
                if extra == &Value::Bool(false) {
                    return Err(format!("{path}/{key}: is not an allowed property"));
                }
                self.check_depth(extra, doc, v, &format!("{path}/{key}"), depth + 1)?;
            }
        }
        Ok(())
    }

    /// Property names declared through `allOf` (and `$ref`s inside it).
    fn collect_allof_props(&self, s: &'a Map<String, Value>, doc: Doc<'a>, out: &mut Vec<&'a str>, depth: u32) {
        if depth > 16 {
            return;
        }
        let visit = |schema: &'a Value, d: Doc<'a>, out: &mut Vec<&'a str>| {
            if let Some(m) = schema.as_object() {
                if let Some(p) = m.get("properties").and_then(Value::as_object) {
                    out.extend(p.keys().map(String::as_str));
                }
                self.collect_allof_props(m, d, out, depth + 1);
            }
        };
        if let Some(r) = s.get("$ref").and_then(Value::as_str) {
            if let Some((target, d)) = self.resolve(r, doc) {
                visit(target, d, out);
            }
        }
        if let Some(all) = s.get("allOf").and_then(Value::as_array) {
            for branch in all {
                visit(branch, doc, out);
            }
        }
    }
}

fn type_matches(t: &str, v: &Value) -> bool {
    match t {
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f == (f as i64) as f64),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "null" => v.is_null(),
        _ => true,
    }
}

pub fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn pattern_matches(pattern: &str, text: &str) -> bool {
    match pattern {
        "^[\\p{XID_Start}_][\\p{XID_Continue}]*$" => is_identifier(text),
        "^@([^@]|$)" => text.starts_with('@') && !text[1..].starts_with('@'),
        _ => true,
    }
}
