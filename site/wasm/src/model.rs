//! The model backend and toolchain interfaces from `kernel/src/model.rs`,
//! served by the page instead of the host bridge over virtio-console.

use alloc::string::String;
use alloc::vec::Vec;

use serde_json::{json, Value};

#[derive(Clone)]
pub struct Message {
    pub role: &'static str, // "user" or "assistant"
    pub content: String,
}

pub trait ModelBackend {
    fn complete(&mut self, system: &str, messages: &[Message]) -> Result<String, String>;
}

pub trait Toolchain {
    fn assemble(&mut self, source: &str) -> Result<Vec<u8>, String>;

    /// The spec of a Function that must be generated with a proof
    /// (docs/verification.md), or `None` for an ordinary Cell.
    fn spec(&mut self, _id: &str) -> Option<Spec> {
        None
    }

    fn has_registry(&self) -> bool {
        false
    }

    /// Bundles a Function registry offers for `id` (docs/registry.md). The
    /// demo has no registry.
    fn registry_find(&mut self, _id: &str) -> Vec<String> {
        Vec::new()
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

/// The page's model: the fake model, a recorded one, or the Claude API.
pub struct JsModel;

impl ModelBackend for JsModel {
    fn complete(&mut self, system: &str, messages: &[Message]) -> Result<String, String> {
        let messages: Vec<Value> = messages.iter().map(|m| json!({ "role": m.role, "content": m.content })).collect();
        crate::web::complete(system, &Value::Array(messages).to_string())
    }
}

/// The page's assembler. Returns hex machine code, as the host bridge does.
pub struct JsToolchain;

impl Toolchain for JsToolchain {
    fn assemble(&mut self, source: &str) -> Result<Vec<u8>, String> {
        let hex = crate::web::assemble(source)?;
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("zz"), 16).map_err(|_| String::from("bad hex")))
            .collect()
    }
}
