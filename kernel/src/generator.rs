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
use crate::function::{self, registry, Function, Implementation, Type};
use crate::model::{Message, ModelBackend, Spec, Toolchain};

const MAX_HISTORY: usize = 16;
const MAX_FUNCTION_ROUNDS: usize = 3;
const MAX_CELL_ATTEMPTS: usize = 3;
/// Proofs usually need a few rounds of Lean's feedback.
const MAX_PROOF_ATTEMPTS: usize = 6;
pub const SCREEN_WIDTH: u32 = 360;
pub const SCREEN_HEIGHT: u32 = 720;

pub enum Intent {
    /// Free text from the user.
    Text(String),
    /// An A2UI `action` message from a surface.
    Action(String),
}

pub struct Generator {
    backend: Box<dyn ModelBackend>,
    toolchain: Box<dyn Toolchain>,
    history: Vec<Message>,
    /// Functions with a spec (id, description), asked for once.
    specs: Option<Vec<(String, String)>>,
}

impl Generator {
    pub fn new(backend: Box<dyn ModelBackend>, toolchain: Box<dyn Toolchain>) -> Self {
        Generator { backend, toolchain, history: Vec::new(), specs: None }
    }

    pub fn handle(&mut self, intent: Intent, renderer: &mut Renderer) -> Result<(), String> {
        let content = match intent {
            Intent::Text(text) => format!("Intent (typed by the user): {text}"),
            Intent::Action(action) => format!("Intent (A2UI action from a surface): {action}"),
        };
        self.push("user", content);

        let mut redrawn = false;
        if self.specs.is_none() {
            self.specs = Some(self.toolchain.specs());
        }
        for _ in 0..=MAX_FUNCTION_ROUNDS + 1 {
            let reply = self.backend.complete(&system_prompt(self.specs.as_deref().unwrap_or(&[])), &self.history)?;
            self.push("assistant", reply.clone());
            let calls = apply_reply(&reply, renderer);
            if calls.is_empty() {
                // A layout fault: the screen is taller than the display and
                // there is no scrolling. Give the model one chance to redraw.
                let height = renderer.content_height(SCREEN_WIDTH);
                if height <= SCREEN_HEIGHT || redrawn {
                    return Ok(());
                }
                crate::println!("gen: layout fault: screen is {height}px tall, asking for a shorter one");
                redrawn = true;
                self.push("user", format!(
                    "Layout feedback: that screen is {height}px tall but the display shows only {SCREEN_HEIGHT}px and cannot scroll, so the bottom is cut off. Send a new createSurface that fits: shorter text, fewer components, or split it across screens with Buttons."
                ));
                continue;
            }
            let results: Vec<Value> = calls.iter().map(|c| self.call(c)).collect();
            self.push("user", format!("Function results: {}", Value::Array(results)));
        }
        Err(String::from("too many Function rounds"))
    }

    /// The conversation so far, oldest first, for the Store.
    pub fn history(&self) -> &[Message] {
        &self.history
    }

    /// Continue a conversation saved before a reboot.
    pub fn restore(&mut self, history: Vec<Message>) {
        self.history = history;
        let excess = self.history.len().saturating_sub(MAX_HISTORY);
        self.history.drain(..excess);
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

fn call_result(id: &str, result: Result<String, function::Error>) -> Value {
    match result {
        Ok(result) => {
            let value = serde_json::from_str(&result).unwrap_or(Value::String(result));
            json!({ "id": id, "result": value })
        }
        Err(function::Error::NotFound) => json!({ "id": id, "error": "NOT_FOUND" }),
        Err(function::Error::Disabled) => json!({ "id": id, "error": "DISABLED" }),
        Err(function::Error::InvalidArgument(why)) => {
            json!({ "id": id, "error": "INVALID_ARGUMENT", "message": why })
        }
        Err(function::Error::Cell(why)) => json!({ "id": id, "error": "CELL_FAILED", "message": why }),
    }
}

impl Generator {
    /// Run one Function call. A call to a Function that does not exist is a
    /// function fault: generate a Cell for it, register it, and retry.
    fn call(&mut self, call: &Value) -> Value {
        let id = call["id"].as_str().unwrap_or("");
        let args = call.get("args").cloned().unwrap_or(json!({})).to_string();
        crate::println!("gen: model calls {id} {args}");
        let mut result = registry().call(id, &args);
        if matches!(result, Err(function::Error::NotFound)) && is_function_id(id) {
            crate::println!("gen: function fault: {id} does not exist, generating a Cell");
            match self.generate_cell(id, &args) {
                Ok(()) => result = registry().call(id, &args),
                Err(e) => crate::println!("gen: could not generate {id}: {e}"),
            }
        }
        call_result(id, result)
    }

    /// Ask the model for a Cell implementing `id`, assemble it, test it with
    /// `args`, and register it. Failures go back to the model for repair.
    fn generate_cell(&mut self, id: &str, args: &str) -> Result<(), String> {
        if let Some(spec) = self.toolchain.spec(id) {
            return self.generate_proved_cell(id, args, &spec);
        }
        let mut conversation = alloc::vec![Message {
            role: "user",
            content: format!(
                "Write a Cell implementing the Function `{id}`. It will first be called with arguments {args}."
            ),
        }];
        for attempt in 1..=MAX_CELL_ATTEMPTS {
            let reply = self.backend.complete(&cell_system_prompt(), &conversation)?;
            conversation.push(Message { role: "assistant", content: reply.clone() });
            let feedback = match self.try_cell(id, args, &reply) {
                Ok(()) => return Ok(()),
                Err(feedback) => feedback,
            };
            crate::println!("gen: Cell attempt {attempt} for {id} failed: {feedback}");
            conversation.push(Message { role: "user", content: format!("That Cell failed: {feedback}. Fix it and answer again.") });
        }
        Err(String::from("no working Cell after several attempts"))
    }

    fn try_cell(&mut self, id: &str, args: &str, reply: &str) -> Result<(), String> {
        let spec = reply
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
            .find_map(|v| v.get("cell").cloned())
            .ok_or("no line with a \"cell\" object")?;
        let source = spec["asm"].as_str().ok_or("cell.asm is missing")?;
        let code = self.toolchain.assemble(source).map_err(|e| format!("assembly failed: {e}"))?;
        // Grants may name only Functions that exist now.
        let grants: Vec<String> = spec["grants"]
            .as_array()
            .map(|a| a.iter().filter_map(|g| g.as_str()).filter(|g| registry().get(g).is_some()).map(String::from).collect())
            .unwrap_or_default();
        let result = crate::cell::run_function(&code, &grants, args).map_err(|e| format!("test run {e}"))?;
        crate::println!("gen: Cell for {id} passed its test run: {result} ({} bytes of code)", code.len());
        registry().register(Function {
            id: String::from(id),
            instructions: String::from(spec["instructions"].as_str().unwrap_or("Generated on demand.")),
            params: Vec::new(),
            returns: Type::Object,
            enabled: true,
            implementation: Implementation::Cell { code, grants },
            uses: 0,
            last_used: registry().clock,
        });
        Ok(())
    }
}

impl Generator {
    /// A Function with a spec gets only a Cell whose program Lean has
    /// proved to meet it. Lean's messages go back to the model for repair.
    fn generate_proved_cell(&mut self, id: &str, args: &str, spec: &Spec) -> Result<(), String> {
        crate::println!("gen: {id} has a spec, so its Cell must come with a proof");
        let mut conversation = alloc::vec![Message {
            role: "user",
            content: format!(
                "Write a proof-carrying Cell implementing the Function `{id}`. It will first be called with arguments {args}."
            ),
        }];
        for attempt in 1..=MAX_PROOF_ATTEMPTS {
            let reply = self.backend.complete(&proved_cell_system_prompt(spec), &conversation)?;
            conversation.push(Message { role: "assistant", content: reply.clone() });
            let feedback = match self.try_proved_cell(id, args, &reply) {
                Ok(()) => return Ok(()),
                Err(feedback) => feedback,
            };
            // Log Lean's first error, not the whole message.
            let first = feedback.lines().find(|l| l.contains("error")).unwrap_or(feedback.lines().next().unwrap_or(""));
            crate::println!("gen: proof attempt {attempt} for {id} rejected: {first}");
            conversation.push(Message { role: "user", content: format!("That Cell was rejected: {feedback}\nFix it and answer again.") });
        }
        Err(String::from("no proved Cell after several attempts"))
    }

    fn try_proved_cell(&mut self, id: &str, args: &str, reply: &str) -> Result<(), String> {
        let cell = reply
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
            .find_map(|v| v.get("cell").cloned())
            .ok_or("no line with a \"cell\" object")?;
        let program = cell["program"].as_str().ok_or("cell.program is missing")?;
        let proof = cell["proof"].as_str().ok_or("cell.proof is missing")?;
        let proved = self.toolchain.prove(id, program, proof, args)?;
        crate::println!("gen: Lean accepted the proof for {id}; compiled to {} bytes", proved.code.len());
        // Lean checked the program; this run checks the compiler.
        match function::proved_args(&proved.params, args) {
            Ok(values) => {
                let out = crate::cell::run_proved(&proved.code, &values).map_err(|e| format!("test run {e}"))?;
                if out != proved.expected {
                    return Err(format!(
                        "the compiled Cell returned {out} for {args}, but Lean evaluates the program to {}. The compiler stops a Cell whose 64-bit arithmetic would overflow; avoid large intermediate values",
                        proved.expected
                    ));
                }
                crate::println!("gen: proved Cell for {id} passed its test run: {out} (Lean agrees)");
            }
            Err(_) => crate::println!("gen: {args} does not match the parameters of {id}; no test run"),
        }
        registry().register(Function {
            id: String::from(id),
            instructions: String::from(cell["instructions"].as_str().unwrap_or("Generated on demand, with a proof.")),
            params: Vec::new(),
            returns: Type::Object,
            enabled: true,
            implementation: Implementation::ProvedCell { code: proved.code, params: proved.params },
            uses: 0,
            last_used: registry().clock,
        });
        Ok(())
    }
}

fn proved_cell_system_prompt(spec: &Spec) -> String {
    format!(
        r##"You write proof-carrying Cells for gen, an operating system that generates
its own capabilities. A proof-carrying Cell is a program in gen's Cell
language plus a Lean 4 proof that the program meets the Function's spec.
gen checks the proof with Lean 4.36 (the core library only: no Mathlib, but
tactics such as simp, omega, decide, induction, cases and split work) and
compiles the program to native code. A Cell without a valid proof never runs.

The Cell language (already imported; you are inside `open Gen`):
```lean
{language}
```

The spec your program must meet:
```lean
{spec}
```

Your answer is checked as this Lean file:
```lean
import Gen

namespace Cell
open Gen

def cell : Gen.Program :=
<program>

<proof>

end Cell
```
"program" is a Lean term of type `Gen.Program`. "proof" may declare helper
lemmas (theorem or def) and must declare
  {theorem} := ...
Not allowed anywhere: sorry, admit, axiom, native_decide, `#` commands,
attributes (@[...]), set_option, macros, notation, syntax, namespace,
section and end. If Lean rejects the Cell you get its messages back.

Answer with exactly one line of JSON and nothing else (Lean source as JSON
strings, newlines as 
):
{{"cell":{{"instructions":"what it does and its result shape","program":"...","proof":"..."}}}}
"##,
        language = spec.language,
        spec = spec.spec,
        theorem = spec.theorem,
    )
}

/// `package#name`, with letters, digits and underscores on both sides.
fn is_function_id(id: &str) -> bool {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    matches!(id.split_once('#'), Some((p, n)) if ok(p) && ok(n))
}

fn cell_system_prompt() -> String {
    let mut functions = String::new();
    for f in registry().iter().filter(|f| f.enabled) {
        functions.push_str(&format!("- {}: {}\n", f.id, f.instructions));
    }
    format!(
        r##"You write Cells for gen, an operating system that generates its own
capabilities. A Cell is position-independent AArch64 assembly (GNU syntax)
that runs unprivileged at EL0 and implements one Function.

Entry (the first instruction of the source):
  x0 = pointer to the arguments, a JSON object (not NUL-terminated)
  x1 = length of the arguments
  x2 = pointer to the result buffer, x3 = its size
Write a JSON value into the result buffer, then exit with its length.
Use only pc-relative addressing (adr) for your own data; there is a stack
(sp is set, 16-byte aligned). Do not touch memory outside your code, the
argument and result buffers, and the stack: anything else faults.

System calls: put the number in x8, arguments in x0..x5, then `svc #0`.
The result comes back in x0; values >= 0xfffffffffffffff0 are errors.
  0 exit(code)
  1 log(ptr, len)
  2 call(id_ptr, id_len, args_ptr, args_len, out_ptr, out_cap) -> result length
    Calls another Function; it must be listed in your grants.

Functions you may call (list the ones you use in "grants"):
{functions}
Answer with exactly one line of JSON and nothing else:
{{"cell":{{"instructions":"what it does and its result shape","grants":["package#name"],"asm":"..."}}}}
"##
    )
}

fn system_prompt(specs: &[(String, String)]) -> String {
    let mut functions = String::new();
    for f in registry().iter().filter(|f| f.enabled) {
        functions.push_str(&format!("- {}: {}\n", f.id, f.instructions));
    }
    for (id, description) in specs.iter().filter(|(id, _)| registry().get(id).is_none()) {
        functions.push_str(&format!("- {id}: {description} (generated with a proof on first use)\n"));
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
- Text {{text, variant: "body"|"caption"}}; for a heading, start the text
  with "# " (Markdown). There is no other variant.
- Button {{child:id of a Text, variant:"primary" optional, action:{{"event":{{"name":..., "context":{{...}}}}}}}}
- Divider {{}}, TextField {{label, value}}, CheckBox {{label, value}}, Icon {{name}}
Any string value may be {{"@path":"/a/b"}} to read the dataModel.
Only a Button with an "event" action reports a tap back to you, as an A2UI
action intent. CheckBox, TextField and every other component only display
values; to let the user change something, give them a Button.

The screen does not scroll, so everything must fit in 720px. Sizes, with
the full 328px width: body text is about 40 Latin letters or 20 CJK
characters per 20px line; a heading ("# ") about 28 Latin or 13 CJK per
30px line; caption about 55 Latin or 27 CJK per 15px line. A Button is its
label plus 24px; a Card adds 24px; components are 10px apart. A Row splits
the width evenly: a Button label fits about 16 Latin or 8 CJK characters
with two in a Row, 9 or 4 with three, or words break. Budget about 650px.
Prefer short labels and several small screens linked by Buttons over one long
screen.
Write text in the user's language; every script renders, CJK included.
Han characters are drawn in their Japanese forms unless told otherwise: for
Chinese or Korean add "metadata":{{"extensions":{{"gen_locale":"zh-Hans"}}}}
(or "zh-Hant", "ko") to createSurface, or the same object as "@metadata" on
one component for just that component and its children.

Function calls: {{"callFunction":{{"id":"package#name","args":{{...}}}}}}
If you call Functions, send only the calls; their results come back in the
next message, then draw. Available Functions:
{functions}
If you need a capability that is not listed, call it anyway with a clear id
such as "dice#roll": the system generates missing Functions on demand.
Prefer small Functions that return JSON."##
    )
}
