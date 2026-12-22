//! Function registries: Functions other people (or your other devices)
//! generated, offered as signed bundles (docs/registry.md).
//!
//! gen works without any registry: a function fault generates a Cell on
//! the device. When the host link offers a registry, a fault first asks it
//! for a bundle of the missing Function. A bundle is accepted only if
//!
//! 1. its digest is the SHA-256 of what it carries (the Function, its
//!    examples and its publisher) in canonical JSON, and the publisher's
//!    Ed25519 key signed that digest;
//! 2. it is well formed: a Function id that fits the call, code small
//!    enough for a Cell, grants that name only Functions this device has;
//! 3. the user said yes on gen's own screen, or trusts its publisher;
//! 4. its Cell, run in isolation, gives the bundle's example results (and
//!    a proved Cell's proof is re-checked by this device's prover).
//!
//! 1 and 2 are checked here, before anything is shown. 4 runs only after
//! 3, because a Cell's grants may reach Functions that change things.
//! Nothing that carries a bundle is trusted, be it the host link or the
//! network: it only moves bytes.
//!
//! Without a registry on the host link, gen asks the official one itself,
//! over its own HTTPS (`registry_net`), once the user allowed that server.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use ed25519_compact::{PublicKey, Signature};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::function::{self, registry, Function, Implementation, Type};

/// The bundle format, also the prefix of every signed message.
pub const FORMAT: &str = "gen-function/1";
/// A pulled Cell's code at most. Generated Cells are a few hundred bytes.
pub const CODE_LIMIT: usize = 64 * 1024;
/// Examples a bundle may carry; each is run before the Function is kept.
pub const MAX_EXAMPLES: usize = 8;

/// Action names on the offer screen (kernel/src/generator.rs).
pub const USE: &str = "gen_registry_use";
pub const TRUST: &str = "gen_registry_trust";
pub const BUILD: &str = "gen_registry_build";
pub const OFF: &str = "gen_registry_off";

/// Where a Function came from and how it was checked. Kept in the Store,
/// and published with it.
#[derive(Clone, Default)]
pub struct Provenance {
    /// Pulled from a registry; `None` for one generated on this device.
    pub origin: Option<Origin>,
    /// Arguments and results it was tested with, so it can be published.
    pub examples: Vec<Example>,
    /// A proved Cell's Lean program and proof, so whoever pulls it can
    /// check the proof again.
    pub proof: Option<(String, String)>,
}

#[derive(Clone)]
pub struct Origin {
    pub digest: String,
    pub publisher: String,
    /// The publisher's Ed25519 public key, hex.
    pub key: String,
}

#[derive(Clone)]
pub struct Example {
    /// JSON object.
    pub args: String,
    /// JSON the Cell returned.
    pub result: String,
    /// Must a pulled copy return exactly `result`? Otherwise the same
    /// shape (keys and types) will do: a die need not roll the same number.
    pub exact: bool,
}

impl Example {
    pub fn to_json(&self) -> Value {
        json!({
            "args": serde_json::from_str::<Value>(&self.args).unwrap_or(json!({})),
            "result": serde_json::from_str::<Value>(&self.result).unwrap_or(Value::Null),
            "exact": self.exact,
        })
    }

    pub fn from_json(v: &Value) -> Option<Example> {
        Some(Example {
            args: v.get("args").filter(|a| a.is_object())?.to_string(),
            result: v.get("result")?.to_string(),
            exact: v["exact"].as_bool().unwrap_or(false),
        })
    }
}

/// Does the user want registries at all?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Offer what a registry has; the user decides each time, unless they
    /// trust the publisher.
    Ask,
    /// Never ask a registry: everything is generated here.
    Off,
}

/// The user's standing decisions about registries.
pub struct Settings {
    pub mode: Mode,
    /// Publisher keys (hex) whose bundles install without asking. Only a
    /// tap on gen's own screen adds one; anyone may remove one.
    pub trusted: Vec<String>,
}

static mut SETTINGS: Settings = Settings { mode: Mode::Ask, trusted: Vec::new() };

pub fn settings() -> &'static mut Settings {
    // SAFETY: single core, kernel code is not re-entered while it is held.
    unsafe { &mut *(&raw mut SETTINGS) }
}

impl Settings {
    pub fn trusts(&self, key: &str) -> bool {
        self.trusted.iter().any(|k| k == key)
    }
}

/// A bundle that passed every check that can run before the user agrees.
pub struct Candidate {
    pub id: String,
    pub instructions: String,
    pub origin: Origin,
    pub implementation: Implementation,
    pub examples: Vec<Example>,
    /// For a proved Cell: the Lean program and proof, to re-check.
    pub proof: Option<(String, String)>,
}

impl Candidate {
    pub fn kind(&self) -> &'static str {
        match self.implementation {
            Implementation::ProvedCell { .. } => "proved",
            _ => "cell",
        }
    }

    pub fn grants(&self) -> &[String] {
        match &self.implementation {
            Implementation::Cell { grants, .. } => grants,
            _ => &[],
        }
    }
}

/// Canonical JSON: keys sorted, no spaces (serde_json's map is ordered).
/// Python writes the same with `json.dumps(v, sort_keys=True,
/// separators=(",", ":"), ensure_ascii=False)`.
pub fn canonical(value: &Value) -> String {
    value.to_string()
}

/// The part of a bundle the publisher signs.
pub fn signed_body(bundle: &Value) -> Value {
    json!({
        "function": bundle["function"],
        "examples": bundle["examples"],
        "publisher": bundle["publisher"],
    })
}

pub fn digest_of(body: &Value) -> String {
    to_hex(&Sha256::digest(canonical(body).as_bytes()))
}

/// What a publisher signs: the format and the digest.
pub fn signed_message(digest: &str) -> String {
    format!("{FORMAT}:{digest}")
}

/// Short form of a key for screens: the first 16 hex digits.
pub fn fingerprint(key: &str) -> String {
    key.chars().take(16).collect()
}

/// Check a bundle (JSON text) offered for `id`. Nothing runs.
pub fn check(bundle: &str, id: &str) -> Result<Candidate, String> {
    let bundle: Value = serde_json::from_str(bundle).map_err(|e| format!("not JSON: {e}"))?;
    if bundle["format"] != FORMAT {
        return Err(format!("format is not {FORMAT}"));
    }
    let f = bundle.get("function").filter(|f| f.is_object()).ok_or("no function")?;
    if f["id"] != id {
        return Err(format!("it is for {}, not {id}", f["id"]));
    }

    // 1. Integrity and origin. The digest covers everything that is
    // signed: the Function, its examples and who publishes it.
    let digest = digest_of(&signed_body(&bundle));
    if let Some(claimed) = bundle["digest"].as_str() {
        if claimed != digest {
            return Err(String::from("digest does not match the function"));
        }
    }
    let publisher = bundle["publisher"]["name"].as_str().unwrap_or("").to_string();
    let key_hex = bundle["publisher"]["key"].as_str().ok_or("no publisher key")?;
    let key = from_hex(key_hex).and_then(|k| PublicKey::from_slice(&k).ok()).ok_or("bad publisher key")?;
    let signature = bundle["signature"]
        .as_str()
        .and_then(from_hex)
        .and_then(|s| Signature::from_slice(&s).ok())
        .ok_or("bad signature")?;
    key.verify(signed_message(&digest).as_bytes(), &signature)
        .map_err(|_| String::from("the signature does not verify with the publisher's key"))?;
    if publisher.is_empty() || publisher.chars().count() > 40 || publisher.chars().any(char::is_control) {
        return Err(String::from("bad publisher name"));
    }

    // 2. Shape.
    let code = f["code"].as_str().and_then(from_hex).ok_or("no code")?;
    if code.is_empty() || code.len() > CODE_LIMIT {
        return Err(format!("code is {} bytes; a Cell is 1..={CODE_LIMIT} bytes", code.len()));
    }
    let strings = |v: &Value| -> Option<Vec<String>> {
        v.as_array()?.iter().map(|s| s.as_str().map(String::from)).collect()
    };
    let instructions = f["instructions"].as_str().unwrap_or("").to_string();
    if instructions.chars().count() > 600 {
        return Err(String::from("instructions are too long"));
    }
    let mut proof = None;
    let implementation = match f["kind"].as_str() {
        Some("cell") => {
            let grants = strings(&f["grants"]).unwrap_or_default();
            if let Some(g) = grants.iter().find(|g| registry().get(g).is_none() || *g == id) {
                return Err(format!("it wants {g}, which this device does not have"));
            }
            Implementation::Cell { code, grants }
        }
        Some("proved") => {
            let params = strings(&f["params"]).ok_or("no params")?;
            let spec = f.get("spec").filter(|s| s.is_object()).map(Value::to_string).unwrap_or_default();
            let (Some(program), Some(text)) = (bundle["proof"]["program"].as_str(), bundle["proof"]["proof"].as_str()) else {
                return Err(String::from("a proved Cell comes with its program and proof"));
            };
            proof = Some((String::from(program), String::from(text)));
            Implementation::ProvedCell { code, params, spec }
        }
        _ => return Err(String::from("kind is neither cell nor proved")),
    };
    let examples: Vec<Example> = bundle["examples"]
        .as_array()
        .ok_or("no examples")?
        .iter()
        .map(Example::from_json)
        .collect::<Option<Vec<_>>>()
        .ok_or("bad example")?;
    if examples.is_empty() || examples.len() > MAX_EXAMPLES {
        return Err(format!("{} examples; 1..={MAX_EXAMPLES} are needed", examples.len()));
    }
    let examples = examples
        .into_iter()
        .map(|mut e| {
            // A proved Cell is a function of its arguments: always exact.
            e.exact |= matches!(implementation, Implementation::ProvedCell { .. });
            e
        })
        .collect();
    Ok(Candidate {
        id: String::from(id),
        instructions,
        origin: Origin { digest, publisher, key: String::from(key_hex) },
        implementation,
        examples,
        proof,
    })
}

/// Run a candidate's examples in isolation (after the user agreed).
pub fn run_examples(c: &Candidate) -> Result<usize, String> {
    for (i, e) in c.examples.iter().enumerate() {
        let out = match &c.implementation {
            Implementation::Cell { code, grants } => crate::cell::run_function(code, grants, &e.args),
            Implementation::ProvedCell { code, params, .. } => {
                let args = function::proved_args(params, &e.args).map_err(|e| format!("example {}: {e:?}", i + 1))?;
                crate::cell::run_proved(code, &args)
            }
            _ => unreachable!(),
        }
        .map_err(|err| format!("example {} {err}", i + 1))?;
        let got: Value = serde_json::from_str(&out).map_err(|_| format!("example {}: result is not JSON", i + 1))?;
        let want: Value = serde_json::from_str(&e.result).unwrap_or(Value::Null);
        let ok = if e.exact { got == want } else { same_shape(&got, &want) };
        if !ok {
            return Err(format!("example {}: got {got}, expected {}{want}", i + 1, if e.exact { "" } else { "the shape of " }));
        }
    }
    Ok(c.examples.len())
}

/// Same JSON type; objects with the same keys, recursively; arrays whose
/// items all have the shape of the expected first item.
pub fn same_shape(got: &Value, want: &Value) -> bool {
    match (got, want) {
        (Value::Object(g), Value::Object(w)) => {
            g.len() == w.len() && w.iter().all(|(k, wv)| g.get(k).is_some_and(|gv| same_shape(gv, wv)))
        }
        (Value::Array(g), Value::Array(w)) => match w.first() {
            Some(first) => g.iter().all(|gv| same_shape(gv, first)),
            None => true,
        },
        (Value::Number(g), Value::Number(w)) => g.is_i64() == w.is_i64() || g.is_u64() == w.is_u64(),
        (Value::String(_), Value::String(_)) | (Value::Bool(_), Value::Bool(_)) | (Value::Null, Value::Null) => true,
        _ => false,
    }
}

/// Register a checked, agreed and tested candidate.
pub fn install(c: Candidate) {
    crate::println!(
        "gen: registry: installed {} from {} ({}), digest {}",
        c.id,
        c.origin.publisher,
        fingerprint(&c.origin.key),
        &c.origin.digest[..16]
    );
    registry().register(Function {
        id: c.id,
        instructions: if c.instructions.is_empty() { String::from("From a registry.") } else { c.instructions },
        params: Vec::new(),
        returns: Type::Object,
        enabled: true,
        implementation: c.implementation,
        uses: 0,
        last_used: registry().clock,
        provenance: Provenance { origin: Some(c.origin), examples: c.examples, proof: c.proof },
    });
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
        .collect()
}
