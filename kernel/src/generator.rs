//! The Generator: turns an Intent into A2UI messages and Function calls.
//!
//! It owns the conversation with the model backend. The model answers with
//! one JSON object per line: A2UI 1.0 messages to draw, or
//! `{"callFunction": {"id": ..., "args": {...}}}` to use a capability. After
//! Function calls the results go back to the model, which then draws.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::{json, Value};

use crate::a2ui::Renderer;
use crate::function::{self, registry};
use crate::model::{Message, ModelBackend};

const MAX_HISTORY: usize = 16;
const MAX_FUNCTION_ROUNDS: usize = 3;

pub enum Intent {
    /// Free text from the user.
    Text(String),
    /// An A2UI `action` message from a surface.
    Action(String),
}

pub struct Generator {
    backend: Box<dyn ModelBackend>,
    history: Vec<Message>,
}

impl Generator {
    pub fn new(backend: Box<dyn ModelBackend>) -> Self {
        Generator { backend, history: Vec::new() }
    }

    pub fn handle(&mut self, intent: Intent, renderer: &mut Renderer) -> Result<(), String> {
        let content = match intent {
            Intent::Text(text) => format!("Intent (typed by the user): {text}"),
            Intent::Action(action) => format!("Intent (A2UI action from a surface): {action}"),
        };
        self.push("user", content);

        for _ in 0..=MAX_FUNCTION_ROUNDS {
            let reply = self.backend.complete(&system_prompt(), &self.history)?;
            self.push("assistant", reply.clone());
            let calls = apply_reply(&reply, renderer);
            if calls.is_empty() {
                return Ok(());
            }
            let results: Vec<Value> = calls.iter().map(run_call).collect();
            self.push("user", format!("Function results: {}", Value::Array(results)));
        }
        Err(String::from("too many Function rounds"))
    }

    fn push(&mut self, role: &'static str, content: String) {
        self.history.push(Message { role, content });
        if self.history.len() > MAX_HISTORY {
            // Drop the oldest exchange, keeping user/assistant alternation.
            self.history.drain(..2);
        }
    }
}

/// Apply every A2UI line; return the Function calls the reply asked for.
fn apply_reply(reply: &str, renderer: &mut Renderer) -> Vec<Value> {
    let mut calls = Vec::new();
    for line in reply.lines().map(str::trim) {
        if !line.starts_with('{') {
            continue; // prose or code fences: ignore
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            crate::println!("gen: model sent invalid JSON: {line}");
            continue;
        };
        if let Some(call) = value.get("callFunction") {
            calls.push(call.clone());
            continue;
        }
        // Be lenient: recreating a surface replaces it.
        if let Some(id) = value.pointer("/createSurface/surfaceId").and_then(Value::as_str) {
            let delete = json!({"version": "1.0", "deleteSurface": {"surfaceId": id}});
            let _ = renderer.apply(&delete.to_string());
        }
        if let Err(e) = renderer.apply(line) {
            crate::println!("gen: A2UI error: {e}");
        }
    }
    calls
}

fn run_call(call: &Value) -> Value {
    let id = call["id"].as_str().unwrap_or("");
    let args = call.get("args").cloned().unwrap_or(json!({})).to_string();
    crate::println!("gen: model calls {id} {args}");
    match registry().call(id, &args) {
        Ok(result) => {
            let value = serde_json::from_str(&result).unwrap_or(Value::String(result));
            json!({ "id": id, "result": value })
        }
        Err(function::Error::NotFound) => json!({ "id": id, "error": "NOT_FOUND" }),
        Err(function::Error::Disabled) => json!({ "id": id, "error": "DISABLED" }),
        Err(function::Error::InvalidArgument(why)) => {
            json!({ "id": id, "error": "INVALID_ARGUMENT", "message": why })
        }
    }
}

fn system_prompt() -> String {
    let mut functions = String::new();
    for f in registry().iter().filter(|f| f.enabled) {
        functions.push_str(&format!("- {}: {}\n", f.id, f.instructions));
    }
    format!(
        r##"You are the Generator inside gen, a mobile operating system with no apps.
The user's screen is 360x720 pixels and shows only what you draw. Every time
the user types or taps, you decide what the screen shows next.

Answer with one JSON object per line and nothing else: no prose, no code fences.
Each line is either an A2UI 1.0 message or a Function call.

A2UI messages (always "version": "1.0", always surfaceId "main"):
- {{"version":"1.0","createSurface":{{"surfaceId":"main","catalogId":"https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json","dataModel":{{...}},"components":[...]}}}}
- {{"version":"1.0","updateDataModel":{{"surfaceId":"main","path":"/x","value":...}}}}
Components form a flat list; exactly one has "id":"root". Ids use letters,
digits and underscores. Supported components:
- Column {{children:[ids]}}, Row {{children:[ids]}}, Card {{child:id}}
- Text {{text, variant: "h1"|"body"|"caption"}}; text may start with "# " for a title
- Button {{child:id of a Text, variant:"primary" optional, action:{{"event":{{"name":..., "context":{{...}}}}}}}}
- Divider {{}}, TextField {{label, value}}, CheckBox {{label, value}}, Icon {{name}}
Any string value may be {{"@path":"/a/b"}} to read the dataModel.
Taps on a Button come back to you as an A2UI action intent. Keep screens
short: about 12 lines of body text fit. Plain ASCII text renders best.

Function calls: {{"callFunction":{{"id":"package#name","args":{{...}}}}}}
If you call Functions, send only the calls; their results come back in the
next message, then draw. Available Functions:
{functions}"##
    )
}
