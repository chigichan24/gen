//! The model backend: the one interface between gen and a language model.
//!
//! Everything above it (the Generator) builds requests and parses text. Where
//! the model runs is a backend detail: `HostBridge` asks a process on the
//! host; `local_model::Local` runs a model on the device's own cores.
//!
//! The same host link also offers a `Toolchain` (an assembler for Cells).
//! It sits behind its own interface so it can move on-device separately.

use alloc::boxed::Box;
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

/// How a model describes a screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// A2UI messages and Function calls as JSON.
    A2ui,
    /// Short Markdown that gen turns into A2UI (kernel/src/sketch.rs), for
    /// small models.
    Sketch,
}

pub trait ModelBackend {
    /// Complete a conversation and return the model's text.
    fn complete(&mut self, system: &str, messages: &[Message]) -> Result<String, String>;

    /// The language of screens this model is asked to write.
    fn dialect(&mut self) -> Dialect {
        Dialect::A2ui
    }

    /// Do a little of the work that is best done before the next request;
    /// is there more?
    fn idle(&mut self) -> bool {
        false
    }

    /// Complete the conversation that decides the next screen. `partial`
    /// sees the reply as it grows, if the backend can tell.
    fn screen(&mut self, system: &str, messages: &[Message], _partial: &mut dyn FnMut(&str)) -> Result<String, String> {
        self.complete(system, messages)
    }

    /// Can this model write down speech now? The other three work only
    /// then, in this order, once per utterance.
    fn can_hear(&mut self) -> bool {
        false
    }

    /// An utterance begins.
    fn listen(&mut self) -> Result<(), String> {
        Err(String::from("this model cannot hear"))
    }

    /// The next piece of it, at 16 kHz; is there room for more?
    fn hear(&mut self, _samples: &[i16]) -> Result<bool, String> {
        self.listen().map(|()| false)
    }

    /// It is over: the words. `partial` sees them as they come.
    fn heard(&mut self, _partial: &mut dyn FnMut(&str)) -> Result<String, String> {
        self.listen().map(|()| String::new())
    }
}

pub trait Toolchain {
    /// Assemble position-independent AArch64 source into raw machine code.
    fn assemble(&mut self, source: &str) -> Result<Vec<u8>, String>;

    /// The spec of a Function that must be generated with a proof
    /// (docs/verification.md), or `None` for an ordinary Cell.
    fn spec(&mut self, _id: &str) -> Option<Spec> {
        None
    }

    /// Functions that have a spec, with a one-line description each, so the
    /// Generator can call them with the right arguments before they exist.
    fn specs(&mut self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Check a model's program and proof against `id`'s spec and compile
    /// the program. `args` are the arguments of the call being tested.
    /// `generated` is the spec object of a generated spec (JSON), or
    /// `None` for a spec kept with the system.
    fn prove(
        &mut self,
        _id: &str,
        _program: &str,
        _proof: &str,
        _args: &str,
        _generated: Option<&str>,
    ) -> Result<Proved, String> {
        Err(String::from("this toolchain has no proof checker"))
    }

    /// Does this toolchain bring a Function registry of its own? If not,
    /// gen asks the official one over its own network.
    fn has_registry(&self) -> bool {
        false
    }

    /// Bundles a Function registry offers for `id`, as JSON text, newest
    /// first (docs/registry.md). gen checks every byte itself; the
    /// toolchain only fetches them. Empty when there is no registry.
    fn registry_find(&mut self, _id: &str) -> Vec<String> {
        Vec::new()
    }

    /// The Cell language (Lean source) if this toolchain can check proofs.
    fn prover(&mut self) -> Option<String> {
        None
    }

    /// Check a generated spec (JSON): Lean must accept its examples and
    /// reject its wrong answers. Returns the spec as Lean source and the
    /// theorem an implementation must prove.
    fn check_spec(&mut self, _spec: &str) -> Result<(String, String), String> {
        Err(String::from("this toolchain has no proof checker"))
    }
}

/// No tools for making Cells on this device or beside it.
pub struct NoToolchain;

impl Toolchain for NoToolchain {
    fn assemble(&mut self, _source: &str) -> Result<Vec<u8>, String> {
        Err(String::from("no assembler is connected"))
    }
}

/// What the model must prove, in Lean.
pub struct Spec {
    /// The Lean source of the spec.
    pub spec: String,
    /// The Lean source of the Cell language (`Gen.Cell`).
    pub language: String,
    /// The theorem the proof must state, such as
    /// `theorem cell_correct : Gen.Specs.MoneySplit.spec cell`.
    pub theorem: String,
    /// For a generated spec, the spec object (JSON) the user confirmed.
    pub generated: Option<String>,
}

/// A program whose proof Lean accepted, compiled.
pub struct Proved {
    pub code: Vec<u8>,
    pub params: Vec<String>,
    /// Lean's result for the test arguments: the Cell must write exactly this.
    pub expected: String,
}

/// A byte pipe that carries lines: a virtio-console to the host, or the
/// console gen gives a guest (`guest::GuestLink`).
pub trait LineLink {
    fn send_line(&mut self, line: &str);
    /// The next complete line, if one has arrived.
    fn try_line(&mut self) -> Option<String>;
    /// Is the other end there? A link that can come and go (the debug
    /// bridge's model stream) says no while it is gone, and requests fail
    /// instead of waiting forever.
    fn connected(&self) -> bool {
        true
    }
    /// Nothing has arrived: let time pass until something might have.
    fn idle(&mut self) {
        // SAFETY: sleeps until the next interrupt.
        unsafe { core::arch::asm!("wfi") };
    }
}

impl LineLink for Console {
    fn send_line(&mut self, line: &str) {
        Console::send_line(self, line)
    }
    fn try_line(&mut self) -> Option<String> {
        Console::try_line(self)
    }
}

/// Request/response over a line link, one JSON line each way.
pub struct HostLink {
    console: Box<dyn LineLink>,
    next_id: u64,
    /// The last request sent, as sent: a terminal on the other end may echo
    /// it back.
    sent: String,
}

impl HostLink {
    pub fn new(console: Console) -> Rc<RefCell<HostLink>> {
        Self::over(Box::new(console))
    }

    pub fn over(console: Box<dyn LineLink>) -> Rc<RefCell<HostLink>> {
        Rc::new(RefCell::new(HostLink { console, next_id: 1, sent: String::new() }))
    }

    /// Is the other end there now?
    pub fn connected(&self) -> bool {
        self.console.connected()
    }

    pub fn request(&mut self, request: Value) -> Result<Value, String> {
        self.request_within(request, None)
    }

    /// Like `request`, but give up after `ticks` timer ticks without a
    /// reply (`timer::TICK_HZ` per second).
    pub fn request_within(&mut self, request: Value, ticks: Option<u64>) -> Result<Value, String> {
        if !self.console.connected() {
            return Err(String::from("no model connected"));
        }
        let id = self.send(request);
        let deadline = ticks.map(|t| crate::timer::ticks() + t);
        loop {
            if let Some(reply) = self.poll(id) {
                return reply;
            }
            if !self.console.connected() {
                return Err(String::from("the model link went away"));
            }
            if deadline.is_some_and(|d| crate::timer::ticks() >= d) {
                return Err(String::from("no reply in time"));
            }
            self.console.idle();
        }
    }

    /// Send a request without waiting; `poll` with the id it returns.
    pub fn send(&mut self, mut request: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        request["id"] = json!(id);
        self.sent = request.to_string();
        self.console.send_line(&self.sent);
        id
    }

    /// The reply to request `id`, if it has arrived. Lines that are not it
    /// (a terminal's echo of a request, a late answer to an older one) are
    /// dropped.
    pub fn poll(&mut self, id: u64) -> Option<Result<Value, String>> {
        while let Some(line) = self.console.try_line() {
            if line == self.sent {
                continue; // our own request, echoed
            }
            let reply: Value = match serde_json::from_str(&line) {
                Ok(reply) => reply,
                Err(e) => return Some(Err(alloc::format!("bad reply: {e}"))),
            };
            if reply["id"].as_u64() != Some(id) {
                continue;
            }
            if reply["type"] == "error" {
                return Some(Err(String::from(reply["error"].as_str().unwrap_or("host error"))));
            }
            return Some(Ok(reply));
        }
        None
    }
}

/// A model reached through the host: see `tools/model_bridge.py`.
pub struct HostBridge {
    link: Rc<RefCell<HostLink>>,
    /// Whether the model there can hear, once it was asked.
    hears: Option<bool>,
    /// The utterance so far; it goes to the host in one piece.
    speech: Vec<i16>,
}

/// The longest utterance the host is sent.
const MAX_SPEECH: usize = 30 * crate::speech::RATE as usize;

impl HostBridge {
    pub fn new(link: Rc<RefCell<HostLink>>) -> Self {
        HostBridge { link, hears: None, speech: Vec::new() }
    }
}

impl ModelBackend for HostBridge {
    fn complete(&mut self, system: &str, messages: &[Message]) -> Result<String, String> {
        let messages: Vec<Value> = messages
            .iter()
            .map(|m| json!({ "role": m.role, "content": m.content }))
            .collect();
        let reply = self
            .link
            .borrow_mut()
            .request(json!({ "type": "complete", "system": system, "messages": messages }))?;
        Ok(String::from(reply["text"].as_str().unwrap_or("")))
    }

    fn can_hear(&mut self) -> bool {
        let mut link = self.link.borrow_mut();
        if !link.connected() {
            // Another host may come.
            self.hears = None;
            return false;
        }
        *self.hears.get_or_insert_with(|| {
            let reply = link.request_within(json!({ "type": "hears" }), Some(2 * crate::timer::TICK_HZ));
            reply.is_ok_and(|r| r["hears"] == true)
        })
    }

    fn listen(&mut self) -> Result<(), String> {
        self.speech.clear();
        Ok(())
    }

    fn hear(&mut self, samples: &[i16]) -> Result<bool, String> {
        let room = MAX_SPEECH - self.speech.len();
        self.speech.extend_from_slice(&samples[..samples.len().min(room)]);
        Ok(self.speech.len() < MAX_SPEECH)
    }

    fn heard(&mut self, _partial: &mut dyn FnMut(&str)) -> Result<String, String> {
        let mut hex = String::with_capacity(self.speech.len() * 4);
        for byte in core::mem::take(&mut self.speech).iter().flat_map(|s| s.to_le_bytes()) {
            hex.extend([byte >> 4, byte & 15].map(|n| char::from_digit(n as u32, 16).unwrap_or('0')));
        }
        let reply = self
            .link
            .borrow_mut()
            .request(json!({ "type": "transcribe", "rate": crate::speech::RATE, "format": "s16le", "data": hex }))?;
        Ok(String::from(reply["text"].as_str().unwrap_or("")))
    }
}

/// The host's assembler.
pub struct HostToolchain(pub Rc<RefCell<HostLink>>);

impl Toolchain for HostToolchain {
    fn assemble(&mut self, source: &str) -> Result<Vec<u8>, String> {
        let reply = self.0.borrow_mut().request(json!({ "type": "assemble", "source": source }))?;
        from_hex(reply["code"].as_str().ok_or("no code in reply")?)
    }

    fn spec(&mut self, id: &str) -> Option<Spec> {
        let reply = self.0.borrow_mut().request(json!({ "type": "spec", "function": id })).ok()?;
        let spec = reply.get("spec").filter(|s| !s.is_null())?;
        let text = |key: &str| String::from(spec[key].as_str().unwrap_or(""));
        Some(Spec { spec: text("spec"), language: text("language"), theorem: text("theorem"), generated: None })
    }

    fn prover(&mut self) -> Option<String> {
        let reply = self.0.borrow_mut().request(json!({ "type": "prover" })).ok()?;
        reply["available"].as_bool().filter(|a| *a)?;
        reply["language"].as_str().map(String::from)
    }

    fn check_spec(&mut self, spec: &str) -> Result<(String, String), String> {
        let spec: Value = serde_json::from_str(spec).map_err(|e| e.to_string())?;
        let reply = self.0.borrow_mut().request(json!({ "type": "check_spec", "spec": spec }))?;
        let text = |key: &str| reply[key].as_str().map(String::from).ok_or_else(|| alloc::format!("no {key} in reply"));
        Ok((text("lean")?, text("theorem")?))
    }

    fn has_registry(&self) -> bool {
        self.0
            .borrow_mut()
            .request(json!({ "type": "registry" }))
            .is_ok_and(|r| r["available"].as_bool() == Some(true))
    }

    fn registry_find(&mut self, id: &str) -> Vec<String> {
        let Ok(reply) = self.0.borrow_mut().request(json!({ "type": "registry_find", "function": id })) else {
            return Vec::new();
        };
        reply["bundles"].as_array().into_iter().flatten().map(Value::to_string).collect()
    }

    fn specs(&mut self) -> Vec<(String, String)> {
        let Ok(reply) = self.0.borrow_mut().request(json!({ "type": "specs" })) else {
            return Vec::new();
        };
        reply["specs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| Some((String::from(s["id"].as_str()?), String::from(s["description"].as_str()?))))
            .collect()
    }

    fn prove(&mut self, id: &str, program: &str, proof: &str, args: &str, generated: Option<&str>) -> Result<Proved, String> {
        let mut request = json!({
            "type": "prove", "function": id, "program": program, "proof": proof, "args": args,
        });
        if let Some(spec) = generated {
            request["spec"] = serde_json::from_str(spec).map_err(|e| e.to_string())?;
        }
        let reply = self.0.borrow_mut().request(request)?;
        Ok(Proved {
            code: from_hex(reply["code"].as_str().ok_or("no code in reply")?)?,
            params: reply["params"]
                .as_array()
                .ok_or("no params in reply")?
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            expected: String::from(reply["expected"].as_str().ok_or("no expected result in reply")?),
        })
    }
}

fn from_hex(hex: &str) -> Result<Vec<u8>, String> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("zz"), 16).map_err(|_| String::from("bad hex")))
        .collect()
}
