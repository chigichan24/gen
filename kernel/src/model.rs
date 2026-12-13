//! The model backend: the one interface between gen and a language model.
//!
//! Everything above it (the Generator) builds requests and parses text. Where
//! the model runs is a backend detail: `HostBridge` asks a process on the
//! host over virtio-console; an on-device backend can replace it later
//! without touching the Generator.
//!
//! The same host link also offers a `Toolchain` (an assembler for Cells).
//! It sits behind its own interface so it can move on-device separately.

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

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

pub trait Toolchain {
    /// Assemble position-independent AArch64 source into raw machine code.
    fn assemble(&mut self, source: &str) -> Result<Vec<u8>, String>;
}

/// Request/response over virtio-console, one JSON line each way.
pub struct HostLink {
    console: Console,
    next_id: u64,
}

impl HostLink {
    pub fn new(console: Console) -> Rc<RefCell<HostLink>> {
        Rc::new(RefCell::new(HostLink { console, next_id: 1 }))
    }

    pub fn request(&mut self, mut request: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        request["id"] = json!(id);
        self.console.send_line(&request.to_string());
        loop {
            let line = self.console.read_line();
            let reply: Value = serde_json::from_str(&line).map_err(|e| alloc::format!("bad reply: {e}"))?;
            if reply["id"].as_u64() != Some(id) {
                continue; // a late answer to an older request
            }
            if reply["type"] == "error" {
                return Err(String::from(reply["error"].as_str().unwrap_or("host error")));
            }
            return Ok(reply);
        }
    }
}

/// A model reached through the host: see `tools/model_bridge.py`.
pub struct HostBridge(pub Rc<RefCell<HostLink>>);

impl ModelBackend for HostBridge {
    fn complete(&mut self, system: &str, messages: &[Message]) -> Result<String, String> {
        let messages: Vec<Value> = messages
            .iter()
            .map(|m| json!({ "role": m.role, "content": m.content }))
            .collect();
        let reply = self
            .0
            .borrow_mut()
            .request(json!({ "type": "complete", "system": system, "messages": messages }))?;
        Ok(String::from(reply["text"].as_str().unwrap_or("")))
    }
}

/// The host's assembler.
pub struct HostToolchain(pub Rc<RefCell<HostLink>>);

impl Toolchain for HostToolchain {
    fn assemble(&mut self, source: &str) -> Result<Vec<u8>, String> {
        let reply = self.0.borrow_mut().request(json!({ "type": "assemble", "source": source }))?;
        let hex = reply["code"].as_str().ok_or("no code in reply")?;
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("zz"), 16).map_err(|_| String::from("bad hex")))
            .collect()
    }
}
