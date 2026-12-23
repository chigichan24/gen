#!/usr/bin/env python3
"""Host side of gen's model backend.

The kernel sends one JSON line per request over virtio-console:
  {"type": "complete", "id": 1, "system": "...", "messages": [{"role", "content"}]}
  {"type": "assemble", "id": 2, "source": "...AArch64 assembly..."}
  {"type": "registry", "id": 3}
  {"type": "registry_find", "id": 3, "function": "dice#roll"}
and gets back:
  {"type": "completion", "id": 1, "text": "..."}
  {"type": "assembled", "id": 2, "code": "<hex machine code>"}
  {"type": "bundles", "id": 3, "bundles": [...signed bundles, newest first...]}
  {"type": "error", "id": N, "error": "..."}

A Function registry (docs/registry.md) is offered when GEN_REGISTRY names
one, a directory or an https URL; tools/qemu.py sets it from --registry.

Assembling needs clang (any recent one targets AArch64) or GNU
aarch64-linux-gnu-as. The assembler lives on the host for now; it is a
separate kernel interface (Toolchain) so it can move on-device later.

Backends:
  fake       deterministic answers for testing the loop, no network
  anthropic  the Claude API (needs `pip install anthropic` and credentials:
             `ant auth login`, or ANTHROPIC_API_KEY)
"""

import html
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pcc  # noqa: E402  proof-carrying Cells
import registry  # noqa: E402  Function registries

# Where registry_find looks: a registry directory or URL, or None.
REGISTRY = os.environ.get("GEN_REGISTRY") or None
# GEN_BRIDGE_LOG=1 prints every request and reply type on stderr.
LOG = bool(os.environ.get("GEN_BRIDGE_LOG"))

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

CATALOG = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"


# ---------------------------------------------------------------- fake model

def surface(components, data=None):
    msg = {"surfaceId": "main", "catalogId": CATALOG, "components": components}
    if data is not None:
        msg["dataModel"] = data
    return json.dumps({"version": "1.0", "createSurface": msg})


# The stub provider's app (tools/provider_stub.py), reached only once the
# user allows it on gen's own prompt (kernel/src/permission.rs).
NOTE_ID = "com.example.notes.NoteFunctions#createNote"


def back_button():
    return [
        {"id": "back", "component": "Button", "child": "back_label",
         "action": {"event": {"name": "home"}}},
        {"id": "back_label", "component": "Text", "text": "Back"},
    ]


def web_page(answer):
    """The answer to https#get: a page's title and first words, or why not."""
    result = answer.get("result", {})
    text = result.get("text", "")
    title = re.search(r"<title>(.*?)</title>", text, re.S)
    words = re.sub(r"<(script|style)\b.*?</\1>|<[^>]*>|\s+", " ", text, flags=re.S)
    if "result" not in answer:
        body = f"{answer.get('error')}: {answer.get('message', '')}"
    else:
        body = " ".join(words.split())[:240] or f"({result.get('contentType')})"
    return surface([
        {"id": "root", "component": "Column", "children": ["title", "body", "note", "back"]},
        {"id": "title", "component": "Text", "text": "# " + (html.unescape(title[1]).strip()[:40] if title else "Web")},
        {"id": "body", "component": "Text", "text": html.unescape(body)},
        {"id": "note", "component": "Text", "variant": "caption",
         "text": f"HTTPS {result['status']}, {len(text)} characters" if result else "https#get"},
        *back_button(),
    ])


DICE_CELL = r"""
    mov     x19, x2                 // result buffer
    sub     sp, sp, #64
    adr     x0, id_clock
    mov     x1, #9
    adr     x2, empty_args
    mov     x3, #2
    mov     x4, sp
    mov     x5, #64
    mov     x8, #2                  // call clock#now
    svc     #0
    mov     w10, #'0'
    cmp     x0, #64                 // an error, or too long: use '0'
    b.hi    1f
    sub     x9, x0, #2              // last digit, just before the '}'
    ldrb    w10, [sp, x9]
1:  {BUG}
    sub     w10, w10, #'0'          // digit -> 1..6
    mov     w11, #6
    udiv    w12, w10, w11
    msub    w10, w12, w11, w10
    add     w10, w10, #'1'
    adr     x13, template
    mov     x14, #0
2:  ldrb    w15, [x13, x14]
    strb    w15, [x19, x14]
    add     x14, x14, #1
    cmp     x14, #11
    b.lo    2b
    strb    w10, [x19, #9]
    mov     x0, #11
    mov     x8, #0                  // exit(length)
    svc     #0
id_clock:   .ascii "clock#now"
empty_args: .ascii "{}"
template:   .ascii "{\"value\":0}"
"""


# Characters whose glyphs differ between the four CJK locales.
HAN_SAMPLE = "直骨誤今化海"


def han_unification():
    """One screen per CJK locale for tools/cjk_check.py: the same code points,
    drawn as Japanese, Simplified Chinese, Traditional Chinese and Korean,
    plus wrapped paragraphs that exercise CJK line breaking."""
    rows = [("ja", "ja 日本語"), ("zh-Hans", "zh-Hans 简体中文"),
            ("zh-Hant", "zh-Hant 繁體中文"), ("ko", "ko 한국어")]
    comps = [{"id": "root", "component": "Column",
              "children": ["title", *[f"{k}{i}" for i in range(len(rows)) for k in ("label", "han")],
                           "ja_text", "zh_text", "ko_text", "back"]},
             {"id": "title", "component": "Text", "text": "# 漢字 Han unification"}]
    for i, (lang, label) in enumerate(rows):
        meta = {"extensions": {"gen_locale": lang}}
        comps.append({"id": f"label{i}", "component": "Text", "variant": "caption",
                      "text": label, "@metadata": meta})
        comps.append({"id": f"han{i}", "component": "Text",
                      "text": "# " + HAN_SAMPLE, "@metadata": meta})
    comps += [
        {"id": "ja_text", "component": "Text",
         "text": "「今日は、直線と骨格の誤差を確認します。」行頭に句読点や小さい「っ」が来ないように折り返します。"},
        {"id": "zh_text", "component": "Text", "@metadata": {"extensions": {"gen_locale": "zh-Hans"}},
         "text": "今天检查直线和骨架的误差。标点不会出现在行首。"},
        {"id": "ko_text", "component": "Text", "@metadata": {"extensions": {"gen_locale": "ko"}},
         "text": "한국어는 띄어쓰기 단위로 줄을 바꿉니다. 誤差 骨格"},
        *back_button(),
    ]
    return surface(comps)


def fake_cell(messages):
    """A Cell for dice#roll. The first attempt reads kernel memory on purpose,
    so the repair loop runs; the second is correct."""
    first = len(messages) == 1
    bug = "movz x9, #0x4008, lsl #16\n    ldr x9, [x9]" if first else "nop"
    return json.dumps({"cell": {
        "instructions": "Rolls a six-sided die. Result: {\"value\": 1..6}.",
        "grants": ["clock#now"],
        "asm": DICE_CELL.replace("{BUG}", bug),
    }})


TIP_SPEC = {
    "title": "チップを計算する",
    "summary": ["チップは 金額 × 率 ÷ 100 で、1円未満は切り捨てます。",
                "合計は 金額 + チップ です。"],
    "labels": {"bill": "金額", "percent": "率(%)", "tip": "チップ", "total": "合計"},
    "risk": "high",
}


def fake_spec(messages):
    """A spec for tip#compute, written by the spec model. Other Functions
    (dice#roll needs randomness) do not fit the Cell language."""
    if "tip#compute" not in messages[0]["content"]:
        return json.dumps({"spec": None, "reason": "needs randomness or text"})
    with open(os.path.join(ROOT, "proofs", "examples", "tip", "spec.json")) as f:
        spec = json.load(f)
    spec["wrong"][0]["why"] = "切り上げはしません"
    return json.dumps({"spec": {**TIP_SPEC, **spec}}, ensure_ascii=False)


def fake_proved_cell(messages):
    """A proof-carrying Cell for money#split. The first program forgets the
    remainder, so Lean rejects the proof; the second is proof-checked.
    For tip#compute (a generated spec) the first program is right."""
    if "tip#compute" in messages[0]["content"]:
        example = os.path.join(ROOT, "proofs", "examples", "tip")
        with open(os.path.join(example, "program.lean")) as f:
            program = f.read()
        with open(os.path.join(example, "proof.lean")) as f:
            proof = f.read()
        return json.dumps({"cell": {"instructions": "Tip rounded down, and the total. Result: {\"tip\": int, \"total\": int}.",
                                    "program": program, "proof": proof}})
    example = os.path.join(ROOT, "proofs", "examples", "money_split")
    with open(os.path.join(example, "program.lean")) as f:
        program = f.read()
    with open(os.path.join(example, "proof.lean")) as f:
        proof = f.read()
    if len(messages) == 1:
        program = '{ params := ["total", "people"], fields := [("shares", .list (.arg 1) (.div (.arg 0) (.arg 1)))] }'
    return json.dumps({"cell": {
        "instructions": "Splits total between people. Result: {\"shares\": [integer]}.",
        "program": program, "proof": proof}})


def fake_anticipate(messages):
    """Proposals for notifications (kernel/src/anticipate.rs): a shopping
    list when something runs out, a photo when one is asked for."""
    signals = json.loads(messages[-1]["content"][len("Signals:"):])
    proposals = []
    for s in signals:
        text = s["text"]
        if "牛乳" in text or "買" in text:
            proposals.append({"intent": "買い物リストを作って",
                              "because": f"{s['from']} から「{text}」と届いたため", "signals": [s["id"]]})
        elif "写真" in text:
            proposals.append({"intent": "写真を撮って",
                              "because": f"{s['from']} から写真を頼まれたため", "signals": [s["id"]]})
        elif "milk" in text.lower():
            proposals.append({"intent": "Make a shopping list",
                              "because": f"{s['from']} says: {text}", "signals": [s["id"]]})
    return json.dumps({"proposals": proposals[:3]}, ensure_ascii=False)


def fake_transcribe(request):
    """The fake model hears the same in every sound that is long enough."""
    seconds = len(bytes.fromhex(request["data"])) / 2 / request["rate"]
    print(f"[fake model] {seconds:.1f} s of speech", file=sys.stderr, flush=True)
    return "買い物 リスト を 作って" if seconds >= 0.5 else ""


def fake_complete(system, messages):
    if system.startswith("You anticipate"):
        return fake_anticipate(messages)
    if system.startswith("You write specs"):
        return fake_spec(messages)
    if system.startswith("You write proof-carrying Cells"):
        return fake_proved_cell(messages)
    if system.startswith("You write Cells"):
        return fake_cell(messages)
    last = messages[-1]["content"]

    if last.startswith("Function results:"):
        results = json.loads(last[len("Function results:"):])
        tip = next((r for r in results if r.get("id") == "tip#compute"), None)
        if tip is not None:
            result = tip.get("result", {})
            return surface([
                {"id": "root", "component": "Column", "children": ["title", "card", "note", "back"]},
                {"id": "title", "component": "Text", "text": "# チップ 15%"},
                {"id": "card", "component": "Card", "child": "value"},
                {"id": "value", "component": "Text",
                 "text": f"チップ {result.get('tip')}円 / 合計 {result.get('total')}円" if "tip" in result else json.dumps(tip)},
                {"id": "note", "component": "Text", "variant": "caption",
                 "text": "あなたが確認した仕様どおりであることを Lean が証明した Cell で計算しました。"},
                *back_button(),
            ])
        shot = next((r for r in results if r.get("id") == "camera#capture"), None)
        if shot is not None:
            photo = shot.get("result", {})
            body = ([{"id": "photo", "component": "Image", "url": photo["photo"], "description": "撮った写真"},
                     {"id": "body", "component": "Text", "variant": "caption",
                      "text": f"{photo.get('width')} x {photo.get('height')} ({photo.get('camera')})"}]
                    if "photo" in photo else
                    [{"id": "photo", "component": "Text", "text": f"写真を撮れませんでした ({shot.get('error')})"},
                     {"id": "body", "component": "Text", "variant": "caption", "text": shot.get("message", "")}])
            return surface([
                {"id": "root", "component": "Column", "children": ["title", "photo", "body", "again", "back"]},
                {"id": "title", "component": "Text", "text": "# 写真"},
                *body,
                {"id": "again", "component": "Button", "variant": "primary", "child": "again_label",
                 "action": {"event": {"name": "suggestion", "context": {"text": "写真を撮って"}}}},
                {"id": "again_label", "component": "Text", "text": "もう一枚"},
                *back_button(),
            ])
        page = next((r for r in results if r.get("id") == "https#get"), None)
        if page is not None:
            return web_page(page)
        note = next((r for r in results if r.get("id") == NOTE_ID), None)
        revoked = next((r for r in results if r.get("id") == "permissions#revoke"), None)
        if note is not None or revoked is not None:
            if revoked is not None:
                body = "メモアプリの許可を取り消しました。"
            elif "result" in note:
                body = f"メモを追加しました: {note['result'].get('title')}"
            else:
                body = f"メモアプリを使えませんでした ({note.get('error')})"
            return surface([
                {"id": "root", "component": "Column", "children": ["title", "body", "back"]},
                {"id": "title", "component": "Text", "text": "# メモ"},
                {"id": "body", "component": "Text", "text": body},
                *back_button(),
            ])
        split = next((r for r in results if r.get("id") == "money#split"), None)
        if split is not None:
            shares = split.get("result", {}).get("shares")
            return surface([
                {"id": "root", "component": "Column", "children": ["title", "card", "note", "back"]},
                {"id": "title", "component": "Text", "text": "# Split 1000"},
                {"id": "card", "component": "Card", "child": "value"},
                {"id": "value", "component": "Text",
                 "text": " / ".join(map(str, shares)) if shares else json.dumps(split)},
                {"id": "note", "component": "Text", "variant": "caption",
                 "text": "money#split was generated with a Lean proof that the shares add up and differ by at most 1."},
                *back_button(),
            ])
        dice = next((r for r in results if r.get("id") == "dice#roll"), None)
        if dice is not None:
            value = dice.get("result", {}).get("value", "?")
            return surface([
                {"id": "root", "component": "Column", "children": ["title", "card", "note", "again", "back"]},
                {"id": "title", "component": "Text", "text": "# Dice"},
                {"id": "card", "component": "Card", "child": "value"},
                {"id": "value", "component": "Text", "text": "# " + str(value)},
                {"id": "note", "component": "Text", "variant": "caption",
                 "text": "dice#roll did not exist; it was generated as a Cell when first needed."},
                {"id": "again", "component": "Button", "variant": "primary", "child": "again_label",
                 "action": {"event": {"name": "suggestion", "context": {"text": "roll a die"}}}},
                {"id": "again_label", "component": "Text", "text": "Roll again"},
                *back_button(),
            ])
        uptime = next((r["result"]["uptimeMs"] for r in results
                       if r.get("id") == "clock#now" and "result" in r), None)
        return surface([
            {"id": "root", "component": "Column", "children": ["title", "body", "note", "back"]},
            {"id": "title", "component": "Text", "text": "# Time"},
            {"id": "body", "component": "Text",
             "text": f"# {uptime / 1000:.1f} s" if uptime is not None else "# unknown"},
            {"id": "note", "component": "Text", "variant": "caption",
             "text": "since boot, from the clock#now Function"},
            *back_button(),
        ])

    text, action = last, None
    m = re.match(r"Intent \(A2UI action from a surface\): (.*)", last)
    if m:
        action = json.loads(m.group(1))["action"]
        text = action.get("context", {}).get("text", "")
    else:
        text = re.sub(r"^Intent \([^)]*\): ", "", last)

    if action and action["name"] == "increment":
        count = int(action["context"].get("count", 0)) + 1
        return json.dumps({"version": "1.0", "updateDataModel": {
            "surfaceId": "main", "path": "/count", "value": count}})
    if action and action["name"] == "home":
        text = "home"

    lowered = text.lower()
    if url := re.search(r"https?://[^\s、。」]+", text):
        return json.dumps({"callFunction": {"id": "https#get", "args": {"url": url[0]}}})
    if "han" in lowered or "漢字" in text:
        return han_unification()
    if "wrong" in lowered or "違う" in text:
        return json.dumps({"specFault": {"id": "tip#compute", "args": {"bill": 4000, "percent": 15},
                                         "reason": text}}, ensure_ascii=False)
    if "写真" in text or "photo" in lowered:
        return json.dumps({"callFunction": {"id": "camera#capture", "args": {"maxWidth": 320, "maxHeight": 240}}})
    if "メモを止めて" in text or "stop notes" in lowered:
        return json.dumps({"callFunction": {"id": "permissions#revoke", "args": {"package": "com.example.notes"}}})
    if "メモ" in text or "note" in lowered:
        return json.dumps({"callFunction": {"id": NOTE_ID, "args": {"title": "牛乳を買う"}}},
                          ensure_ascii=False)
    if "tip" in lowered or "チップ" in text:
        return json.dumps({"callFunction": {"id": "tip#compute", "args": {"bill": 4000, "percent": 15}}})
    if "split" in lowered:
        return json.dumps({"callFunction": {"id": "money#split", "args": {"total": 1000, "people": 3}}})
    if "dice" in lowered or "die" in lowered or "roll" in lowered:
        return json.dumps({"callFunction": {"id": "dice#roll", "args": {}}})
    if "time" in lowered:
        return json.dumps({"callFunction": {"id": "clock#now", "args": {}}})
    if "count" in lowered or "tap" in lowered:
        return surface([
            {"id": "root", "component": "Column", "children": ["title", "card", "tap", "back"]},
            {"id": "title", "component": "Text", "text": "# Counter"},
            {"id": "card", "component": "Card", "child": "count"},
            {"id": "count", "component": "Text", "text": {"@path": "/count"}},
            {"id": "tap", "component": "Button", "variant": "primary", "child": "tap_label",
             "action": {"event": {"name": "increment",
                                  "context": {"count": {"@path": "/count"}}}}},
            {"id": "tap_label", "component": "Text", "text": "Tap"},
            *back_button(),
        ], {"count": 0})
    if "shopping" in lowered or "買い物" in text:
        items = ["牛乳", "卵", "食パン"]
        comps = [{"id": "root", "component": "Column",
                  "children": ["title", *[f"item{i}" for i in range(len(items))], "back"]},
                 {"id": "title", "component": "Text", "text": "# 買い物リスト"}]
        comps += [{"id": f"item{i}", "component": "CheckBox", "label": it, "value": False}
                  for i, it in enumerate(items)]
        return surface(comps + back_button())
    if lowered == "home":
        return surface([
            {"id": "root", "component": "Column", "children": ["title", "body"]},
            {"id": "title", "component": "Text", "text": "# gen"},
            {"id": "body", "component": "Text",
             "text": "Type what you need on the serial console."},
        ])
    return surface([
        {"id": "root", "component": "Column", "children": ["title", "body", "back"]},
        {"id": "title", "component": "Text", "text": "# You asked"},
        {"id": "body", "component": "Text", "text": text},
        *back_button(),
    ])


# ----------------------------------------------------------- Claude API model

def make_anthropic_complete(model):
    import anthropic

    client = anthropic.Anthropic()

    def complete(system, messages):
        response = client.beta.messages.create(
            model=model,
            max_tokens=16000,
            system=system,
            messages=messages,
            output_config={"effort": "low"},  # a screen per tap: favour latency
            betas=["server-side-fallback-2026-07-01"],
            fallbacks="default",
        )
        if response.stop_reason == "refusal":
            raise RuntimeError("the model declined this request")
        return "".join(b.text for b in response.content if b.type == "text")

    return complete


# ------------------------------------------------------------------ assembler

def elf_text(path):
    """Return the bytes of .text from a relocatable AArch64 ELF object, and
    refuse objects that need relocations (the code must be position
    independent)."""
    data = open(path, "rb").read()
    shoff, = struct.unpack_from("<Q", data, 0x28)
    shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x3A)
    sections = []
    for i in range(shnum):
        name, kind, _, _, off, size = struct.unpack_from("<IIQQQQ", data, shoff + i * shentsize)
        sections.append((name, kind, off, size))
    strtab = sections[shstrndx]
    def name_of(n):
        start = strtab[2] + n
        return data[start:data.index(b"\0", start)].decode()
    named = {name_of(n): (kind, off, size) for n, kind, off, size in sections}
    if ".rela.text" in named:
        raise ValueError("code needs relocations; use only pc-relative addressing")
    _, off, size = named[".text"]
    return data[off:off + size]


def assemble(source):
    with tempfile.TemporaryDirectory() as tmp:
        src, obj = os.path.join(tmp, "cell.s"), os.path.join(tmp, "cell.o")
        with open(src, "w") as f:
            f.write(".text\n" + source + "\n")
        if shutil.which("clang"):
            cmd = ["clang", "--target=aarch64-none-elf", "-c", src, "-o", obj]
        elif shutil.which("aarch64-linux-gnu-as"):
            cmd = ["aarch64-linux-gnu-as", src, "-o", obj]
        else:
            raise RuntimeError("no AArch64 assembler on the host (install clang)")
        run = subprocess.run(cmd, capture_output=True, text=True)
        if run.returncode != 0:
            raise ValueError(run.stderr.strip()[-2000:])
        return elf_text(obj)


# ------------------------------------------------------------------- serving

def serve(conn, complete):
    buf = b""
    while True:
        data = conn.recv(65536)
        if not data:
            return
        buf += data
        while b"\n" in buf:
            line, buf = buf.split(b"\n", 1)
            if not line.strip():
                continue
            req = json.loads(line)
            if LOG:
                print(f"[model bridge] <- {req['type']} {req['id']}", file=sys.stderr, flush=True)
            try:
                if req["type"] == "assemble":
                    code = assemble(req["source"])
                    reply = {"type": "assembled", "id": req["id"], "code": code.hex()}
                elif req["type"] == "hears":
                    reply = {"type": "hears", "id": req["id"], "hears": complete is fake_complete}
                elif req["type"] == "transcribe":
                    if complete is not fake_complete:
                        raise ValueError("this model does not take speech")
                    reply = {"type": "transcribed", "id": req["id"], "text": fake_transcribe(req)}
                elif req["type"] == "registry":
                    # Without one here, gen asks the official one over its own network.
                    reply = {"type": "registry", "id": req["id"], "available": bool(REGISTRY)}
                elif req["type"] == "registry_find":
                    # Only fetches: gen checks every bundle (kernel/src/registry.rs).
                    bundles = registry.find(REGISTRY, req["function"]) if REGISTRY else []
                    reply = {"type": "bundles", "id": req["id"], "bundles": bundles}
                elif req["type"] == "specs":
                    reply = {"type": "specs", "id": req["id"], "specs": pcc.descriptions()}
                elif req["type"] == "spec":
                    reply = {"type": "spec", "id": req["id"], "spec": pcc.spec_for(req["function"])}
                elif req["type"] == "prover":
                    reply = {"type": "prover", "id": req["id"], "available": pcc.available(),
                             "language": pcc.language_source()}
                elif req["type"] == "check_spec":
                    checked = pcc.check_spec(req["spec"])
                    reply = {"type": "spec_checked", "id": req["id"], **checked}
                elif req["type"] == "prove":
                    proved = pcc.prove(req["function"], req["program"], req["proof"], req.get("args", "{}"),
                                       spec=req.get("spec"))
                    reply = {"type": "proved", "id": req["id"], "code": assemble(proved["asm"]).hex(),
                             "params": proved["params"], "expected": proved["expected"]}
                else:
                    text = complete(req["system"], req["messages"])
                    reply = {"type": "completion", "id": req["id"], "text": text}
            except Exception as e:  # report every failure to the kernel
                reply = {"type": "error", "id": req["id"], "error": str(e)}
            conn.sendall((json.dumps(reply) + "\n").encode())
            if LOG:
                print(f"[model bridge] -> {reply['type']} {reply['id']}", file=sys.stderr, flush=True)


def make_manual_complete(directory):
    """A person (or a coding agent) is the model.

    Each request is written to DIRECTORY/request-NNN.json with the system
    prompt and messages exactly as the kernel sent them. The bridge then
    waits for DIRECTORY/response-NNN.txt and returns its text unchanged.
    """
    os.makedirs(directory, exist_ok=True)
    counter = [0]

    def complete(system, messages):
        counter[0] += 1
        n = counter[0]
        request = os.path.join(directory, f"request-{n:03}.json")
        response = os.path.join(directory, f"response-{n:03}.txt")
        with open(request + ".tmp", "w") as f:
            json.dump({"system": system, "messages": messages}, f, indent=2)
        os.replace(request + ".tmp", request)
        print(f"\n[manual model] wrote {request}; waiting for {response}",
              file=sys.stderr, flush=True)
        while not os.path.exists(response):
            time.sleep(0.2)
        with open(response) as f:
            return f.read()

    return complete


def backend(name, model="claude-opus-5-5", directory="tmp/manual"):
    if name == "fake":
        return fake_complete
    if name == "manual":
        return make_manual_complete(directory)
    if name == "anthropic":
        return make_anthropic_complete(model)
    raise SystemExit(f"unknown backend {name}")


def listen(path, complete):
    """Accept one QEMU connection on a Unix socket and serve it."""
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(path)
    srv.listen(1)
    conn, _ = srv.accept()
    serve(conn, complete)


def connect(address, complete):
    """Connect to gen's model stream through adb (docs/debug-bridge.md):
    `adb forward tcp:7001 localabstract:gen-model` makes it 127.0.0.1:7001.
    Reconnects when gen restarts or adb drops the stream."""
    host, _, port = address.rpartition(":")
    while True:
        try:
            conn = socket.create_connection((host, int(port)))
        except OSError:
            time.sleep(1)
            continue
        print(f"[model bridge] connected to {address}", file=sys.stderr, flush=True)
        try:
            serve(conn, complete)
        except OSError:
            pass
        conn.close()
        time.sleep(1)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: model_bridge.py SOCKET_PATH|tcp:HOST:PORT fake|anthropic|manual")
    if sys.argv[1].startswith("tcp:"):
        connect(sys.argv[1][4:], backend(sys.argv[2]))
    else:
        listen(sys.argv[1], backend(sys.argv[2]))
