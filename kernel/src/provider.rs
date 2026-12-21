//! External providers: AppFunctions that run outside gen.
//!
//! An external provider holds Functions that gen did not generate, such as
//! the AppFunctions of existing Android apps running in an isolated guest.
//! gen talks to it over its own link, the second virtio-console, with the
//! `gen-provider/1` protocol: one JSON line each way, one request at a time,
//! each reply carrying the request's `id`.
//!
//!   gen:      {"type": "hello", "protocol": "gen-provider/1"}
//!   provider: {"type": "hello", "protocol": "gen-provider/1", "provider": name}
//!   gen:      {"type": "list"}
//!   provider: {"type": "list", "packages": [{"packageName": ..., "document": ...}]}
//!   gen:      {"type": "execute", "request": ExecuteAppFunctionRequest}
//!   provider: {"type": "execute", "response": ExecuteAppFunctionResponse
//!                                            or {"errorCode", "errorMessage"}}
//!   provider: {"type": "error", "error": text}  (the request itself failed)
//!
//! A provider that also forwards its apps' notifications says so in its
//! hello (`"notifications": true`); gen then asks while idle:
//!
//!   gen:      {"type": "notifications"}            (first: where things stand)
//!   gen:      {"type": "notifications", "since": cursor}
//!   provider: {"type": "notifications", "cursor": n,
//!              "notifications": [{"seq": n, "app": package, "title": text, "text": text}]}
//!
//! The first answer gives only the cursor, so what was there before gen
//! asked is never proposed from. Each later answer holds the notifications
//! posted or changed after `since`. They go to gen's inbox
//! (kernel/src/signals.rs), which only the user's permission opens; while
//! the user has denied notifications, gen does not ask at all.
//!
//! A `document` is AppFunctions metadata in the JSON form of
//! `app_functions_v2.xml` (see `appfunctions`). The full definition, and why
//! the provider sits outside gen, is in `docs/providers.md`.
//!
//! The provider is optional. Without the link, or if it does not answer the
//! hello, gen runs exactly as before.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use serde_json::{json, Value};

use crate::appfunctions::{self, code, Document, RETURN_VALUE};
use crate::console::Console;
use crate::function::{Error, Function, Implementation, Param, Registry};
use crate::model::HostLink;
use crate::timer::TICK_HZ;

pub const PROTOCOL: &str = "gen-provider/1";

/// How long a provider may take to answer each kind of request.
const HELLO_TICKS: u64 = 2 * TICK_HZ;
const LIST_TICKS: u64 = 10 * TICK_HZ;
/// A provider in a guest under gen's hypervisor runs emulated on QEMU, many
/// times slower than on hardware: listing gets longer there.
const GUEST_LIST_TICKS: u64 = 60 * TICK_HZ;
const EXECUTE_TICKS: u64 = 30 * TICK_HZ;
/// The first call of an app in an emulated guest starts its process and
/// verifies its code as it runs, which took about a minute on QEMU.
const GUEST_EXECUTE_TICKS: u64 = 120 * TICK_HZ;
/// How long gen waits at boot for a guest provider's first hello before
/// it goes on and keeps asking while idle. On QEMU the small Linux guest
/// answers within this (tests count on it); on the Pixel 8 the Android
/// guest needs minutes, and the phone's USB (adb) only comes up after
/// this wait, so it is short there.
#[cfg(not(feature = "board-pixel8"))]
const GUEST_BOOT_TICKS: u64 = 60 * TICK_HZ;
/// On the Pixel 8 the guest is Android, which takes far longer than any
/// wait worth making here: gen boots on and asks while idle (`poll`).
#[cfg(feature = "board-pixel8")]
const GUEST_BOOT_TICKS: u64 = 0;

struct Provider {
    name: String,
    link: Rc<RefCell<HostLink>>,
    /// Runs in a guest under gen's hypervisor (slower deadlines).
    guest: bool,
    /// Forwards its apps' notifications.
    notifications: bool,
}

/// Where gen is in a provider's notifications.
struct Feed {
    /// The provider's cursor; `None` until the first answer.
    cursor: Option<u64>,
    /// A request sent and not answered yet, and when to give up on it.
    waiting: Option<(u64, u64)>,
    /// When to ask next.
    next: u64,
}

static mut FEED: Feed = Feed { cursor: None, waiting: None, next: 0 };

/// How often gen asks for notifications while idle, and how long it waits.
const FEED_EVERY_TICKS: u64 = 3 * TICK_HZ;
const FEED_WAIT_TICKS: u64 = 20 * TICK_HZ;

static mut PROVIDER: Option<Provider> = None;

fn provider() -> Option<&'static mut Provider> {
    // SAFETY: only the boot core runs kernel code, never re-entrantly.
    unsafe { (*(&raw mut PROVIDER)).as_mut() }
}

/// A guest provider that did not answer by its boot deadline: gen keeps
/// saying hello, every `GUEST_RETRY_TICKS`, while it is idle (`poll`).
struct Pending {
    link: Rc<RefCell<HostLink>>,
    hello: u64,
    next: u64,
}

/// How often gen says hello again to a guest provider that is not up yet.
#[cfg(not(feature = "board-pixel8"))]
const GUEST_RETRY_TICKS: u64 = 10 * TICK_HZ;
#[cfg(feature = "board-pixel8")]
const GUEST_RETRY_TICKS: u64 = 2 * TICK_HZ;

static mut PENDING: Option<Pending> = None;

fn hello() -> Value {
    json!({ "type": "hello", "protocol": PROTOCOL })
}

/// Connect to the provider on the second console, if there is one, and
/// register its Functions. Returns how many were registered.
pub fn attach(registry: &mut Registry) -> usize {
    let guest_link = crate::guest::take();
    let guest = guest_link.is_some();
    let (link, hello) = if let Some(guest) = guest_link {
        // A guest under gen's own hypervisor (docs/hypervisor.md). It needs
        // time to boot first, and nothing tells gen when its provider has
        // opened the link, so the hello is repeated until the guest's boot
        // deadline, and after it while gen is idle (`poll`).
        let link = HostLink::over(Box::new(guest));
        let deadline = crate::timer::ticks() + GUEST_BOOT_TICKS;
        let hello = loop {
            if GUEST_BOOT_TICKS == 0 {
                break Err(String::from("not waiting at boot"));
            }
            let hello = link.borrow_mut().request_within(hello(), Some(HELLO_TICKS));
            if hello.is_ok() || crate::timer::ticks() >= deadline {
                break hello;
            }
        };
        if hello.is_err() {
            crate::println!("gen: guest provider not up yet; asking again while idle");
            let id = link.borrow_mut().send(self::hello());
            let next = crate::timer::ticks() + GUEST_RETRY_TICKS;
            // SAFETY: as in `provider`.
            unsafe { *(&raw mut PENDING) = Some(Pending { link, hello: id, next }) };
            return 0;
        }
        (link, hello)
    } else {
        let Some(console) = Console::init_nth(1) else {
            return 0;
        };
        let link = HostLink::new(console);
        let hello = link.borrow_mut().request_within(hello(), Some(HELLO_TICKS));
        (link, hello)
    };
    finish(link, hello, registry, guest)
}

/// gen is idle: if a guest provider is still booting, see whether it has
/// answered, and say hello again now and then. Never waits, except to list
/// the Functions of a provider that has just answered.
pub fn poll() {
    // SAFETY: as in `provider`; never called re-entrantly (the guest runs
    // inside, but gen's own code does not).
    let Some(pending) = (unsafe { (*(&raw mut PENDING)).as_mut() }) else { return };
    let reply = pending.link.borrow_mut().poll(pending.hello);
    match reply {
        Some(Ok(reply)) => {
            // SAFETY: as above.
            let pending = unsafe { (*(&raw mut PENDING)).take() }.expect("pending");
            let count = finish(pending.link, Ok(reply), crate::function::registry(), true);
            if count > 0 {
                crate::println!("gen: the guest's AppFunctions are ready");
            }
        }
        _ if crate::timer::ticks() >= pending.next => {
            pending.hello = pending.link.borrow_mut().send(hello());
            pending.next = crate::timer::ticks() + GUEST_RETRY_TICKS;
        }
        _ => {}
    }
}

/// The provider answered `hello`: list its Functions and register them.
fn finish(link: Rc<RefCell<HostLink>>, hello: Result<Value, String>, registry: &mut Registry, guest: bool) -> usize {
    let list_ticks = if guest { GUEST_LIST_TICKS } else { LIST_TICKS };
    let notifications = hello.as_ref().is_ok_and(|reply| reply["notifications"] == true);
    let name = match hello {
        Ok(reply) if reply["protocol"] == PROTOCOL => String::from(reply["provider"].as_str().unwrap_or("unnamed")),
        Ok(reply) => {
            crate::println!("gen: provider speaks {}, not {PROTOCOL}; ignoring it", reply["protocol"]);
            return 0;
        }
        Err(e) => {
            crate::println!("gen: provider link present but no provider: {e}");
            return 0;
        }
    };
    let packages = match link.borrow_mut().request_within(json!({ "type": "list" }), Some(list_ticks)) {
        Ok(reply) => reply["packages"].as_array().cloned().unwrap_or_default(),
        Err(e) => {
            crate::println!("gen: provider {name}: list failed: {e}");
            return 0;
        }
    };
    let mut count = 0;
    for entry in &packages {
        let package = entry["packageName"].as_str().unwrap_or("");
        match functions(package, &entry["document"], registry) {
            Ok(functions) => {
                for f in functions {
                    registry.register(f);
                    count += 1;
                }
            }
            Err(e) => crate::println!("gen: provider {name}: skipping package {package}: {e}"),
        }
    }
    crate::println!("gen: provider {name}: {count} AppFunctions from {} packages", packages.len());
    if notifications {
        crate::println!("gen: provider {name} forwards its apps' notifications");
    }
    // SAFETY: as in `provider`; set once at boot.
    unsafe { *(&raw mut PROVIDER) = Some(Provider { name, link, guest, notifications }) };
    count
}

/// The Functions a package declares, checked like any AppFunctions
/// metadata. A Function whose id gen already has is left out: what gen
/// already holds is never replaced from outside.
fn functions(package: &str, document: &Value, registry: &Registry) -> Result<Vec<Function>, String> {
    if package.is_empty() || package == appfunctions::PACKAGE {
        return Err(String::from("not a package name an app may use"));
    }
    let doc = Document::from_json(document)?;
    let components = doc.components.as_ref();
    Ok(doc
        .appfunction
        .iter()
        .filter(|f| registry.get(&f.id).is_none())
        .map(|f| Function {
            id: f.id.clone(),
            instructions: instructions(f, components),
            params: f
                .parameters
                .iter()
                .map(|p| Param {
                    // Names live as long as the kernel; the heap never frees.
                    name: p.name.clone().leak(),
                    ty: appfunctions::gen_type(&p.data_type_metadata.kind),
                    required: p.is_required == "true",
                    schema: appfunctions::type_text(&p.data_type_metadata, components),
                    description: p.description.clone().unwrap_or_default(),
                })
                .collect(),
            returns: appfunctions::gen_type(&f.response.value_type.kind),
            enabled: f.enabled_by_default.as_deref() != Some("false"),
            implementation: Implementation::External { package: String::from(package) },
            uses: 0,
            last_used: 0,
            provenance: Default::default(),
        })
        .collect())
}

/// The app's description of a Function, and what it returns, for the model.
fn instructions(f: &appfunctions::AppFunction, components: Option<&appfunctions::Components>) -> String {
    let returns = appfunctions::type_text(&f.response.value_type, components);
    let description = f.description.as_deref().unwrap_or("").trim_end();
    let returned = match f.response.description.as_deref() {
        Some(d) if !d.is_empty() => alloc::format!("Returns {returns}: {d}"),
        _ => alloc::format!("Returns {returns}."),
    };
    if description.is_empty() { returned } else { alloc::format!("{description} {returned}") }
}

/// gen is idle: ask the provider for new notifications now and then, and
/// put what came into the inbox. Never waits. Does nothing while the user
/// has denied notifications.
pub fn poll_notifications() {
    let Some(provider) = provider().filter(|p| p.notifications) else { return };
    let package = String::from(crate::signals::PACKAGE);
    if crate::function::registry().permissions.entry(&package) == crate::permission::Entry::Denied {
        return;
    }
    // SAFETY: as in `provider`.
    let feed = unsafe { &mut *(&raw mut FEED) };
    let now = crate::timer::ticks();
    if let Some((id, give_up)) = feed.waiting {
        match provider.link.borrow_mut().poll(id) {
            Some(Ok(reply)) => {
                feed.waiting = None;
                for n in reply["notifications"].as_array().into_iter().flatten() {
                    let app = n["app"].as_str().unwrap_or("");
                    let text = match (n["title"].as_str().unwrap_or(""), n["text"].as_str().unwrap_or("")) {
                        ("", text) => String::from(text),
                        (title, "") => String::from(title),
                        (title, text) => format!("{title}: {text}"),
                    };
                    if !app.is_empty() && !text.is_empty() {
                        crate::signals::post(app, &text);
                    }
                }
                feed.cursor = reply["cursor"].as_u64().or(feed.cursor);
            }
            Some(Err(e)) => {
                crate::println!("gen: provider {}: notifications: {e}", provider.name);
                feed.waiting = None;
            }
            None if now >= give_up => feed.waiting = None,
            None => {}
        }
        return;
    }
    if now < feed.next {
        return;
    }
    feed.next = now + FEED_EVERY_TICKS;
    let request = match feed.cursor {
        Some(since) => json!({ "type": "notifications", "since": since }),
        None => json!({ "type": "notifications" }),
    };
    let id = provider.link.borrow_mut().send(request);
    feed.waiting = Some((id, now + FEED_WAIT_TICKS));
}

/// One line on the external provider, for the debug bridge.
pub fn status() -> String {
    // SAFETY: as in `provider`.
    let pending = unsafe { (*(&raw const PENDING)).is_some() };
    match provider() {
        Some(p) => format!("provider: {}{}, attached", p.name, if p.guest { " (in the guest)" } else { "" }),
        None if pending => String::from("provider: in the guest, not up yet (gen says hello every few seconds)"),
        None => String::from("provider: none"),
    }
}

/// Execute `id` in `package` on the provider. `args` is a JSON object.
pub fn call(package: &str, id: &str, args: &str) -> Result<String, Error> {
    let provider = provider().ok_or(Error::NotFound)?;
    let parameters: Value =
        serde_json::from_str(args).map_err(|_| Error::InvalidArgument("arguments are not a JSON object"))?;
    if !parameters.is_object() {
        return Err(Error::InvalidArgument("arguments are not a JSON object"));
    }
    let request = json!({
        "type": "execute",
        "request": { "targetPackageName": package, "functionIdentifier": id, "parameters": parameters },
    });
    let reply = provider
        .link
        .borrow_mut()
        .request_within(request, Some(if provider.guest { GUEST_EXECUTE_TICKS } else { EXECUTE_TICKS }))
        .map_err(|e| unknown(&provider.name, &e))?;
    response(&reply["response"]).map_err(|e| match e {
        Ok(error) => error,
        Err(why) => unknown(&provider.name, &why),
    })
}

/// Read an `ExecuteAppFunctionResponse` or an `AppFunctionException`.
/// The inner `Err` is a reply that is neither.
fn response(response: &Value) -> Result<String, Result<Error, String>> {
    let Some(fields) = response.as_object() else {
        return Err(Err(String::from("the reply has no response object")));
    };
    if let Some(value) = fields.get(RETURN_VALUE).filter(|_| fields.len() == 1) {
        return Ok(value.to_string());
    }
    match (fields.get("errorCode").and_then(Value::as_u64), fields.get("errorMessage")) {
        (Some(code), message) => Err(Ok(Error::App {
            code: u32::try_from(code).unwrap_or(code::APP_UNKNOWN_ERROR),
            message: String::from(message.and_then(Value::as_str).unwrap_or("")),
        })),
        _ => Err(Err(String::from("the response is neither a result nor an error"))),
    }
}

/// A failure of the provider itself, not of the app.
fn unknown(name: &str, why: &str) -> Error {
    Error::App { code: code::APP_UNKNOWN_ERROR, message: alloc::format!("provider {name}: {why}") }
}
