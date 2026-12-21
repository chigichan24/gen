//! The Store: what gen has generated, kept on disk across reboots.
//!
//! Layout on the virtio-blk disk:
//!   sector 0   header: b"GENSTORE", version (u32 LE), payload length (u32 LE)
//!   sector 1.. payload: one JSON document
//!
//! The document holds every generated Cell (code, grants, instructions and
//! usage), the surface on screen with its data model, what the user allows
//! each package (kernel/src/permission.rs), and the Generator's
//! recent conversation. Device Functions
//! are not stored: they ship with the core. Cells that go unused are
//! evicted; a later call brings them back through a function fault.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::{json, Value};

use crate::a2ui::Renderer;
use crate::blk::{Disk, SECTOR};
use crate::function::{Function, Implementation, Registry, Type};
use crate::model::Message;

const MAGIC: &[u8; 8] = b"GENSTORE";
const VERSION: u32 = 1;
/// Generated Cells kept at most; the least recently used go first.
pub const MAX_CELLS: usize = 32;

pub struct Store {
    disk: Disk,
}

/// What a previous boot left behind.
pub struct Saved {
    pub cells: usize,
    pub surface: Option<String>,
    /// The Generator's conversation, so the model remembers what it drew.
    pub history: Vec<Message>,
}

impl Store {
    pub fn open() -> Option<Store> {
        Disk::init().map(|disk| Store { disk })
    }

    pub fn capacity(&self) -> u64 {
        self.disk.sectors * SECTOR as u64
    }

    /// Read the document and register its Cells. An empty or foreign disk
    /// reads as nothing saved.
    pub fn load(&mut self, registry: &mut Registry) -> Result<Option<Saved>, String> {
        let header = self.disk.read(0, 1)?;
        if &header[0..8] != MAGIC {
            return Ok(None);
        }
        let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
        if version != VERSION {
            return Err(format!("store version {version} is not supported"));
        }
        let len = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize;
        let payload = self.disk.read(1, len.div_ceil(SECTOR))?;
        let doc: Value = serde_json::from_slice(&payload[..len]).map_err(|e| e.to_string())?;

        registry.clock = registry.clock.max(doc["clock"].as_u64().unwrap_or(0));
        let mut cells = 0;
        for f in doc["cells"].as_array().into_iter().flatten() {
            let (Some(id), Some(code)) = (f["id"].as_str(), f["code"].as_str().and_then(from_hex)) else {
                continue;
            };
            let strings = |key: &str| -> Vec<String> {
                f[key].as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default()
            };
            let implementation = if f.get("params").is_some() {
                Implementation::ProvedCell {
                    code,
                    params: strings("params"),
                    spec: f.get("spec").filter(|s| !s.is_null()).map(Value::to_string).unwrap_or_default(),
                }
            } else {
                Implementation::Cell { code, grants: strings("grants") }
            };
            registry.register(Function {
                id: String::from(id),
                instructions: String::from(f["instructions"].as_str().unwrap_or("")),
                params: Vec::new(),
                returns: Type::Object,
                enabled: true,
                implementation,
                uses: f["uses"].as_u64().unwrap_or(0),
                last_used: f["lastUsed"].as_u64().unwrap_or(0),
                provenance: provenance_from(f),
            });
            cells += 1;
        }
        let packages = |key: &str| -> Vec<String> {
            doc["permissions"][key].as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default()
        };
        registry.permissions = crate::permission::Policy::restore(packages("allowed"), packages("denied"));
        let sources = crate::registry::settings();
        sources.mode = match doc["registry"]["mode"].as_str() {
            Some("off") => crate::registry::Mode::Off,
            _ => crate::registry::Mode::Ask,
        };
        sources.trusted = doc["registry"]["trusted"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
            .unwrap_or_default();
        let surface = doc.get("surface").filter(|s| !s.is_null()).map(Value::to_string);
        let history = doc["history"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let role = match m["role"].as_str()? {
                    "user" => "user",
                    "assistant" => "assistant",
                    _ => return None,
                };
                Some(Message { role, content: String::from(m["content"].as_str()?) })
            })
            .collect();
        Ok(Some(Saved { cells, surface, history }))
    }

    /// Evict unused Cells, then write the Cells and the top surface.
    pub fn save(
        &mut self,
        registry: &mut Registry,
        renderer: &Renderer,
        history: &[Message],
    ) -> Result<(), String> {
        for id in registry.evict(MAX_CELLS) {
            crate::println!("gen: store: evicted {id}, unused for longest");
        }
        let cells: Vec<Value> = registry
            .iter()
            .filter_map(|f| match &f.implementation {
                Implementation::Cell { code, grants } => Some(json!({
                    "id": f.id,
                    "instructions": f.instructions,
                    "grants": grants,
                    "code": to_hex(code),
                    "uses": f.uses,
                    "lastUsed": f.last_used,
                    "provenance": provenance_to(f),
                })),
                Implementation::ProvedCell { code, params, spec } => Some(json!({
                    "id": f.id,
                    "instructions": f.instructions,
                    "params": params,
                    "spec": serde_json::from_str::<Value>(spec).unwrap_or(Value::Null),
                    "code": to_hex(code),
                    "uses": f.uses,
                    "lastUsed": f.last_used,
                    "provenance": provenance_to(f),
                })),
                // Re-listed from the provider on every boot.
                Implementation::Device(_) | Implementation::External { .. } => None,
            })
            .collect();
        let doc = json!({
            "clock": registry.clock,
            "cells": cells,
            "surface": renderer.export(),
            // The user's standing decisions; "only this time" is not kept.
            "permissions": {
                "allowed": registry.permissions.with(crate::permission::Entry::Allowed),
                "denied": registry.permissions.with(crate::permission::Entry::Denied),
            },
            // Registries (kernel/src/registry.rs): ask or off, and the
            // publishers the user trusts.
            "registry": {
                "mode": if crate::registry::settings().mode == crate::registry::Mode::Off { "off" } else { "ask" },
                "trusted": crate::registry::settings().trusted,
            },
            "history": history
                .iter()
                .map(|m| json!({"role": m.role, "content": m.content}))
                .collect::<Vec<_>>(),
        });
        let payload = doc.to_string();
        let mut header = [0u8; SECTOR];
        header[0..8].copy_from_slice(MAGIC);
        header[8..12].copy_from_slice(&VERSION.to_le_bytes());
        header[12..16].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        // Not crash-safe yet: a power cut mid-write can lose the Store.
        self.disk.write(1, payload.as_bytes())?;
        self.disk.write(0, &header)?;
        Ok(())
    }
}

fn provenance_to(f: &Function) -> Value {
    let p = &f.provenance;
    json!({
        "origin": p.origin.as_ref().map(|o| json!({"digest": o.digest, "publisher": o.publisher, "key": o.key})),
        "examples": p.examples.iter().map(crate::registry::Example::to_json).collect::<Vec<_>>(),
        "proof": p.proof.as_ref().map(|(program, proof)| json!({"program": program, "proof": proof})),
    })
}

fn provenance_from(f: &Value) -> crate::registry::Provenance {
    let p = &f["provenance"];
    let text = |v: &Value| String::from(v.as_str().unwrap_or(""));
    crate::registry::Provenance {
        origin: p.get("origin").filter(|o| o.is_object()).map(|o| crate::registry::Origin {
            digest: text(&o["digest"]),
            publisher: text(&o["publisher"]),
            key: text(&o["key"]),
        }),
        examples: p["examples"]
            .as_array()
            .map(|a| a.iter().filter_map(crate::registry::Example::from_json).collect())
            .unwrap_or_default(),
        proof: match (p["proof"]["program"].as_str(), p["proof"]["proof"].as_str()) {
            (Some(program), Some(proof)) => Some((String::from(program), String::from(proof))),
            _ => None,
        },
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(hex: &str) -> Option<Vec<u8>> {
    (0..hex.len())
        .step_by(2)
        .map(|i| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
        .collect()
}
