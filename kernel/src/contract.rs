//! Contracts: specs for Functions nobody wrote a spec for.
//!
//! When a missing Function can be written in the Cell language, a spec model
//! (its own conversation, separate from the one that will implement it)
//! turns the user's request into a spec: Lean `pre`/`post` conditions, a
//! plain-language summary, examples and plausible wrong answers. The host
//! has Lean check that the spec accepts every example and rejects every
//! wrong answer. Only then is it shown to the user as a short contract on
//! one screen: one tap to accept, or type what is wrong to revise it. The
//! implementation is generated afterwards, from the accepted spec alone,
//! and must come with a proof. See docs/verification.md.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde_json::{json, Value};

use crate::model::{Message, ModelBackend, Toolchain};

const MAX_SPEC_ATTEMPTS: usize = 4;
/// How much of the contract fits on one screen, from most to least:
/// (examples, wrong answers, long explanations). All examples and wrong
/// answers are checked by Lean whether or not they are shown.
const DENSITY: [(usize, usize, bool); 4] = [(2, 2, true), (2, 1, true), (1, 1, false), (1, 0, false)];
pub const DENSITIES: usize = DENSITY.len();

pub const ACCEPT: &str = "gen_spec_accept";
pub const CANCEL: &str = "gen_spec_cancel";

/// A spec that Lean has checked against its examples, not yet accepted.
pub struct Draft {
    /// The spec object from the spec model.
    pub spec: Value,
    /// The spec as the Lean module that was checked.
    pub lean: String,
    /// The theorem an implementation must prove.
    pub theorem: String,
    /// The spec model's conversation, kept for revisions.
    pub conversation: Vec<Message>,
}

impl Draft {
    /// High risk: the user acts on the answer (money, dates, health...).
    /// Low risk Functions are accepted without asking; the spec is still
    /// checked and still binds the implementation.
    pub fn needs_confirmation(&self) -> bool {
        self.spec["risk"].as_str() != Some("low")
    }
}

pub fn first_request(id: &str, args: &str, intent: &str) -> Message {
    Message {
        role: "user",
        content: format!(
            "The user's request: {intent}\nTo answer it, the system called the Function `{id}` with arguments {args}, but `{id}` does not exist yet. Write its spec."
        ),
    }
}

pub fn revision_request(text: &str) -> Message {
    Message {
        role: "user",
        content: format!(
            "The user read the contract and says it is not what they want: {text}\nRevise the spec (and its summary, examples and wrong answers) to match what they mean."
        ),
    }
}

/// After a spec fault: the user says a result of the Function is wrong.
pub fn fault_conversation(id: &str, args: &str, spec: &str, reason: &str) -> Vec<Message> {
    alloc::vec![
        first_request(id, args, "(earlier request)"),
        Message { role: "assistant", content: format!("{{\"spec\":{spec}}}") },
        Message {
            role: "user",
            content: format!(
                "The user used `{id}` with arguments {args} and says the result is wrong: {reason}\nRevise the spec (and its summary, examples and wrong answers) to match what they mean."
            ),
        },
    ]
}

/// Ask the spec model for a spec and have Lean check it, with Lean's
/// messages going back to the model. `None`: the model says the Function
/// cannot be written in the Cell language.
pub fn draft(
    backend: &mut dyn ModelBackend,
    toolchain: &mut dyn Toolchain,
    language: &str,
    mut conversation: Vec<Message>,
) -> Result<Option<Draft>, String> {
    let system = system_prompt(language);
    for attempt in 1..=MAX_SPEC_ATTEMPTS {
        let reply = backend.complete(&system, &conversation)?;
        conversation.push(Message { role: "assistant", content: reply.clone() });
        let parsed = reply
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
            .find(|v| v.get("spec").is_some());
        let feedback = match parsed {
            Some(v) if v["spec"].is_null() => {
                let why = v["reason"].as_str().unwrap_or("");
                crate::println!("gen: the spec model says this Function does not fit the Cell language: {why}");
                return Ok(None);
            }
            Some(v) => match toolchain.check_spec(&v["spec"].to_string()) {
                Ok((lean, theorem)) => {
                    crate::println!("gen: Lean accepts the spec's examples and rejects its wrong answers");
                    return Ok(Some(Draft { spec: v["spec"].clone(), lean, theorem, conversation }));
                }
                Err(e) => e,
            },
            None => String::from("no line with a \"spec\" object"),
        };
        let first = feedback.lines().take(2).collect::<Vec<_>>().join(" ");
        crate::println!("gen: spec attempt {attempt} rejected: {first}");
        conversation.push(Message {
            role: "user",
            content: format!("That spec was rejected: {feedback}\nFix it and answer again."),
        });
    }
    Err(String::from("no spec that Lean accepts after several attempts"))
}

fn system_prompt(language: &str) -> String {
    format!(
        r##"You write specs for gen, an operating system that generates its own
capabilities. A Function the user needs does not exist yet. Before anyone
writes it, you write its spec: the contract the implementation must meet.
Another model will implement the Function from your spec alone and must
prove in Lean 4 that it meets it. The user sees your spec as a short
contract and decides with one tap whether it is what they meant, so it must
capture their intent exactly: not weaker (wrong answers would pass), not
stricter than needed (correct implementations would fail).

Functions are written in gen's Cell language: integer parameters in, a JSON
object of integers or lists of integers out, no side effects. If the
Function cannot be expressed that way (it needs text, randomness, the
clock, the network...), answer {{"spec":null,"reason":"..."}}.

The Cell language (Lean 4, namespace Gen):
```lean
{language}
```

You write Lean bodies for two predicates. gen adds the signatures:
  def pre (<params> : Int) : Prop := <pre>
  def post (<params> : Int) (out : List (String × Value)) : Prop := <post>
and the spec the implementation must prove:
  def spec (p : Program) : Prop :=
    p.params = [<params>] ∧ ∀ <params> : Int, pre <params> → post <params> (p.run [<params>])
`out` is the result as a list of (field name, value) pairs, in field order.
Write `post` with `match out with | [("field", .int v), ...] => ... | _ => False`.
Describe what a correct answer is, not how to compute it, whenever the
intent allows several correct answers.

Your examples become Lean theorems, proved by `decide` or `simp [pre, post]`:
every example must satisfy `pre ∧ post`; every wrong answer must satisfy
`pre` and fail `post`. So keep pre and post decidable on concrete values:
=, <, ≤, ∧, ∨, ¬, arithmetic, List.length, List.sum, ∀ x ∈ list; no ∃ over
Int or lists. Choose wrong answers a careless implementation would give
(rounding the other way, off by one, forgetting a remainder): they show the
user what the contract rules out. Lean 4.36 core only (no Mathlib).
Not allowed: sorry, axiom, `#` commands, attributes, set_option, macros,
notation, namespace, section, end.

Answer with exactly one line of JSON and nothing else:
{{"spec":{{
  "title": "what the Function does, in the user's language, under 30 characters",
  "summary": ["one or two short sentences in the user's language, a plain statement of the contract"],
  "labels": {{"<param or result field>": "very short name in the user's language (1-2 words)"}},
  "risk": "high if the user will act on the result (money, dates, health, sending...), else low",
  "params": ["lowercase_names"],
  "helpers": "optional Lean defs used by pre/post, or empty",
  "pre": "Lean Prop",
  "post": "Lean Prop",
  "examples": [{{"args": {{...}}, "result": {{...}}}}],
  "wrong": [{{"args": {{...}}, "result": {{...}}, "why": "why it is wrong, in the user's language"}}]
}}}}
Give two or three examples (the first one with the arguments of the call)
and one or two wrong answers. The contract, examples and two buttons must
fit on one 360x720 phone screen, so keep everything short."##
    )
}

// ------------------------------------------------------------ the surface

fn japanese(spec: &Value) -> bool {
    let title = spec["title"].as_str().unwrap_or("");
    title.chars().any(|c| ('\u{3040}'..='\u{9fff}').contains(&c))
}

fn label(spec: &Value, key: &str) -> String {
    spec["labels"][key].as_str().map(String::from).unwrap_or_else(|| String::from(key))
}

/// "金額 4000, 率 15 → チップ 600, 合計 4600", always from the checked data.
fn case_text(spec: &Value, case: &Value) -> String {
    let params: Vec<String> = spec["params"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|p| format!("{} {}", label(spec, p), case["args"][p]))
        .collect();
    let result: Vec<String> = case["result"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| match v {
            Value::Array(items) => format!(
                "{} {}",
                label(spec, k),
                items.iter().map(Value::to_string).collect::<Vec<_>>().join(" / ")
            ),
            other => format!("{} {}", label(spec, k), other),
        })
        .collect();
    format!("{} → {}", params.join(", "), result.join(", "))
}

/// The confirmation screen, as an A2UI createSurface message. `density`
/// 0 shows the most; higher values drop examples until it fits the screen.
pub fn surface(id: &str, draft: &Draft, density: usize) -> String {
    let (shown_examples, shown_wrong, long) = DENSITY[density.min(DENSITY.len() - 1)];
    let spec = &draft.spec;
    let ja = japanese(spec);
    let t = |ja_text: &'static str, en: &'static str| if ja { ja_text } else { en };
    let mut components = Vec::new();
    let mut children = Vec::new();
    let text = |components: &mut Vec<Value>, children: &mut Vec<String>, text: String, variant: &str| {
        let cid = format!("t{}", children.len());
        let mut c = json!({"id": cid, "component": "Text", "text": text});
        if !variant.is_empty() {
            c["variant"] = json!(variant);
        }
        components.push(c);
        children.push(cid);
    };
    text(&mut components, &mut children, format!("# {}", spec["title"].as_str().unwrap_or(id)), "");
    text(
        &mut components,
        &mut children,
        format!("{} {id}", t("新しい機能の約束:", "A new Function's contract:")),
        "caption",
    );
    for line in spec["summary"].as_array().into_iter().flatten().filter_map(Value::as_str).take(3) {
        text(&mut components, &mut children, String::from(line), "");
    }
    text(&mut components, &mut children, String::from(t("例", "Examples")), "caption");
    for case in spec["examples"].as_array().into_iter().flatten().take(shown_examples) {
        text(&mut components, &mut children, case_text(spec, case), "");
    }
    let wrong: Vec<&Value> = spec["wrong"].as_array().into_iter().flatten().take(shown_wrong).collect();
    if !wrong.is_empty() {
        text(&mut components, &mut children, String::from(t("こうはなりません", "Never this")), "caption");
        for case in wrong {
            let why = case["why"].as_str().unwrap_or("");
            text(&mut components, &mut children, format!("{} ({why})", case_text(spec, case)), "");
        }
    }
    text(
        &mut components,
        &mut children,
        String::from(match long {
            true => t(
                "Lean で確認済み: 例はこの約束を満たし、誤答は約束が拒否します。OK なら、この約束を満たすことを証明できたコードだけが動きます。",
                "Checked by Lean: the examples meet this contract and the wrong answers break it. If you accept, only code proved to meet it will run.",
            ),
            false => t("Lean で確認済み。OK なら、約束を満たすと証明されたコードだけが動きます。", "Checked by Lean. Only code proved to meet it will run."),
        }),
        "caption",
    );
    components.push(json!({"id": "actions", "component": "Row", "children": ["accept", "cancel"]}));
    children.push(String::from("actions"));
    components.push(json!({"id": "accept", "component": "Button", "variant": "primary", "child": "accept_label",
        "action": {"event": {"name": ACCEPT, "context": {"function": id}}}}));
    components.push(json!({"id": "accept_label", "component": "Text", "text": t("これで作る", "Make it")}));
    components.push(json!({"id": "cancel", "component": "Button", "child": "cancel_label",
        "action": {"event": {"name": CANCEL, "context": {"function": id}}}}));
    components.push(json!({"id": "cancel_label", "component": "Text", "text": t("やめる", "Cancel")}));
    text(
        &mut components,
        &mut children,
        String::from(t("違うときは、どう違うかを入力してください。", "If it is wrong, type what you mean.")),
        "caption",
    );
    components.push(json!({"id": "root", "component": "Column", "children": children}));
    json!({
        "version": "1.0",
        "createSurface": {
            "surfaceId": crate::permission::SYSTEM_SURFACE,
            "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
            "components": components,
        }
    })
    .to_string()
}
