//! Conformance mode: run compatibility cases served by the host.
//!
//! Built only with `--features conformance`. The kernel boots as usual up to
//! the Function registry, then asks `tools/conformance.py` for cases over the
//! host link, runs each one, and sends back what it observed. It never grades
//! anything: the host compares observations with the expected results. See
//! `docs/compatibility.md`.
//!
//! Wire format, one JSON line each way:
//!   kernel: {"type": "conformance.next", "result": <previous result or null>}
//!   host:   {"type": "case", "case": {"name": ..., "ops": [...]}} or {"type": "done"}
//! A result is {"name": ..., "observed": [one value per op]}.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::{json, Value};

use crate::a2ui::Renderer;
use crate::a2ui_process::{Catalog, Validation};
use crate::appfunctions::{self, Document};
use crate::console::Console;
use crate::function::{registry, Implementation};
use crate::model::HostLink;
use crate::permission::{self, Policy};

/// The heap never frees, so stop and let the host reboot us before it fills.
const HEAP_BUDGET: usize = 12 * 1024 * 1024;

/// Run every case the host serves, then leave QEMU. Does not return.
pub fn boot() {
    match Console::init() {
        Some(console) => run(console),
        None => crate::println!("conformance: no host link (virtio-console)"),
    }
    crate::exit_qemu(0);
}

fn run(console: Console) {
    let link = HostLink::new(console);
    let mut result = Value::Null;
    loop {
        let request = json!({ "type": "conformance.next", "result": result });
        let reply = match link.borrow_mut().request(request) {
            Ok(reply) => reply,
            Err(e) => {
                crate::println!("conformance: host link failed: {e}");
                return;
            }
        };
        if reply["type"] != "case" {
            crate::println!("conformance: done");
            return;
        }
        let case = &reply["case"];
        result = json!({ "name": case["name"], "observed": run_case(case) });
        if crate::heap::used() > HEAP_BUDGET {
            // Hand in the last result, then ask for a reboot.
            let _ = link.borrow_mut().request(json!({ "type": "conformance.reboot", "result": result }));
            crate::println!("conformance: heap budget used, rebooting");
            return;
        }
    }
}

fn run_case(case: &Value) -> Vec<Value> {
    // Every case starts with no permission decisions, as on a new device.
    registry().permissions = Policy::new();
    crate::signals::clear();
    let mut renderer = Renderer::new();
    let ops = case["ops"].as_array().cloned().unwrap_or_default();
    ops.iter().map(|op| run_op(op, &mut renderer)).collect()
}

fn run_op(op: &Value, renderer: &mut Renderer) -> Value {
    match op["op"].as_str().unwrap_or("") {
        // Catalogs and validation rules for the rest of the case.
        "a2ui.configure" => {
            let catalogs = op["catalogs"].as_array().map(|list| list.iter().map(catalog).collect());
            renderer.configure(catalogs, validation(&op["validation"]));
            json!({ "configured": true })
        }
        // Apply a payload (one message, a list, or a wrapper), then report
        // every surface. A `validation` here applies to this payload only.
        "a2ui.process" => {
            let saved = renderer.validation;
            if op.get("validation").is_some() {
                renderer.validation = validation(&op["validation"]);
            }
            let error = match renderer.apply(&op["messages"].to_string()) {
                Ok(()) => Value::Null,
                Err(e) => Value::String(e),
            };
            renderer.validation = saved;
            json!({ "error": error, "surfaces": renderer.state() })
        }
        "appfunctions.roundtrip" => match Document::from_json(&op["document"]) {
            Ok(doc) => json!({ "document": doc.to_json() }),
            Err(e) => json!({ "error": e }),
        },
        "appfunctions.import" => match Document::from_json(&op["document"]) {
            Ok(doc) => {
                appfunctions::index().import(&doc);
                json!({ "imported": doc.appfunction.len() })
            }
            Err(e) => json!({ "error": e }),
        },
        // Metadata described the way the model reads an app's Functions.
        "appfunctions.describe" => match Document::from_json(&op["document"]) {
            Ok(doc) => {
                let components = doc.components.as_ref();
                let lines: Vec<Value> = doc
                    .appfunction
                    .iter()
                    .map(|f| {
                        let params: Vec<String> = f
                            .parameters
                            .iter()
                            .map(|p| alloc::format!("{}: {}", p.name, appfunctions::type_text(&p.data_type_metadata, components)))
                            .collect();
                        let returns = appfunctions::type_text(&f.response.value_type, components);
                        Value::String(alloc::format!("{}({}) -> {returns}", f.id, params.join(", ")))
                    })
                    .collect();
                json!({ "functions": lines })
            }
            Err(e) => json!({ "error": e }),
        },
        "appfunctions.export" => json!({ "document": appfunctions::export(registry()).to_json() }),
        "appfunctions.execute" => {
            json!({ "response": appfunctions::execute(appfunctions::index(), registry(), &op["request"]) })
        }
        // What gen registered from the external provider.
        "provider.functions" => Value::Array(
            registry()
                .iter()
                .filter_map(|f| match &f.implementation {
                    Implementation::External { package } => Some(json!({
                        "id": f.id,
                        "package": package,
                        "enabled": f.enabled,
                        "params": f.params.iter().map(|p| json!({
                            "name": p.name, "type": alloc::format!("{:?}", p.ty), "required": p.required,
                        })).collect::<Vec<_>>(),
                        "returns": alloc::format!("{:?}", f.returns),
                    })),
                    _ => None,
                })
                .collect(),
        ),
        // The Function list the model is given, one line per Function.
        "generator.functions" => Value::Array(
            crate::generator::function_list().lines().map(|l| Value::String(String::from(l))).collect(),
        ),
        // Call a Function the way the Generator does, by id alone.
        "function.call" => match registry().call(op["id"].as_str().unwrap_or(""), &op["args"].to_string()) {
            Ok(result) => json!({ "result": serde_json::from_str::<Value>(&result).unwrap_or(Value::String(result)) }),
            Err(e) => json!({ "error": alloc::format!("{e:?}") }),
        },
        // A tap on a surface, as the Generator turns it into a permission
        // answer for `package` (the package the prompt asks about).
        "permissions.tap" => {
            let package = String::from(op["package"].as_str().unwrap_or(""));
            match permission::answer(op["surfaceId"].as_str().unwrap_or(""), op["action"].as_str().unwrap_or(""), package) {
                Some(answer) => {
                    registry().permissions.record(answer);
                    json!({ "answer": true })
                }
                None => json!({ "answer": false }),
            }
        }
        // A notification comes in, as with `adb shell notify APP TEXT`.
        "notifications.post" => json!({ "id": crate::signals::post(
            op["app"].as_str().unwrap_or(""),
            op["text"].as_str().unwrap_or(""),
        ) }),
        // The user taps "Allow" on gen's prompt for `package`.
        "user.allow" => {
            let package = String::from(op["package"].as_str().unwrap_or(""));
            let answer = permission::answer(permission::SYSTEM_SURFACE, permission::ALLOW, package);
            registry().permissions.record(answer.expect("a tap on the system surface is an answer"));
            json!({ "allowed": true })
        }
        // The screen answered the user's request: "only this time" ends.
        "permissions.end_request" => {
            registry().permissions.end_request();
            json!({ "ended": true })
        }
        // What the Generator would ask the user before calling `id`.
        "permissions.to_ask" => json!({ "ask": registry().to_ask(op["id"].as_str().unwrap_or(""), &op["args"].to_string()) }),
        // A model reply, applied the way the Generator applies it: the
        // surfaces afterwards and the Function calls it asked for.
        "generator.reply" => {
            let calls = crate::generator::apply_reply(op["reply"].as_str().unwrap_or(""), renderer);
            let state = renderer.state();
            let ids: Vec<Value> =
                state.as_object().map(|m| m.keys().map(|k| Value::String(k.clone())).collect()).unwrap_or_default();
            json!({ "surfaces": ids, "calls": calls.len() })
        }
        // A Cell granted `grants` calls `id` (cells_builtin::relay).
        "cell.call" => {
            let grants: Vec<String> = op["grants"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default();
            match crate::cell::run_function(crate::cells_builtin::relay(), &grants, op["id"].as_str().unwrap_or("")) {
                Ok(result) => json!({ "result": serde_json::from_str::<Value>(&result).unwrap_or(Value::String(result)) }),
                Err(e) => json!({ "error": alloc::format!("{e}") }),
            }
        }
        // A registry's bundle for `id`, checked as on a function fault
        // (kernel/src/registry.rs); with "pull", also run its examples and
        // install it, as after the user's "Use it".
        "registry.check" | "registry.pull" => {
            let id = op["id"].as_str().unwrap_or("");
            match crate::registry::check(&op["bundle"].to_string(), id) {
                Err(why) => json!({ "refused": why }),
                Ok(c) if op["op"] == "registry.check" => json!({ "ok": {
                    "publisher": c.origin.publisher, "kind": c.kind(), "digest": c.origin.digest,
                    "examples": c.examples.len(), "grants": c.grants(),
                }}),
                Ok(c) => match crate::registry::run_examples(&c) {
                    Err(why) => json!({ "refused": why }),
                    Ok(_) => {
                        crate::registry::install(c);
                        json!({ "installed": id })
                    }
                },
            }
        }
        other => json!({ "error": String::from("unsupported op ") + other }),
    }
}

/// `{catalogId, protocolVersion, basic: "full"|"components"}` names the
/// built-in Basic Catalog; `{catalogId, protocolVersion, doc}` is inline.
fn catalog(spec: &Value) -> Catalog {
    let id = spec["catalogId"].as_str().unwrap_or("");
    let version = String::from(spec["protocolVersion"].as_str().unwrap_or("1.0"));
    match spec["basic"].as_str() {
        Some(part) => {
            let mut c = Catalog::basic(id, part == "full");
            c.version = version;
            c
        }
        None => Catalog { id: String::from(id), version, doc: spec.get("doc").cloned().unwrap_or(json!({})) },
    }
}

fn validation(spec: &Value) -> Option<Validation> {
    let flag = |name: &str| spec[name].as_bool().unwrap_or(false);
    spec.is_object().then(|| Validation {
        allow_orphans: flag("allowOrphanComponents"),
        allow_dangling: flag("allowDanglingReferences"),
        allow_missing_root: flag("allowMissingRoot"),
        allow_unknown_elements: flag("allowUnknownElements"),
    })
}
