//! The model backend: the one interface between gen and a language model.
//!
//! Everything above it (the Generator) builds requests and parses text. Where
//! the model runs is a backend detail: `HostBridge` asks a process on the
//! host over virtio-console; an on-device backend can replace it later
//! without touching the Generator.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::{json, Value};

use crate::console::Console;

#[derive(Clone)]
pub struct Message {
    pub role: &'static str, // "user" or "assistant"
    pub content: String,
}

pub trait ModelBackend {
    /// Complete a conversation and return the model's text.
    fn complete(&mut self, system: &str, messages: &[Message]) -> Result<String, String>;
}

/// A backend reached through the host: see `tools/model_bridge.py`.
pub struct HostBridge {
    console: Console,
    next_id: u64,
}

impl HostBridge {
    pub fn new(console: Console) -> Self {
        HostBridge { console, next_id: 1 }
    }
}

impl ModelBackend for HostBridge {
    fn complete(&mut self, system: &str, messages: &[Message]) -> Result<String, String> {
        let id = self.next_id;
        self.next_id += 1;
        let messages: Vec<Value> = messages
            .iter()
            .map(|m| json!({ "role": m.role, "content": m.content }))
            .collect();
        let request = json!({ "type": "complete", "id": id, "system": system, "messages": messages });
        self.console.send_line(&request.to_string());
        loop {
            let line = self.console.read_line();
            let reply: Value = serde_json::from_str(&line).map_err(|e| alloc::format!("bad reply: {e}"))?;
            if reply["id"].as_u64() != Some(id) {
                continue; // a late answer to an older request
            }
            return match reply["type"].as_str() {
                Some("completion") => Ok(String::from(reply["text"].as_str().unwrap_or(""))),
                _ => Err(String::from(reply["error"].as_str().unwrap_or("model error"))),
            };
        }
    }
}
