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
use core::sync::atomic::{AtomicU32, Ordering};

use serde_json::{json, Value};

use crate::a2ui::Renderer;
use crate::anticipate::{self, Proposal};
use crate::function::{self, registry, Function, Implementation, Type};
use crate::contract::{self, Draft};
use crate::permission::{self, Choice};
use crate::model::{Dialect, Message, ModelBackend, Spec, Toolchain};
use crate::registry::{self as sources, Candidate, Example, Mode};
use crate::registry_net;
use crate::signals;
use crate::sketch;

const MAX_HISTORY: usize = 16;
const MAX_FUNCTION_ROUNDS: usize = 3;
const MAX_CELL_ATTEMPTS: usize = 3;
/// Proofs usually need a few rounds of Lean's feedback.
const MAX_PROOF_ATTEMPTS: usize = 6;
pub const SCREEN_WIDTH: u32 = 360;
pub const SCREEN_HEIGHT: u32 = 720;
/// What gen keeps of the screen's bottom for itself (the shell's button to
/// talk, where there is one).
pub static KEPT: AtomicU32 = AtomicU32::new(0);

/// The height a surface may have.
pub fn room() -> u32 {
    SCREEN_HEIGHT - KEPT.load(Ordering::Relaxed)
}

pub enum Intent {
    /// Free text from the user.
    Text(String),
    /// What the user said, as the model heard it (kernel/src/voice.rs).
    Spoken(String),
    /// An A2UI `action` message from a surface.
    Action(String),
}

pub struct Generator {
    backend: Box<dyn ModelBackend>,
    toolchain: Box<dyn Toolchain>,
    history: Vec<Message>,
    /// Functions with a spec (id, description), asked for once.
    specs: Option<Vec<(String, String)>>,
    /// A contract on screen, waiting for the user.
    pending: Option<Pending>,
    /// A permission prompt on screen, waiting for the user.
    asking: Option<Asking>,
    /// A registry's offer on screen, waiting for the user.
    offering: Option<Offering>,
    /// Functions the user chose to build here rather than pull, for the
    /// rest of this request.
    build_here: Vec<String>,
    /// Proposals gen made from signals, on screen until the user taps one
    /// or something else (kernel/src/anticipate.rs).
    proposing: Option<Vec<Proposal>>,
    /// gen asked once, since boot, to read notifications and the user did
    /// not answer: it does not ask again until the next boot.
    anticipation_asked: bool,
    /// The model failed on the last look: not before this tick again.
    anticipation_retry: u64,
    /// Shows a reply while the model writes it.
    pub live: Option<Box<dyn FnMut(&str)>>,
}

impl Intent {
    /// What the model is told.
    fn told(&self) -> String {
        match self {
            Intent::Text(text) => format!("Intent (typed by the user): {text}"),
            Intent::Spoken(text) => format!("Intent (spoken by the user, so a word may be misheard): {text}"),
            Intent::Action(action) => format!("Intent (A2UI action from a surface): {action}"),
        }
    }
}

/// Function calls held back until the user answers a registry's offer.
struct Offering {
    done: Vec<Value>,
    /// Starting with the call that faulted.
    calls: Vec<Value>,
    candidate: Candidate,
}

/// Function calls held back until the user accepts a contract.
struct Pending {
    /// Results of the calls of the same reply that already ran.
    done: Vec<Value>,
    /// The calls still to run, starting with the one that needs the contract.
    calls: Vec<Value>,
    id: String,
    args: String,
    draft: Draft,
}

/// Function calls held back until the user answers a permission prompt.
struct Asking {
    done: Vec<Value>,
    /// Starting with the call that needs the permission.
    calls: Vec<Value>,
    package: String,
    /// Asked for anticipation, not for a call of the model's: the answer
    /// leads to proposals, not back to the conversation.
    anticipating: bool,
}

/// What became of one Function call.
enum Called {
    Done(Value),
    /// The Function needs a contract the user has to accept first.
    Confirm { id: String, args: String, draft: Draft },
    /// The user has to allow `package` first (kernel/src/permission.rs).
    Ask { package: String },
    /// A registry has the missing Function: the user decides whether to
    /// pull it or build it here (kernel/src/registry.rs).
    Offer(Candidate),
}

impl Generator {
    pub fn new(backend: Box<dyn ModelBackend>, toolchain: Box<dyn Toolchain>) -> Self {
        Generator {
            backend,
            toolchain,
            history: Vec::new(),
            specs: None,
            pending: None,
            asking: None,
            offering: None,
            build_here: Vec::new(),
            proposing: None,
            anticipation_asked: false,
            anticipation_retry: 0,
            live: None,
        }
    }

    pub fn handle(&mut self, intent: Intent, renderer: &mut Renderer) -> Result<(), String> {
        let result = self.handle_intent(intent, renderer);
        // "Only this time" lasts until the screen answers the request; a
        // prompt still on screen keeps the request open.
        if self.asking.is_none() && self.pending.is_none() && self.offering.is_none() {
            registry().permissions.end_request();
            self.build_here.clear();
        }
        result
    }

    fn handle_intent(&mut self, intent: Intent, renderer: &mut Renderer) -> Result<(), String> {
        let intent = match self.asking.take() {
            Some(asking) if asking.anticipating => {
                close_system_surface(renderer);
                match self.answer_anticipation(asking, intent, renderer)? {
                    Some(intent) => intent,
                    None => return Ok(()),
                }
            }
            other => {
                self.asking = other;
                intent
            }
        };
        let intent = match self.proposing.take() {
            Some(proposals) => {
                close_system_surface(renderer);
                match proposal_tap(&proposals, &intent) {
                    ProposalTap::Accepted(p) => {
                        crate::println!("gen: the user accepted the proposal {:?}", p.intent);
                        self.push("user", anticipate::accepted(&p));
                        return self.converse(renderer);
                    }
                    ProposalTap::Dismissed => return Ok(()),
                    ProposalTap::Other => intent,
                }
            }
            None => intent,
        };
        if let Some(asking) = self.asking.take() {
            close_system_surface(renderer);
            match self.answer(asking, intent, renderer)? {
                Some(results) => self.push("user", results),
                None => return Ok(()), // another prompt is on screen
            }
        } else if let Some(offering) = self.offering.take() {
            close_system_surface(renderer);
            match self.decide(offering, intent, renderer)? {
                Some(results) => self.push("user", results),
                None => return Ok(()),
            }
        } else if let Some(pending) = self.pending.take() {
            close_system_surface(renderer);
            match self.resume(pending, intent, renderer)? {
                Some(results) => self.push("user", results),
                None => return Ok(()), // a revised contract is on screen
            }
        } else {
            self.push("user", intent.told());
        }
        self.converse(renderer)
    }

    /// Let the model answer until it draws a screen.
    fn converse(&mut self, renderer: &mut Renderer) -> Result<(), String> {
        let mut redrawn = false;
        if self.specs.is_none() {
            self.specs = Some(self.toolchain.specs());
        }
        for _ in 0..=MAX_FUNCTION_ROUNDS + 1 {
            let dialect = self.backend.dialect();
            let system = system_prompt(dialect, self.specs.as_deref().unwrap_or(&[]));
            let live = &mut self.live;
            let reply = self.backend.screen(&system, &self.history, &mut |text| {
                if let Some(live) = live {
                    live(text);
                }
            })?;
            self.push("assistant", reply.clone());
            let calls = match dialect {
                Dialect::A2ui => apply_reply(&reply, renderer),
                Dialect::Sketch => {
                    crate::println!("gen: the model wrote:\n{reply}");
                    apply_reply(&sketch::expand(&reply), renderer)
                }
            };
            if calls.is_empty() {
                // A layout fault: the screen is taller than the display and
                // there is no scrolling. Give the model one chance to redraw.
                let height = renderer.content_height(SCREEN_WIDTH);
                let room = room();
                if height <= room || redrawn {
                    return Ok(());
                }
                crate::println!("gen: layout fault: screen is {height}px tall, asking for a shorter one");
                redrawn = true;
                self.push("user", if dialect == Dialect::Sketch {
                    String::from("That screen is too tall: the bottom is cut off. Write it again with half as many lines.")
                } else { format!(
                    "Layout feedback: that screen is {height}px tall but the display shows only {room}px and cannot scroll, so the bottom is cut off. Send a new createSurface that fits: shorter text, fewer components, or split it across screens with Buttons."
                ) });
                continue;
            }
            match self.run_calls(Vec::new(), calls, renderer)? {
                Some(results) => self.push("user", results),
                None => return Ok(()), // a contract or a prompt is on screen
            }
        }
        Err(String::from("too many Function rounds"))
    }

    /// Run the calls of one reply, after `done`, the results of those that
    /// already ran. `None` if one needs a contract or a permission first:
    /// it is then on screen, and the rest of the calls wait for the user.
    /// No call runs twice.
    fn run_calls(&mut self, mut done: Vec<Value>, calls: Vec<Value>, renderer: &mut Renderer) -> Result<Option<String>, String> {
        for (i, c) in calls.iter().enumerate() {
            let called = match self.permission_needed(c) {
                Some(package) => Called::Ask { package },
                None => self.call(c),
            };
            match called {
                Called::Done(value) => done.push(value),
                Called::Confirm { id, args, draft } => {
                    crate::println!("gen: showing the contract for {id}; waiting for the user");
                    show_contract(renderer, &id, &draft);
                    self.pending = Some(Pending { done, calls: calls[i..].to_vec(), id, args, draft });
                    return Ok(None);
                }
                Called::Ask { package } => {
                    crate::println!("gen: asking the user to allow {package}");
                    show(renderer, &permission_surface(&package, c, self.japanese()));
                    self.asking = Some(Asking { done, calls: calls[i..].to_vec(), package, anticipating: false });
                    return Ok(None);
                }
                Called::Offer(candidate) => {
                    crate::println!(
                        "gen: a registry has {} from {}; asking the user",
                        candidate.id, candidate.origin.publisher
                    );
                    show(renderer, &offer_surface(&candidate, self.japanese()));
                    self.offering = Some(Offering { done, calls: calls[i..].to_vec(), candidate });
                    return Ok(None);
                }
            }
        }
        Ok(Some(format!("Function results: {}", Value::Array(done))))
    }

    /// The package the user must be asked about before `call` runs, if
    /// any: one nobody has asked them about yet, or the one the model asks
    /// for again with `permissions#ask`.
    fn permission_needed(&self, call: &Value) -> Option<String> {
        let id = call["id"].as_str()?;
        if id == ASK {
            let package = call.pointer("/args/package").and_then(Value::as_str)?;
            return (app_package_exists(package) || crate::https::is_origin(package)).then(|| String::from(package));
        }
        let args = call.get("args").map_or(String::from("{}"), Value::to_string);
        registry().to_ask(id, &args).into_iter().next()
    }

    /// The user answered a permission prompt: record it, then run the
    /// calls that waited. Any tap elsewhere, or typing, counts as "no" for
    /// this request only, and is passed on to the model.
    fn answer(&mut self, asking: Asking, intent: Intent, renderer: &mut Renderer) -> Result<Option<String>, String> {
        let Asking { mut done, mut calls, package, .. } = asking;
        let tap = match &intent {
            Intent::Action(action) => serde_json::from_str::<Value>(action).ok(),
            Intent::Text(_) | Intent::Spoken(_) => None,
        };
        let surface = tap.as_ref().and_then(|v| v.pointer("/action/surfaceId")).and_then(Value::as_str).unwrap_or("");
        let name = tap.as_ref().and_then(|v| v.pointer("/action/name")).and_then(Value::as_str).unwrap_or("");
        let choice = match permission::answer(surface, name, package.clone()) {
            Some(answer) => {
                let choice = answer.choice();
                registry().permissions.record(answer);
                crate::println!("gen: the user answered {choice:?} for {package}");
                Some(choice)
            }
            None => None,
        };
        let first_is_ask = calls.first().and_then(|c| c["id"].as_str()) == Some(ASK);
        if first_is_ask {
            let c = calls.remove(0);
            let id = c["id"].as_str().unwrap_or(ASK);
            done.push(match choice {
                Some(choice) => json!({ "id": id, "result": { "package": package, "answer": choice_name(choice) } }),
                None => json!({ "id": id, "error": "CANCELLED", "message": "the user did not answer" }),
            });
        }
        if choice.is_none() && package == registry_net::origin() {
            // Not answered: the Function that needed the registry is not
            // looked for, and not generated behind the user's back either.
            let (held, rest): (Vec<Value>, Vec<Value>) =
                calls.into_iter().partition(|c| c["id"].as_str().is_some_and(|id| registry().get(id).is_none()));
            done.extend(held.iter().map(|c| json!({ "id": c["id"], "error": "CANCELLED",
                "message": "the user did not choose where the Function comes from" })));
            calls = rest;
        }
        if choice.is_none() || choice == Some(Choice::Deny) {
            // Nothing of the package runs in this request; other calls do.
            let why = format!("the user did not allow {package}");
            let (held, rest): (Vec<Value>, Vec<Value>) =
                calls.into_iter().partition(|c| self.needs(c, &package));
            done.extend(held.iter().map(|c| json!({ "id": c["id"], "error": "DENIED", "message": why })));
            calls = rest;
        }
        let results = self.run_calls(done, calls, renderer)?;
        Ok(match (results, intent) {
            (Some(results), intent) if choice.is_none() => Some(format!("{results}\n{}", intent.told())),
            (results, _) => results,
        })
    }

    /// Does `call` reach `package`, directly or through a Cell's grants?
    fn needs(&self, call: &Value, package: &str) -> bool {
        let Some(id) = call["id"].as_str() else { return false };
        let Some(f) = registry().get(id) else { return false };
        let args = call.get("args").map_or(String::from("{}"), Value::to_string);
        let mut reached = alloc::vec![(f, args.as_str())];
        if let Implementation::Cell { grants, .. } = &f.implementation {
            reached.extend(grants.iter().filter_map(|g| registry().get(g)).map(|f| (f, "{}")));
        }
        reached.iter().any(|(f, args)| function::Registry::subject(f, args).0 == package)
    }

    /// Let the model get ready while nothing is asked; is there more to do?
    pub fn idle(&mut self) -> bool {
        self.backend.idle()
    }

    /// Speech to words, as the backend does it (`ModelBackend::can_hear`).
    pub fn can_hear(&mut self) -> bool {
        self.backend.can_hear()
    }

    pub fn listen(&mut self) -> Result<(), String> {
        self.backend.listen()
    }

    pub fn hear(&mut self, samples: &[i16]) -> Result<bool, String> {
        self.backend.hear(samples)
    }

    pub fn heard(&mut self, partial: &mut dyn FnMut(&str)) -> Result<String, String> {
        self.backend.heard(partial)
    }

    /// Did the user write their last request in Japanese?
    pub fn japanese(&self) -> bool {
        self.history
            .iter()
            .rev()
            .find(|m| m.role == "user" && m.content.starts_with("Intent"))
            .is_some_and(|m| m.content.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c)))
    }

    /// The user answered a contract: accepted it, declined it, or typed
    /// what is wrong with it.
    fn resume(&mut self, pending: Pending, intent: Intent, renderer: &mut Renderer) -> Result<Option<String>, String> {
        // Only a tap on the system surface can accept: the model cannot
        // draw a button there.
        let event = match &intent {
            Intent::Action(action) => serde_json::from_str::<Value>(action)
                .ok()
                .filter(|v| v.pointer("/action/surfaceId").and_then(Value::as_str) == Some(permission::SYSTEM_SURFACE))
                .and_then(|v| v.pointer("/action/name").and_then(Value::as_str).map(String::from)),
            Intent::Text(_) | Intent::Spoken(_) => None,
        };
        let Pending { done, calls, id, args, draft } = pending;
        match (event.as_deref(), intent) {
            (Some(contract::ACCEPT), _) => {
                crate::println!("gen: the user accepted the contract for {id}");
                let spec = Spec {
                    spec: draft.lean.clone(),
                    language: self.toolchain.prover().unwrap_or_default(),
                    theorem: draft.theorem.clone(),
                    generated: Some(draft.spec.to_string()),
                };
                if let Err(e) = self.generate_proved_cell(&id, &args, &spec) {
                    crate::println!("gen: could not generate {id}: {e}");
                }
                self.run_calls(done, calls, renderer)
            }
            (_, Intent::Text(text) | Intent::Spoken(text)) => {
                crate::println!("gen: the user wants a different contract for {id}: {text}");
                let mut conversation = draft.conversation;
                conversation.push(contract::revision_request(&text));
                let language = self.toolchain.prover().unwrap_or_default();
                match contract::draft(&mut *self.backend, &mut *self.toolchain, &language, conversation)? {
                    Some(draft) => {
                        show_contract(renderer, &id, &draft);
                        self.pending = Some(Pending { done, calls, id, args, draft });
                        Ok(None)
                    }
                    None => Ok(Some(self.declined(done, &calls, &id, "the Function cannot be written as the user asked"))),
                }
            }
            (event, intent @ Intent::Action(_)) => {
                crate::println!("gen: the user declined the contract for {id}");
                let mut results = self.declined(done, &calls, &id, "the user declined the proposed contract");
                if event != Some(contract::CANCEL) {
                    results.push_str(&format!("\n{}", intent.told()));
                }
                Ok(Some(results))
            }
        }
    }

    /// Results for held-back calls when `id` will not be made.
    fn declined(&mut self, mut results: Vec<Value>, calls: &[Value], id: &str, why: &str) -> String {
        results.extend(calls
            .iter()
            .map(|c| {
                let cid = c["id"].as_str().unwrap_or("");
                if cid == id || c.get("specFault").is_some() {
                    json!({ "id": id, "error": "CANCELLED", "message": why })
                } else {
                    let args = c.get("args").cloned().unwrap_or(json!({})).to_string();
                    call_result(cid, registry().call(cid, &args))
                }
            }));
        format!("Function results: {}", Value::Array(results))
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
            // Drop the older half at once, not an exchange each time: a model
            // that remembers what it has read starts over whenever the
            // beginning changes. Whole exchanges, so that user and
            // assistant still take turns.
            self.history.drain(..MAX_HISTORY / 4 * 2);
        }
    }
}

/// Apply every A2UI line; return the Function calls the reply asked for.
pub fn apply_reply(reply: &str, renderer: &mut Renderer) -> Vec<Value> {
    let mut calls = Vec::new();
    for line in reply.lines().map(str::trim) {
        if !line.starts_with('{') {
            continue; // prose or code fences: ignore
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            crate::println!("gen: model sent invalid JSON: {line}");
            continue;
        };
        if touches_system_surface(&value) {
            crate::println!("gen: refused a model message that names a system surface: {line}");
            continue;
        }
        if let Some(call) = value.get("callFunction") {
            calls.push(call.clone());
            continue;
        }
        if value.get("specFault").is_some() {
            calls.push(value);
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
        Err(function::Error::App { code, message }) => {
            json!({ "id": id, "error": "APP_FAILED", "code": code, "message": message })
        }
        Err(function::Error::Denied { package }) => json!({
            "id": id, "error": "DENIED",
            "message": format!("the user has not allowed {package}; call permissions#ask to ask them again"),
        }),
    }
}

impl Generator {
    /// Run one Function call. A call to a Function that does not exist is a
    /// function fault: generate a Cell for it, register it, and retry.
    fn call(&mut self, call: &Value) -> Called {
        if let Some(fault) = call.get("specFault") {
            return self.spec_fault(fault);
        }
        let id = call["id"].as_str().unwrap_or("");
        let args = call.get("args").cloned().unwrap_or(json!({})).to_string();
        crate::println!("gen: model calls {id} {args}");
        let mut result = registry().call(id, &args);
        if let Err(function::Error::App { code, message }) = &result {
            crate::println!("gen: {id} failed in the app: error {code}: {message}");
        }
        if matches!(result, Err(function::Error::NotFound)) && is_function_id(id) {
            if self.registry_needs_permission(id) {
                return Called::Ask { package: registry_net::origin() };
            }
            if let Some(candidate) = self.from_registry(id) {
                if !sources::settings().trusts(&candidate.origin.key) {
                    return Called::Offer(candidate);
                }
                crate::println!("gen: {id} is from a publisher the user trusts; installing");
                match self.pull(candidate) {
                    Ok(()) => return Called::Done(call_result(id, registry().call(id, &args))),
                    Err(e) => crate::println!("gen: could not use the registry's {id}: {e}"),
                }
            }
            crate::println!("gen: function fault: {id} does not exist, generating a Cell");
            let generated = match self.toolchain.spec(id) {
                Some(spec) => self.generate_proved_cell(id, &args, &spec),
                None => match self.contract_for(id, &args) {
                    Ok(Some(draft)) if draft.needs_confirmation() => {
                        return Called::Confirm { id: String::from(id), args, draft };
                    }
                    Ok(Some(draft)) => {
                        crate::println!("gen: the contract for {id} is low risk; accepted without asking");
                        self.generate_from(id, &args, &draft)
                    }
                    Ok(None) => self.generate_cell(id, &args),
                    Err(e) => Err(e),
                },
            };
            match generated {
                Ok(()) => result = registry().call(id, &args),
                Err(e) => crate::println!("gen: could not generate {id}: {e}"),
            }
        }
        // A proved Cell takes integer arguments named by its contract, which
        // the caller could not know before the Function existed: say them.
        if let (Err(function::Error::InvalidArgument(why)), Some(Implementation::ProvedCell { params, .. })) =
            (&result, registry().get(id).map(|f| &f.implementation))
        {
            return Called::Done(json!({ "id": id, "error": "INVALID_ARGUMENT",
                "message": format!("{why}; call it with integer arguments named {}", params.join(", ")) }));
        }
        Called::Done(call_result(id, result))
    }

    /// Would looking for `id` in the registry on the network be the first
    /// connection to that server the user has not been asked about?
    fn registry_needs_permission(&self, id: &str) -> bool {
        sources::settings().mode != Mode::Off
            && !self.build_here.iter().any(|b| b == id)
            && !self.toolchain.has_registry()
            && crate::net::connected()
            && registry().server_verdict(registry_net::origin()).1 == permission::Verdict::Ask
    }

    /// Bundles for `id`: from the host link if it has a registry, else
    /// from the official one, over gen's own network if the user allows.
    fn bundles(&mut self, id: &str) -> Vec<String> {
        if self.toolchain.has_registry() {
            return self.toolchain.registry_find(id);
        }
        let origin = registry_net::origin();
        if !crate::net::connected() || registry().server_verdict(origin.clone()).1 != permission::Verdict::Run {
            return Vec::new();
        }
        crate::println!("gen: registry: looking for {id} at {origin}");
        registry_net::fetch(id).unwrap_or_else(|e| {
            crate::println!("gen: registry: {origin}: {e}");
            Vec::new()
        })
    }

    /// The first bundle a registry offers for `id` that passes every check
    /// that can run before the user agrees, preferring a trusted publisher.
    /// `None` when registries are off, the user chose to build `id` here,
    /// or nothing fits.
    fn from_registry(&mut self, id: &str) -> Option<Candidate> {
        if sources::settings().mode == Mode::Off || self.build_here.iter().any(|b| b == id) {
            return None;
        }
        let mut found: Option<Candidate> = None;
        for bundle in self.bundles(id) {
            match sources::check(&bundle, id) {
                Ok(c) => {
                    let trusted = sources::settings().trusts(&c.origin.key);
                    crate::println!(
                        "gen: registry: {id} from {} ({}) passed its checks{}",
                        c.origin.publisher,
                        sources::fingerprint(&c.origin.key),
                        if trusted { ", publisher trusted" } else { "" }
                    );
                    if trusted {
                        return Some(c);
                    }
                    found.get_or_insert(c);
                }
                Err(e) => crate::println!("gen: registry: refused a bundle for {id}: {e}"),
            }
        }
        found
    }

    /// The user agreed (or trusts the publisher): re-check a proof with
    /// this device's prover, run the examples, and register it.
    fn pull(&mut self, c: Candidate) -> Result<(), String> {
        if let (Some((program, proof)), Implementation::ProvedCell { code, spec, .. }) = (&c.proof, &c.implementation) {
            if self.toolchain.prover().is_none() {
                return Err(String::from("a proved Cell needs a prover on this device to re-check its proof"));
            }
            let generated = (!spec.is_empty()).then_some(spec.as_str());
            // Lean on this device, for every example: the proof checks, the
            // proved program compiles to exactly the bundle's code, and
            // Lean's value of the program is the example's result.
            for e in &c.examples {
                let proved = self.toolchain.prove(&c.id, program, proof, &e.args, generated)?;
                if &proved.code != code {
                    return Err(String::from("the proof checks, but its program does not compile to the bundle's code"));
                }
                let lean: Value = serde_json::from_str(&proved.expected).unwrap_or(Value::Null);
                if serde_json::from_str::<Value>(&e.result).ok() != Some(lean) {
                    return Err(format!("Lean computes {} for {}, the bundle says {}", proved.expected, e.args, e.result));
                }
            }
            crate::println!("gen: registry: Lean re-checked the proof of {} and its {} example(s)", c.id, c.examples.len());
        }
        let n = sources::run_examples(&c)?;
        crate::println!("gen: registry: {} passed its {n} example(s)", c.id);
        sources::install(c);
        Ok(())
    }

    /// The user answered a registry's offer.
    fn decide(&mut self, offering: Offering, intent: Intent, renderer: &mut Renderer) -> Result<Option<String>, String> {
        let Offering { done, calls, candidate } = offering;
        let event = match &intent {
            Intent::Action(action) => serde_json::from_str::<Value>(action)
                .ok()
                .filter(|v| v.pointer("/action/surfaceId").and_then(Value::as_str) == Some(permission::SYSTEM_SURFACE))
                .and_then(|v| v.pointer("/action/name").and_then(Value::as_str).map(String::from)),
            Intent::Text(_) | Intent::Spoken(_) => None,
        };
        let id = candidate.id.clone();
        match event.as_deref() {
            Some(sources::USE) | Some(sources::TRUST) => {
                if event.as_deref() == Some(sources::TRUST) {
                    let key = candidate.origin.key.clone();
                    crate::println!("gen: the user trusts publisher {}", candidate.origin.publisher);
                    if !sources::settings().trusts(&key) {
                        sources::settings().trusted.push(key);
                    }
                }
                crate::println!("gen: the user takes {id} from the registry");
                if let Err(e) = self.pull(candidate) {
                    crate::println!("gen: could not use the registry's {id}: {e}; building it here");
                    self.build_here.push(id);
                }
                self.run_calls(done, calls, renderer)
            }
            Some(sources::BUILD) | Some(sources::OFF) => {
                if event.as_deref() == Some(sources::OFF) {
                    crate::println!("gen: the user turned registries off");
                    sources::settings().mode = Mode::Off;
                }
                crate::println!("gen: the user builds {id} here");
                self.build_here.push(id);
                self.run_calls(done, calls, renderer)
            }
            _ => {
                crate::println!("gen: the user did not answer the offer for {id}");
                let mut results = self.declined(done, &calls, &id, "the user did not choose where the Function comes from");
                results.push_str(&format!("\n{}", intent.told()));
                Ok(Some(results))
            }
        }
    }

    /// A spec for `id` from the spec model, checked by Lean; `None` when the
    /// host cannot check proofs or the Function does not fit the Cell language.
    fn contract_for(&mut self, id: &str, args: &str) -> Result<Option<Draft>, String> {
        let Some(language) = self.toolchain.prover() else {
            return Ok(None);
        };
        let intent = self
            .history
            .iter()
            .rev()
            .find(|m| m.role == "user" && m.content.starts_with("Intent"))
            .map(|m| m.content.clone())
            .unwrap_or_default();
        crate::println!("gen: asking for a spec for {id} first");
        let conversation = alloc::vec![contract::first_request(id, args, &intent)];
        contract::draft(&mut *self.backend, &mut *self.toolchain, &language, conversation)
    }

    fn generate_from(&mut self, id: &str, args: &str, draft: &Draft) -> Result<(), String> {
        let spec = Spec {
            spec: draft.lean.clone(),
            language: self.toolchain.prover().unwrap_or_default(),
            theorem: draft.theorem.clone(),
            generated: Some(draft.spec.to_string()),
        };
        self.generate_proved_cell(id, args, &spec)
    }

    /// The user says a generated Function gave a wrong answer: the spec was
    /// wrong, not the code (the code is proved to meet it). Drop the
    /// Function and revise its contract with the user.
    fn spec_fault(&mut self, fault: &Value) -> Called {
        let id = fault["id"].as_str().unwrap_or("");
        let args = fault.get("args").cloned().unwrap_or(json!({})).to_string();
        let reason = fault["reason"].as_str().unwrap_or("");
        crate::println!("gen: spec fault: the user says {id} is wrong: {reason}");
        let spec = match registry().get(id).map(|f| &f.implementation) {
            Some(Implementation::ProvedCell { spec, .. }) if !spec.is_empty() => spec.clone(),
            _ => {
                return Called::Done(json!({ "id": id, "error": "NOT_SUPPORTED",
                    "message": "only Functions generated from a contract can be revised" }));
            }
        };
        let Some(language) = self.toolchain.prover() else {
            return Called::Done(json!({ "id": id, "error": "NOT_SUPPORTED" }));
        };
        registry().remove(id);
        let conversation = contract::fault_conversation(id, &args, &spec, reason);
        match contract::draft(&mut *self.backend, &mut *self.toolchain, &language, conversation) {
            Ok(Some(draft)) => Called::Confirm { id: String::from(id), args, draft },
            Ok(None) => Called::Done(json!({ "id": id, "error": "CANCELLED" })),
            Err(e) => Called::Done(json!({ "id": id, "error": "CELL_FAILED", "message": e })),
        }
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
            // The test run is the example a registry would re-run. A Cell
            // may read the clock or roll a die, so only its shape must match.
            provenance: sources::Provenance {
                origin: None,
                examples: alloc::vec![Example { args: String::from(args), result: result.clone(), exact: false }],
                proof: None,
            },
        });
        Ok(())
    }
}

impl Generator {
    /// A Function with a spec gets only a Cell whose program Lean has
    /// proved to meet it. Lean's messages go back to the model for repair.
    fn generate_proved_cell(&mut self, id: &str, args: &str, spec: &Spec) -> Result<(), String> {
        crate::println!("gen: {id} has a spec, so its Cell must come with a proof");
        let what = if spec.generated.is_some() { "the accepted contract for" } else { "the spec of" };
        let mut conversation = alloc::vec![Message {
            role: "user",
            content: format!(
                "Write a proof-carrying Cell implementing the Function `{id}` to meet {what} it. It will first be called with arguments {args}."
            ),
        }];
        for attempt in 1..=MAX_PROOF_ATTEMPTS {
            let reply = self.backend.complete(&proved_cell_system_prompt(spec), &conversation)?;
            conversation.push(Message { role: "assistant", content: reply.clone() });
            let feedback = match self.try_proved_cell(id, args, &reply, spec) {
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

    fn try_proved_cell(&mut self, id: &str, args: &str, reply: &str, spec: &Spec) -> Result<(), String> {
        let cell = reply
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
            .find_map(|v| v.get("cell").cloned())
            .ok_or("no line with a \"cell\" object")?;
        let program = cell["program"].as_str().ok_or("cell.program is missing")?;
        let proof = cell["proof"].as_str().ok_or("cell.proof is missing")?;
        let proved = self.toolchain.prove(id, program, proof, args, spec.generated.as_deref())?;
        crate::println!("gen: Lean accepted the proof for {id}; compiled to {} bytes", proved.code.len());
        // Lean checked the program; this run checks the compiler.
        let mut examples = Vec::new();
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
                examples.push(Example { args: String::from(args), result: out, exact: true });
            }
            Err(_) => crate::println!("gen: {args} does not match the parameters of {id}; no test run"),
        }
        registry().register(Function {
            id: String::from(id),
            instructions: String::from(cell["instructions"].as_str().unwrap_or("Generated on demand, with a proof.")),
            params: Vec::new(),
            returns: Type::Object,
            enabled: true,
            implementation: Implementation::ProvedCell {
                code: proved.code,
                params: proved.params,
                spec: spec.generated.clone().unwrap_or_default(),
            },
            uses: 0,
            last_used: registry().clock,
            provenance: sources::Provenance { origin: None, examples, proof: Some((String::from(program), String::from(proof))) },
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

/// Anticipation: proposals from signals, before the user asks
/// (kernel/src/anticipate.rs, docs/anticipation.md).
impl Generator {
    /// New notifications came in: if the user allows gen to read them,
    /// ask the model what the user may want and show its proposals. Waits
    /// while a prompt, contract or offer is on screen. The model gets no
    /// Functions here: nothing runs until the user taps a proposal.
    /// Returns whether the screen changed.
    pub fn anticipate(&mut self, renderer: &mut Renderer) -> Result<bool, String> {
        if !signals::fresh()
            || self.asking.is_some()
            || self.pending.is_some()
            || self.offering.is_some()
            || crate::timer::ticks() < self.anticipation_retry
        {
            return Ok(false);
        }
        if !registry().to_ask(signals::LIST, "{}").is_empty() {
            if self.anticipation_asked {
                signals::consider_all();
                return Ok(false);
            }
            self.anticipation_asked = true;
            crate::println!("gen: asking the user whether gen may read notifications");
            let call = json!({ "id": signals::LIST, "args": {} });
            show(renderer, &permission_surface(signals::PACKAGE, &call, self.japanese_or_signals()));
            self.proposing = None;
            self.asking = Some(Asking {
                done: Vec::new(),
                calls: alloc::vec![call],
                package: String::from(signals::PACKAGE),
                anticipating: true,
            });
            return Ok(true);
        }
        let changed = self.propose(renderer);
        registry().permissions.end_request();
        changed
    }

    /// Read the new notifications through `notifications#list`, the
    /// permission check included, and show what the model proposes.
    fn propose(&mut self, renderer: &mut Renderer) -> Result<bool, String> {
        let before = signals::considered();
        let args = json!({ "since": before }).to_string();
        let read = registry().call(signals::LIST, &args);
        signals::consider_all();
        let found = match read {
            Ok(result) => signals::signals(&result),
            Err(e) => {
                crate::println!("gen: anticipation cannot read notifications: {e:?}");
                return Ok(false);
            }
        };
        if found.is_empty() {
            return Ok(false);
        }
        let message = Message { role: "user", content: anticipate::request(&found) };
        let reply = match self.backend.complete(anticipate::SYSTEM_PROMPT, core::slice::from_ref(&message)) {
            Ok(reply) => reply,
            Err(e) => {
                // No model now: these notifications wait for the next
                // look instead of being lost.
                signals::reconsider(before);
                self.anticipation_retry = crate::timer::ticks() + ANTICIPATION_RETRY_TICKS;
                return Err(e);
            }
        };
        let proposals = anticipate::parse(&reply, &found);
        crate::println!("gen: anticipation: {} signal(s), {} proposal(s)", found.len(), proposals.len());
        if proposals.is_empty() {
            return Ok(false);
        }
        let ja = proposals.iter().any(|p| has_japanese(&p.intent)) || self.japanese();
        show(renderer, &proposals_surface(&proposals, ja));
        self.proposing = Some(proposals);
        Ok(true)
    }

    /// The user answered gen's question about reading notifications.
    /// `Some(intent)` if what they did was not an answer: it is then
    /// handled as usual.
    fn answer_anticipation(&mut self, asking: Asking, intent: Intent, renderer: &mut Renderer) -> Result<Option<Intent>, String> {
        let tap = match &intent {
            Intent::Action(action) => serde_json::from_str::<Value>(action).ok(),
            Intent::Text(_) | Intent::Spoken(_) => None,
        };
        let surface = tap.as_ref().and_then(|v| v.pointer("/action/surfaceId")).and_then(Value::as_str).unwrap_or("");
        let name = tap.as_ref().and_then(|v| v.pointer("/action/name")).and_then(Value::as_str).unwrap_or("");
        let Some(answer) = permission::answer(surface, name, asking.package.clone()) else {
            signals::consider_all();
            return Ok(Some(intent));
        };
        let choice = answer.choice();
        registry().permissions.record(answer);
        crate::println!("gen: the user answered {choice:?} for {}", asking.package);
        if choice == Choice::Deny {
            signals::consider_all();
        } else {
            self.propose(renderer)?;
        }
        Ok(None)
    }

    fn japanese_or_signals(&self) -> bool {
        // Only to pick the prompt's language: gen looks at the inbox
        // itself here and hands nothing to anyone.
        self.japanese() || signals::fresh_texts().iter().any(|t| has_japanese(t))
    }
}

enum ProposalTap {
    Accepted(Proposal),
    Dismissed,
    /// Typing, or a tap that is not on the proposals.
    Other,
}

const PROPOSAL: &str = "gen_proposal";
/// How long anticipation waits after the model failed.
const ANTICIPATION_RETRY_TICKS: u64 = 30 * crate::timer::TICK_HZ;
const PROPOSAL_DISMISS: &str = "gen_proposal_dismiss";

/// What a tap or a line typed means while proposals are on screen. Only a
/// tap on gen's own system surface accepts one: the model cannot draw
/// there.
fn proposal_tap(proposals: &[Proposal], intent: &Intent) -> ProposalTap {
    let Intent::Action(action) = intent else {
        return ProposalTap::Other;
    };
    let Ok(tap) = serde_json::from_str::<Value>(action) else {
        return ProposalTap::Other;
    };
    if tap.pointer("/action/surfaceId").and_then(Value::as_str) != Some(permission::SYSTEM_SURFACE) {
        return ProposalTap::Other;
    }
    match tap.pointer("/action/name").and_then(Value::as_str) {
        Some(PROPOSAL) => tap
            .pointer("/action/context/index")
            .and_then(Value::as_u64)
            .and_then(|i| proposals.get(i as usize))
            .map_or(ProposalTap::Dismissed, |p| ProposalTap::Accepted(p.clone())),
        Some(PROPOSAL_DISMISS) => ProposalTap::Dismissed,
        _ => ProposalTap::Other,
    }
}

fn has_japanese(text: &str) -> bool {
    text.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c))
}

/// gen's proposals: each one a button with the exact text it will send,
/// and why. Drawn by gen, never the model.
fn proposals_surface(proposals: &[Proposal], ja: bool) -> String {
    let t = |ja_text: &'static str, en: &'static str| if ja { ja_text } else { en };
    let mut children = alloc::vec![json!("title")];
    let mut components = alloc::vec![];
    for (i, p) in proposals.iter().enumerate() {
        children.push(json!(format!("p{i}")));
        children.push(json!(format!("p{i}_because")));
        components.push(json!({"id": format!("p{i}"), "component": "Button", "child": format!("p{i}_label"),
            "variant": if i == 0 { "primary" } else { "default" },
            "action": {"event": {"name": PROPOSAL, "context": {"index": i}}}}));
        components.push(json!({"id": format!("p{i}_label"), "component": "Text", "text": p.intent}));
        components.push(json!({"id": format!("p{i}_because"), "component": "Text", "variant": "caption", "text": p.because}));
    }
    children.push(json!("note"));
    children.push(json!("dismiss"));
    components.push(json!({"id": "title", "component": "Text", "text": t("# こんなことをしますか?", "# Want to do this?")}));
    components.push(json!({"id": "note", "component": "Text", "variant": "caption", "text": t(
        "gen が届いた通知から考えた提案です。タップするまで何も実行しません。",
        "gen suggests these from your notifications. Nothing runs until you tap one.")}));
    components.push(json!({"id": "dismiss", "component": "Button", "child": "dismiss_label",
        "action": {"event": {"name": PROPOSAL_DISMISS, "context": {}}}}));
    components.push(json!({"id": "dismiss_label", "component": "Text", "text": t("いまはいい", "Not now")}));
    components.insert(0, json!({"id": "root", "component": "Column", "children": children}));
    json!({
        "version": "1.0",
        "createSurface": {
            "surfaceId": permission::SYSTEM_SURFACE,
            "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
            "components": components,
        }
    })
    .to_string()
}

/// Show a contract, with as many examples as fit on the screen.
fn show_contract(renderer: &mut Renderer, id: &str, draft: &Draft) {
    for density in 0..contract::DENSITIES {
        show(renderer, &contract::surface(id, draft, density));
        if renderer.content_height(SCREEN_WIDTH) <= room() {
            return;
        }
    }
    crate::println!("gen: the contract for {id} does not fit the screen");
}

/// Put `message` (a createSurface for the system surface) on top of the
/// screen. The model's surface stays underneath.
fn show(renderer: &mut Renderer, message: &str) {
    close_system_surface(renderer);
    if let Err(e) = renderer.apply(message) {
        crate::println!("gen: A2UI error in the system screen: {e}");
    }
}

fn close_system_surface(renderer: &mut Renderer) {
    let delete = json!({"version": "1.0", "deleteSurface": {"surfaceId": permission::SYSTEM_SURFACE}});
    let _ = renderer.apply(&delete.to_string());
}

/// The permission Function the model calls to ask the user again.
const ASK: &str = "permissions#ask";

fn choice_name(choice: Choice) -> &'static str {
    match choice {
        Choice::Allow => "allowed",
        Choice::AllowOnce => "allowed this time",
        Choice::Deny => "denied",
    }
}

/// Does an app with this package offer any Function?
fn app_package_exists(package: &str) -> bool {
    registry().iter().any(|f| matches!(&f.implementation, Implementation::External { package: p } if p == package))
}

/// Does an A2UI message from the model name a system surface anywhere?
/// Such a message is refused whole, so the model can never draw, change or
/// remove what the user answers permissions and contracts on.
pub fn touches_system_surface(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(k, v)| {
            (k == "surfaceId" && v.as_str().is_some_and(permission::is_system_surface)) || touches_system_surface(v)
        }),
        Value::Array(items) => items.iter().any(touches_system_surface),
        _ => false,
    }
}

/// The permission prompt for `package`, about `call`, the call that needs
/// it: the app, what it would be asked to do, and three buttons.
fn permission_surface(package: &str, call: &Value, ja: bool) -> String {
    let t = |ja_text: &'static str, en: &'static str| if ja { ja_text } else { en };
    let id = call["id"].as_str().unwrap_or("");
    let what = if id == ASK {
        String::new()
    } else if package == signals::PACKAGE {
        String::from(t(
            "届いた通知をモデルに渡し、あなたがやりたそうなことを提案します。提案はタップするまで何も実行しません。",
            "gen gives new notifications to the model and suggests what you may want to do. Nothing runs until you tap a suggestion.",
        ))
    } else if package == registry_net::origin() && registry().get(id).is_none() {
        // Not a call of the model's: gen itself looks for the Function.
        format!("{} {id}", t(
            "この端末にない機能を gen のレジストリで探します。許可しなければ、この端末で作ります。探す機能:",
            "gen looks in its registry for a Function this device does not have. If you say no, it is made here. The Function:",
        ))
    } else {
        let name = id.split_once('#').map_or(id, |(_, n)| n);
        let mut args = call.get("args").cloned().unwrap_or(json!({})).to_string();
        if args.chars().count() > 80 {
            args = args.chars().take(77).collect::<String>() + "...";
        }
        format!("{} {name} {args}", t("使おうとしている機能:", "It would run:"))
    };
    let button = |cid: &str, label: &str, action: &str, primary: bool| {
        let mut b = json!({"id": cid, "component": "Button", "child": format!("{cid}_label"),
            "action": {"event": {"name": action, "context": {"package": package}}}});
        if primary {
            b["variant"] = json!("primary");
        }
        [b, json!({"id": format!("{cid}_label"), "component": "Text", "text": label})]
    };
    let mut components = alloc::vec![
        json!({"id": "root", "component": "Column", "children": ["title", "app", "what", "note", "allow", "once", "deny"]}),
        json!({"id": "title", "component": "Text", "text": if package == signals::PACKAGE {
            t("# 通知を読んでよいですか?", "# Let gen read notifications?")
        } else if crate::https::is_origin(package) {
            t("# このサーバーへの接続を許可しますか?", "# Connect to this server?")
        } else if permission::SENSORS.contains(&package) {
            t("# カメラの利用を許可しますか?", "# Allow the camera?")
        } else {
            t("# アプリの利用を許可しますか?", "# Allow this app?")
        }}),
        json!({"id": "app", "component": "Text", "text": package}),
        json!({"id": "what", "component": "Text", "variant": "caption", "text": what}),
        json!({"id": "note", "component": "Text", "variant": "caption", "text": t(
            "この画面は gen 自身が表示しています。許可はいつでも取り消せます。",
            "gen itself shows this screen. You can take it back at any time.")}),
    ];
    components.extend(button("allow", t("許可する", "Allow"), permission::ALLOW, true));
    components.extend(button("once", t("今回のみ", "Only this time"), permission::ALLOW_ONCE, false));
    components.extend(button("deny", t("許可しない", "Don't allow"), permission::DENY, false));
    json!({
        "version": "1.0",
        "createSurface": {
            "surfaceId": permission::SYSTEM_SURFACE,
            "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
            "components": components,
        }
    })
    .to_string()
}

/// A registry's offer for a missing Function: what it is, who signed it,
/// what it may reach, and four buttons. Drawn by gen, never the model.
fn offer_surface(c: &Candidate, ja: bool) -> String {
    let t = |ja_text: &'static str, en: &'static str| if ja { ja_text } else { en };
    let grants = c.grants();
    let reach = if grants.is_empty() {
        String::from(t("ほかの機能は使いません", "It uses no other Function"))
    } else {
        format!("{} {}", t("使う機能:", "It uses:"), grants.join(", "))
    };
    let checks = format!(
        "{} {} {}",
        t("署名を確認済み。", "Signature verified."),
        if c.kind() == "proved" {
            t("仕様を満たす証明をこの端末の Lean で検証し、", "Lean re-checks its proof here, and it")
        } else {
            t("証明はありません。", "It has no proof. It")
        },
        if ja {
            format!("使う前に {} 件の例で動作を確かめます。", c.examples.len())
        } else {
            format!("runs {} example(s) before it is kept.", c.examples.len())
        }
    );
    let mut instructions = c.instructions.clone();
    if instructions.chars().count() > 120 {
        instructions = instructions.chars().take(117).collect::<String>() + "...";
    }
    let button = |cid: &str, label: &str, action: &str, primary: bool| {
        let mut b = json!({"id": cid, "component": "Button", "child": format!("{cid}_label"),
            "action": {"event": {"name": action, "context": {"function": c.id}}}});
        if primary {
            b["variant"] = json!("primary");
        }
        [b, json!({"id": format!("{cid}_label"), "component": "Text", "text": label})]
    };
    let mut components = alloc::vec![
        json!({"id": "root", "component": "Column",
               "children": ["title", "function", "about", "publisher", "reach", "checks", "use", "build", "trust", "off"]}),
        json!({"id": "title", "component": "Text", "text": t("# 機能をレジストリから取りますか?", "# Take this from a registry?")}),
        json!({"id": "function", "component": "Text", "text": c.id}),
        json!({"id": "about", "component": "Text", "variant": "caption", "text": instructions}),
        json!({"id": "publisher", "component": "Text", "variant": "caption", "text": format!(
            "{} {} ({})", t("発行元:", "Publisher:"), c.origin.publisher, sources::fingerprint(&c.origin.key))}),
        json!({"id": "reach", "component": "Text", "variant": "caption", "text": reach}),
        json!({"id": "checks", "component": "Text", "variant": "caption", "text": checks}),
    ];
    components.extend(button("use", t("取って使う", "Use it"), sources::USE, true));
    components.extend(button("build", t("この端末で作る", "Build it here"), sources::BUILD, false));
    components.extend(button("trust", t("この発行元は今後も自動で", "Always from this publisher"), sources::TRUST, false));
    components.extend(button("off", t("レジストリを使わない", "Never use registries"), sources::OFF, false));
    json!({
        "version": "1.0",
        "createSurface": {
            "surfaceId": permission::SYSTEM_SURFACE,
            "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
            "components": components,
        }
    })
    .to_string()
}

/// `package#name`, with letters, digits and underscores on both sides.
fn is_function_id(id: &str) -> bool {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    matches!(id.split_once('#'), Some((p, n)) if ok(p) && ok(n))
}

/// Every enabled Function as the model sees it, one line each:
/// `- id(arguments): instructions`.
pub fn function_list() -> String {
    let mut functions = String::new();
    for f in registry().iter().filter(|f| f.enabled) {
        functions.push_str(&format!("- {}{}: {}\n", f.id, f.signature(), f.instructions));
    }
    functions
}

fn cell_system_prompt() -> String {
    let functions = function_list();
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
Use only the general-purpose registers: floating-point and SIMD registers
(v0-v31, d, s, q) fault. A Cell that runs for more than 2 seconds is stopped.

System calls: put the number in x8, arguments in x0..x5, then `svc #0`.
The result comes back in x0; values >= 0xfffffffffffffff0 are errors.
  0 exit(code)
  1 log(ptr, len)
  2 call(id_ptr, id_len, args_ptr, args_len, out_ptr, out_cap) -> result length
    Calls another Function; it must be listed in your grants. An app's
    Function the user has not allowed fails with 0xfffffffffffffff9.

Functions you may call (list the ones you use in "grants"). Their arguments
are one JSON object; "(title: string, id?: int)" names its keys, and a name
ending in "?" may be left out:
{functions}
Answer with exactly one line of JSON and nothing else:
{{"cell":{{"instructions":"what it does and its result shape","grants":["package#name"],"asm":"..."}}}}
"##
    )
}

fn system_prompt(dialect: Dialect, specs: &[(String, String)]) -> String {
    let mut functions = function_list();
    for (id, description) in specs.iter().filter(|(id, _)| registry().get(id).is_none()) {
        functions.push_str(&format!("- {id}: {description} (generated with a proof on first use)\n"));
    }
    if dialect == Dialect::Sketch {
        return sketch::system_prompt(&functions);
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
next message, then draw. Available Functions, with their arguments where
known: "(title: string, id?: int)" means "args" is {{"title":...,"id":...}},
and a name ending in "?" may be left out.
{functions}
If the user says the result of a Function generated with a proof is not what
they meant, send {{"specFault":{{"id":"package#name","args":{{...}},"reason":"what the user says"}}}}
instead of a call: its contract is revised with the user.
An app's Function (its package has dots, like com.example.notes) runs only
once the user allows that app. gen asks them on its own screen when you call
it; never draw a permission prompt yourself. A "DENIED" result means the user
said no: tell them, and call permissions#ask only if they want to change it.
If you need a capability that is not listed, call it anyway with a clear id
such as "dice#roll": the system generates missing Functions on demand.
Prefer small Functions that return JSON."##
    )
}
