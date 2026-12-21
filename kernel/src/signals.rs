//! Signals gen may observe without being asked: for now, notifications.
//!
//! Notifications come in from outside (on the debug bridge, `adb shell
//! notify APP TEXT`; later from the Android guest's apps) and wait in a
//! small inbox. The `notifications` package is a sensor
//! (`permission::Kind::Sensor`): nobody reads the inbox, neither the model
//! nor a Cell nor gen's own anticipation, until the user allowed it on
//! gen's prompt. `notifications#list` is the only way in.
//!
//! The Generator's anticipation (kernel/src/anticipate.rs) reads the new
//! ones once, through that Function, and may propose an Intent.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use serde_json::{json, Value};

use crate::anticipate::Signal;
use crate::function::{Error, Function, Implementation, Param, Registry, Type};
use crate::timer;

pub const PACKAGE: &str = "notifications";
pub const LIST: &str = "notifications#list";
/// The newest notifications kept; older ones are dropped.
const KEEP: usize = 16;
const MAX_APP_CHARS: usize = 40;
const MAX_TEXT_CHARS: usize = 200;

struct Notification {
    id: u64,
    app: String,
    text: String,
    /// Uptime in ticks when it came in.
    at: u64,
}

struct Inbox {
    items: VecDeque<Notification>,
    /// The id of the newest notification so far; ids start at 1.
    last: u64,
    /// Every notification up to this id has been anticipated on.
    considered: u64,
}

static mut INBOX: Inbox = Inbox { items: VecDeque::new(), last: 0, considered: 0 };

fn inbox() -> &'static mut Inbox {
    // SAFETY: only the boot core runs kernel code, never re-entrantly.
    unsafe { &mut *(&raw mut INBOX) }
}

/// `text` on one line, at most `max` characters.
fn clean(text: &str, max: usize) -> String {
    let one_line: String = text.trim().chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    one_line.chars().take(max).collect()
}

/// A notification came in. Returns its id.
pub fn post(app: &str, text: &str) -> u64 {
    let inbox = inbox();
    inbox.last += 1;
    inbox.items.push_back(Notification {
        id: inbox.last,
        app: clean(app, MAX_APP_CHARS),
        text: clean(text, MAX_TEXT_CHARS),
        at: timer::ticks(),
    });
    while inbox.items.len() > KEEP {
        inbox.items.pop_front();
    }
    crate::println!("gen: notification {} from {}", inbox.last, app);
    inbox.last
}

/// Has a notification come in that gen has not anticipated on yet?
pub fn fresh() -> bool {
    let inbox = inbox();
    inbox.last > inbox.considered
}

/// The id anticipation has read up to.
pub fn considered() -> u64 {
    inbox().considered
}

/// Anticipation is done with every notification so far, read or not.
pub fn consider_all() {
    let inbox = inbox();
    inbox.considered = inbox.last;
}

/// The apps and texts of the new notifications, for gen's own use only
/// (such as the language of its prompt). Never hand them on: the model
/// and Cells read the inbox through `notifications#list`.
pub fn fresh_texts() -> Vec<String> {
    let inbox = inbox();
    inbox.items.iter().filter(|n| n.id > inbox.considered).map(|n| format!("{} {}", n.app, n.text)).collect()
}

/// Anticipation could not finish: the notifications after `id` are new
/// again for its next look.
pub fn reconsider(id: u64) {
    let inbox = inbox();
    inbox.considered = inbox.considered.min(id);
}

/// Forget everything, as on a new device (the conformance suite).
#[cfg_attr(not(feature = "conformance"), allow(dead_code))]
pub fn clear() {
    let inbox = inbox();
    inbox.items.clear();
    inbox.last = 0;
    inbox.considered = 0;
}

/// The signals in a `notifications#list` result.
pub fn signals(result: &str) -> Vec<Signal> {
    let value: Value = serde_json::from_str(result).unwrap_or(Value::Null);
    value["notifications"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            Some(Signal {
                id: n["id"].as_u64()?,
                source: String::from(PACKAGE),
                from: n["app"].as_str()?.to_string(),
                text: n["text"].as_str()?.to_string(),
                age_seconds: n["ageSeconds"].as_u64().unwrap_or(0),
            })
        })
        .collect()
}

fn list(args: &str) -> Result<String, Error> {
    let args: Value = serde_json::from_str(args)
        .ok()
        .filter(Value::is_object)
        .ok_or(Error::InvalidArgument("notifications#list takes an object"))?;
    let since = match args.get("since") {
        None | Some(Value::Null) => 0,
        Some(v) => v.as_u64().ok_or(Error::InvalidArgument("since is a notification id, an integer"))?,
    };
    let now = timer::ticks();
    let items: Vec<Value> = inbox()
        .items
        .iter()
        .filter(|n| n.id > since)
        .map(|n| {
            json!({
                "id": n.id,
                "app": n.app,
                "text": n.text,
                "ageSeconds": now.saturating_sub(n.at) / timer::TICK_HZ,
            })
        })
        .collect();
    Ok(json!({ "notifications": items }).to_string())
}

pub fn register(registry: &mut Registry) {
    registry.register(Function {
        id: String::from(LIST),
        instructions: format!(
            "The notifications that came in, oldest first (the newest {KEEP}). \
             Result: {{\"notifications\": [{{\"id\": int, \"app\": string, \"text\": string, \"ageSeconds\": int}}]}}."
        ),
        params: vec![Param {
            name: "since",
            ty: Type::Int,
            required: false,
            schema: String::new(),
            description: String::from("only notifications with a larger id"),
        }],
        returns: Type::Object,
        enabled: true,
        implementation: Implementation::Device(list),
        uses: 0,
        last_used: 0,
        provenance: Default::default(),
    });
}
