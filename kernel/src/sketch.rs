//! Sketches: how a small model describes a screen.
//!
//! A2UI is JSON with ids that refer to each other. A large model writes it
//! without mistakes; one of two billion parameters does not, and a screen
//! takes it hundreds of tokens. So the on-device model writes a few lines
//! of Markdown, which such models know best, and gen turns them into A2UI:
//!
//! ```text
//! # Push-ups
//! 3
//! [+1](add count=3)
//! ```
//!
//! A Function call is one line, `@package#name {"key": value}`. Everything
//! behind this module sees only A2UI and `callFunction`, whichever model
//! wrote the screen. This module is pure (tests in `verify/`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::{json, Map, Value};

/// More lines than fit on the screen are dropped.
pub const MAX_LINES: usize = 18;

/// What the model is told; `functions` is the Generator's list.
pub fn system_prompt(functions: &str) -> String {
    PROMPT.replace("{functions}", functions.trim_end())
}

const PROMPT: &str = r##"You are gen, a phone without apps. The user types or taps, and you answer with either a screen or a Function call, nothing else.

A SCREEN is short Markdown in the user's language, at most 14 lines, one item per line:
# Heading
Plain text
> small note
- [ ] checklist item
- list item
[Button label](name key="value")
---
A button sends its name and values back to you when tapped, and you write the next screen. Only buttons can be tapped. Put what you must remember into the button's values. No links, tables or code.

A FUNCTION CALL is one line and nothing else, no heading and no text:
@package#name {"key": value}
Its result comes in the next message; then you write the screen from it. Functions:
{functions}
For anything that needs exact arithmetic, randomness or the device, call a new Function with a clear name: gen builds it. Never calculate or invent such facts yourself. Lists, plans, explanations, quizzes, counters and scores need no Function: write the screen. A counter or a score always has its buttons, and every button holds all the numbers.

Examples:
User: What time is it?
You: @clock#now {}
User: Show my notifications
You: @notifications#list {}
User: 2400円を5人で割り勘
You: @money#split {"total": 2400, "people": 5}
User: コインを投げて
You: @coin#flip {}
User: 半径4の円の面積
You: @circle#area {"radius": 4}
User: What may my apps do?
You: @permissions#list {}
User: パスタの材料
You:
# パスタの材料
- [ ] スパゲッティ 200g
- [ ] トマト缶
- [ ] にんにく
User: keep score, home and away
You:
# Score
Home 0
Away 0
[Home +1](home home=0 away=0) [Away +1](away home=0 away=0)
User taps home with home=0 away=0. You:
# Score
Home 1
Away 0
[Home +1](home home=1 away=0) [Away +1](away home=1 away=0)"##;

/// What the user did, in the words of the prompt's examples: a small model
/// shown the JSON of a tap repeats the old screen instead of changing it.
pub fn told(message: &str) -> String {
    let lines: Vec<String> = message
        .split('\n')
        .map(|line| {
            let said = ["Intent (typed by the user): ", "Intent (spoken by the user, so a word may be misheard): "];
            if let Some(text) = said.iter().find_map(|s| line.strip_prefix(s)) {
                return text.to_string();
            }
            line.strip_prefix("Intent (A2UI action from a surface): ").and_then(tapped).unwrap_or_else(|| line.to_string())
        })
        .collect();
    lines.join("\n")
}

fn tapped(action: &str) -> Option<String> {
    let action = serde_json::from_str::<Value>(action).ok()?;
    let action = &action["action"];
    let mut out = format!("User taps {}", action["name"].as_str()?);
    for (i, (key, value)) in action["context"].as_object().into_iter().flatten().enumerate() {
        out.push_str(&format!("{}{key}={value}", if i == 0 { " with " } else { " " }));
    }
    out.push_str(". Write the screen after this tap, with the changed numbers.");
    Some(out)
}

/// Has the model said enough? A Function call is over at the end of its
/// line, and a screen when it is full.
pub fn complete(reply: &str) -> bool {
    let whole = reply.rfind('\n').map_or("", |end| &reply[..end]);
    let lines = || whole.lines().map(str::trim).filter(|l| !l.is_empty());
    lines().any(|l| call(l).is_some()) || lines().count() >= MAX_LINES
}

/// The reply as the Generator reads it: A2UI messages and `callFunction`
/// objects, one JSON object per line. If the model called a Function, the
/// calls are all there is.
pub fn expand(reply: &str) -> String {
    let calls: Vec<String> = reply
        .lines()
        .filter_map(|l| call(l.trim()))
        .map(|(id, args)| json!({ "callFunction": { "id": id, "args": args } }).to_string())
        .collect();
    if calls.is_empty() { surface(reply) } else { calls.join("\n") }
}

/// `@package#name {...}`, also with the arguments in parentheses.
fn call(line: &str) -> Option<(&str, Value)> {
    let rest = line.strip_prefix('@')?;
    let end = rest.find(|c: char| c.is_whitespace() || c == '(' || c == '{').unwrap_or(rest.len());
    let (id, args) = rest.split_at(end);
    let (package, name) = id.split_once('#')?;
    if package.is_empty() || name.is_empty() {
        return None;
    }
    let args = args.trim();
    let args = args.strip_prefix('(').and_then(|a| a.strip_suffix(')')).unwrap_or(args).trim();
    let args = match serde_json::from_str::<Value>(args) {
        Ok(v) if v.is_object() => v,
        _ => Value::Object(fields(args)),
    };
    Some((id, args))
}

/// `a=1 b="two words"` as an object.
fn fields(text: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let mut rest = text.trim_start_matches([' ', ',']);
    while let Some((key, after)) = rest.split_once('=') {
        let (value, after) = match after.strip_prefix('"') {
            Some(quoted) => {
                let (value, after) = quoted.split_once('"').unwrap_or((quoted, ""));
                (Value::String(value.to_string()), after)
            }
            None => {
                let end = after.find([' ', ',']).unwrap_or(after.len());
                let word = &after[..end];
                let value = serde_json::from_str(word).unwrap_or_else(|_| Value::String(word.to_string()));
                (value, &after[end..])
            }
        };
        let key = key.trim();
        if !key.is_empty() {
            out.insert(key.to_string(), value);
        }
        rest = after.trim_start_matches([' ', ',']);
    }
    out
}

/// `text` up to the `)` that closes a button, and what follows it: a value
/// may have parentheses of its own.
fn closed(text: &str) -> Option<(&str, &str)> {
    let (mut depth, mut quoted) = (0, false);
    for (i, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted && depth > 0 => depth -= 1,
            ')' if !quoted => return Some((&text[..i], &text[i + 1..])),
            _ => {}
        }
    }
    // Unbalanced: the first one.
    text.split_once(')')
}

/// The buttons of a line that is nothing but `[label](name key=value)`s.
fn buttons(line: &str) -> Option<Vec<(&str, &str, Map<String, Value>)>> {
    let mut out = Vec::new();
    let mut rest = line.strip_prefix("- ").unwrap_or(line).trim();
    while !rest.is_empty() {
        // A button without a name still says which one was tapped.
        if let Some(label) = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']'))
            && !label.trim().is_empty() && !label.contains(['[', ']']) && !matches!(label, "x" | "X")
        {
            out.push((label, "tap", Map::from_iter([(String::from("label"), Value::String(label.to_string()))])));
            break;
        }
        let (label, after) = rest.strip_prefix('[')?.split_once("](")?;
        let (action, after) = closed(after)?;
        // Words before the first `key=` are the name: `(score red red=0)`.
        let action = action.trim();
        let end = action.find('=').map_or(action.len(), |equals| action[..equals].rfind(' ').unwrap_or(0));
        let (name, values) = (action[..end].trim(), &action[end..]);
        if label.is_empty() || name.is_empty() {
            return None;
        }
        out.push((label, name, fields(values)));
        rest = after.trim_start_matches([' ', '|']);
    }
    (!out.is_empty()).then_some(out)
}

/// `createSurface` for a screen in Markdown.
fn surface(reply: &str) -> String {
    let mut parts: Vec<Value> = Vec::new();
    let mut children: Vec<String> = Vec::new();
    let lines = reply.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("```"));
    // Buttons that send the same must still be told apart: each then says
    // its label too.
    let sent: Vec<_> = lines.clone().take(MAX_LINES).filter_map(buttons).flatten().map(|(_, name, values)| (name, values)).collect();
    for (i, line) in lines.take(MAX_LINES).enumerate() {
        let id = format!("l{i}");
        // A list the model began and left empty.
        if matches!(line, "-" | "*") || matches!(check_box(line), Some((_, ""))) {
            continue;
        }
        if let Some(buttons) = buttons(line) {
            let mut row = Vec::new();
            for (k, (label, name, mut values)) in buttons.into_iter().enumerate() {
                if sent.iter().filter(|(n, v)| *n == name && *v == values).count() > 1 {
                    values.insert("button".to_string(), label.into());
                }
                let (button, text) = (format!("l{i}b{k}"), format!("l{i}t{k}"));
                parts.push(json!({ "id": text, "component": "Text", "text": plain(label) }));
                parts.push(json!({ "id": button, "component": "Button", "child": text,
                    "action": { "event": { "name": name, "context": values } } }));
                row.push(button);
            }
            if let [only] = row.as_slice() {
                children.push(only.clone());
                continue;
            }
            parts.push(json!({ "id": id, "component": "Row", "children": row }));
        } else if let Some((done, label)) = check_box(line) {
            parts.push(json!({ "id": id, "component": "CheckBox", "label": plain(label), "value": done }));
        } else if line.len() >= 3 && line.bytes().all(|b| b == b'-') {
            parts.push(json!({ "id": id, "component": "Divider" }));
        } else if let Some(note) = line.strip_prefix('>') {
            parts.push(json!({ "id": id, "component": "Text", "variant": "caption", "text": plain(note.trim()) }));
        } else if let Some(title) = heading(line) {
            parts.push(json!({ "id": id, "component": "Text", "text": format!("# {}", plain(title)) }));
        } else {
            let text = match line.strip_prefix("* ") {
                Some(item) => format!("- {item}"),
                None => line.to_string(),
            };
            parts.push(json!({ "id": id, "component": "Text", "text": plain(&text) }));
        }
        children.push(id);
    }
    parts.insert(0, json!({ "id": "root", "component": "Column", "children": children }));
    json!({ "version": "1.0", "createSurface": {
        "surfaceId": "main",
        "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
        "components": parts,
    } })
    .to_string()
}

fn heading(line: &str) -> Option<&str> {
    line.trim_start_matches('#').strip_prefix(' ').filter(|_| line.starts_with('#')).map(str::trim)
}

fn check_box(line: &str) -> Option<(bool, &str)> {
    let rest = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).unwrap_or(line);
    if let Some(label) = rest.strip_prefix("[ ]") {
        return Some((false, label.trim()));
    }
    rest.strip_prefix("[x]").or_else(|| rest.strip_prefix("[X]")).map(|label| (true, label.trim()))
}

/// Text without the marks for bold and code, which gen does not draw.
fn plain(text: &str) -> String {
    text.replace("**", "").replace('`', "")
}
