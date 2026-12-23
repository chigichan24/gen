//! Device Functions that ship with the core.

use alloc::string::{String, ToString};
use alloc::vec;

use alloc::vec::Vec;

use serde_json::{json, Value};

use crate::function::{registry, Error, Function, Implementation, Param, Registry, Type};
use crate::permission::{self, Entry};
use crate::timer;

pub fn register_all(registry: &mut Registry) {
    registry.register(Function {
        id: String::from("clock#now"),
        instructions: String::from(
            "Returns the date and time, and the time since boot. Takes no arguments. \
             Result: {\"now\": string (YYYY-MM-DD HH:MM weekday), \"zone\": string, \"uptimeMs\": integer}.",
        ),
        params: vec![],
        returns: Type::Object,
        enabled: true,
        implementation: Implementation::Device(|args| {
            if args.trim() != "{}" {
                return Err(Error::InvalidArgument("clock#now takes no arguments"));
            }
            let ms = timer::ticks() * 1000 / timer::TICK_HZ;
            let (now, zone, known) = crate::rtc::local();
            let mut result = json!({ "now": now, "zone": zone, "uptimeMs": ms });
            if !known {
                result["note"] = json!("The clock is not set, so this may be wrong. Tell the user in their language.");
            }
            Ok(result.to_string())
        }),
        uses: 0,
        last_used: 0,
        provenance: Default::default(),
    });
    register_permissions(registry);
    register_registry(registry);
}

/// Settings for Function registries (kernel/src/registry.rs). Every
/// Function a registry offers still needs the user's tap on gen's own
/// screen, unless they trust its publisher, so the model may switch
/// registries on and off and drop trust; it can never add trust.
fn register_registry(target: &mut Registry) {
    let function = |name: &str, instructions: &str, params: Vec<Param>, f: crate::function::DeviceFn| Function {
        id: alloc::format!("registry#{name}"),
        instructions: String::from(instructions),
        params,
        returns: Type::Object,
        enabled: true,
        implementation: Implementation::Device(f),
        uses: 0,
        last_used: 0,
        provenance: Default::default(),
    };
    target.register(function(
        "settings",
        "Whether gen offers Functions from a registry when one is missing, and which publishers the user trusts. \
         Functions it pulled say where they came from. \
         Result: {\"mode\": \"ask\"|\"off\", \"trusted\": [string], \"pulled\": [{\"id\": string, \"publisher\": string}]}.",
        vec![],
        |_| Ok(registry_settings().to_string()),
    ));
    target.register(function(
        "set",
        "Change registry settings. mode \"off\": always build missing Functions here; \"ask\": offer a registry's \
         Function and let the user choose. untrust: a publisher key from registry#settings, or \"all\". \
         Result: same as registry#settings.",
        vec![
            Param { name: "mode", ty: Type::String, required: false, schema: String::new(), description: String::from("\"ask\" or \"off\"") },
            Param { name: "untrust", ty: Type::String, required: false, schema: String::new(), description: String::from("a publisher key, or \"all\"") },
        ],
        |args| {
            use crate::registry::{settings, Mode};
            let v: Value = serde_json::from_str(args).map_err(|_| Error::InvalidArgument("arguments are not a JSON object"))?;
            match v.get("mode").and_then(Value::as_str) {
                Some("off") => settings().mode = Mode::Off,
                Some("ask") => settings().mode = Mode::Ask,
                Some(_) => return Err(Error::InvalidArgument("mode is \"ask\" or \"off\"")),
                None => {}
            }
            match v.get("untrust").and_then(Value::as_str) {
                Some("all") => settings().trusted.clear(),
                Some(key) => settings().trusted.retain(|k| k != key),
                None => {}
            }
            Ok(registry_settings().to_string())
        },
    ));
}

fn registry_settings() -> Value {
    use crate::registry::{settings, Mode};
    let pulled: Vec<Value> = registry()
        .iter()
        .filter_map(|f| f.provenance.origin.as_ref().map(|o| json!({"id": f.id, "publisher": o.publisher, "digest": o.digest})))
        .collect();
    json!({
        "mode": if settings().mode == Mode::Off { "off" } else { "ask" },
        "trusted": settings().trusted,
        "pulled": pulled,
    })
}

fn package_param() -> Vec<Param> {
    vec![Param {
        name: "package",
        ty: Type::String,
        required: true,
        schema: String::new(),
        description: String::from("a package from permissions#list: an app's name, or a server as https://host; \"https\" is the whole network"),
    }]
}

fn package_arg(args: &str) -> Result<String, Error> {
    serde_json::from_str::<Value>(args)
        .ok()
        .and_then(|v| v.get("package").and_then(Value::as_str).map(String::from))
        .ok_or(Error::InvalidArgument("takes {\"package\": string}"))
}

/// The permission Functions (kernel/src/permission.rs). The model can list
/// and revoke, and ask the user again; only the user can allow, by tapping
/// the prompt gen draws itself.
fn register_permissions(target: &mut Registry) {
    let function = |name: &str, instructions: &str, params: Vec<Param>, f: crate::function::DeviceFn| Function {
        id: alloc::format!("{}#{name}", permission::PERMISSIONS),
        instructions: String::from(instructions),
        params,
        returns: Type::Object,
        enabled: true,
        implementation: Implementation::Device(f),
        uses: 0,
        last_used: 0,
        provenance: Default::default(),
    };
    target.register(function(
        "list",
        "What the user allows each app, sensor and server (https://host) to do. They are used only once the user allows them; \
         gen asks them on its own screen the first time. \
         Result: {\"apps\": [{\"package\": string, \"state\": \"allowed\"|\"denied\"|\"ask\"}]}.",
        vec![],
        |_| {
            let r = registry();
            let mut packages: Vec<String> = Vec::new();
            for f in r.iter() {
                let (package, kind) = Registry::subject(f, "{}");
                if permission::asks_first(kind) && !packages.contains(&package) {
                    packages.push(package);
                }
            }
            // Servers the user answered for (kernel/src/https.rs).
            for entry in [Entry::Allowed, Entry::Once, Entry::Denied] {
                packages.extend(r.permissions.with(entry).into_iter().filter(|p| crate::https::is_origin(p)));
            }
            let apps: Vec<Value> = packages
                .iter()
                .map(|p| {
                    let state = match r.permissions.entry(p) {
                        Entry::Allowed => "allowed",
                        Entry::Once => "allowed this time",
                        Entry::Denied => "denied",
                        Entry::Unset => "ask",
                    };
                    json!({ "package": p, "state": state })
                })
                .collect();
            Ok(json!({ "apps": apps }).to_string())
        },
    ));
    target.register(function(
        "revoke",
        "Take back what the user allowed an app (or a generated package): its \
         Functions are denied from the next call on, until the user allows it again. \
         Use it when the user asks to stop an app. Result: {\"package\": string, \"state\": \"denied\"}.",
        package_param(),
        |args| {
            let package = package_arg(args)?;
            if package == permission::PERMISSIONS {
                return Err(Error::InvalidArgument("the permissions package cannot be revoked"));
            }
            registry().permissions.revoke(&package);
            crate::println!("gen: permissions: {package} revoked");
            Ok(json!({ "package": package, "state": "denied" }).to_string())
        },
    ));
    target.register(function(
        "ask",
        "Ask the user again whether an app may run, for example after they \
         denied it and now want it. gen shows its own prompt; you cannot answer it. \
         Result: {\"package\": string, \"answer\": \"allowed\"|\"allowed this time\"|\"denied\"}.",
        package_param(),
        // The Generator handles this call itself, since it needs the
        // screen. Anyone else (a Cell) only gets this refusal.
        |_| Err(Error::InvalidArgument("only the Generator can ask the user")),
    ));
}
