//! Device Functions that ship with the core.

use alloc::format;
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
            "Returns the time since boot. Takes no arguments. \
             Result: {\"uptimeMs\": integer}.",
        ),
        params: vec![],
        returns: Type::Object,
        enabled: true,
        implementation: Implementation::Device(|args| {
            if args.trim() != "{}" {
                return Err(Error::InvalidArgument("clock#now takes no arguments"));
            }
            let ms = timer::ticks() * 1000 / timer::TICK_HZ;
            Ok(format!("{{\"uptimeMs\":{ms}}}"))
        }),
        uses: 0,
        last_used: 0,
    });
    register_permissions(registry);
}

fn package_param() -> Vec<Param> {
    vec![Param {
        name: "package",
        ty: Type::String,
        required: true,
        schema: String::new(),
        description: String::from("an app's package name, as in permissions#list"),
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
    };
    target.register(function(
        "list",
        "What the user allows each app to do. Apps run only once the user allows them; \
         gen asks them on its own screen the first time. \
         Result: {\"apps\": [{\"package\": string, \"state\": \"allowed\"|\"denied\"|\"ask\"}]}.",
        vec![],
        |_| {
            let r = registry();
            let mut packages: Vec<String> = Vec::new();
            for f in r.iter() {
                let (package, kind) = Registry::subject(f);
                if permission::asks_first(kind) && !packages.contains(&package) {
                    packages.push(package);
                }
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
