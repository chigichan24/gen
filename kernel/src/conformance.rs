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
use crate::appfunctions::{self, Document};
use crate::console::Console;
use crate::function::registry;
use crate::model::HostLink;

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
    let mut renderer = Renderer::new();
    let ops = case["ops"].as_array().cloned().unwrap_or_default();
    ops.iter().map(|op| run_op(op, &mut renderer)).collect()
}

fn run_op(op: &Value, renderer: &mut Renderer) -> Value {
    match op["op"].as_str().unwrap_or("") {
        // Apply messages in order, stopping at the first error, then report
        // every surface.
        "a2ui.process" => {
            let mut error = Value::Null;
            for message in op["messages"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                if let Err(e) = renderer.apply(&message.to_string()) {
                    error = Value::String(e);
                    break;
                }
            }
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
        "appfunctions.export" => json!({ "document": appfunctions::export(registry()).to_json() }),
        "appfunctions.execute" => {
            json!({ "response": appfunctions::execute(appfunctions::index(), registry(), &op["request"]) })
        }
        other => json!({ "error": String::from("unsupported op ") + other }),
    }
}
