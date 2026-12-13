#!/usr/bin/env python3
"""Host side of gen's model backend.

The kernel sends one JSON line per request over virtio-console:
  {"type": "complete", "id": 1, "system": "...", "messages": [{"role", "content"}]}
and gets back:
  {"type": "completion", "id": 1, "text": "..."}   or
  {"type": "error", "id": 1, "error": "..."}

Backends:
  fake       deterministic answers for testing the loop, no network
  anthropic  the Claude API (needs `pip install anthropic` and credentials:
             `ant auth login`, or ANTHROPIC_API_KEY)
"""

import json
import re
import socket
import sys

CATALOG = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"


# ---------------------------------------------------------------- fake model

def surface(components, data=None):
    msg = {"surfaceId": "main", "catalogId": CATALOG, "components": components}
    if data is not None:
        msg["dataModel"] = data
    return json.dumps({"version": "1.0", "createSurface": msg})


def back_button():
    return [
        {"id": "back", "component": "Button", "child": "back_label",
         "action": {"event": {"name": "home"}}},
        {"id": "back_label", "component": "Text", "text": "Back"},
    ]


def fake_complete(system, messages):
    last = messages[-1]["content"]

    if last.startswith("Function results:"):
        results = json.loads(last[len("Function results:"):])
        uptime = next((r["result"]["uptimeMs"] for r in results
                       if r.get("id") == "clock#now" and "result" in r), None)
        return surface([
            {"id": "root", "component": "Column", "children": ["title", "body", "note", "back"]},
            {"id": "title", "component": "Text", "text": "# Time"},
            {"id": "body", "component": "Text", "variant": "h1",
             "text": f"{uptime / 1000:.1f} s" if uptime is not None else "unknown"},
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
        text = re.sub(r"^Intent \(typed by the user\): ", "", last)

    if action and action["name"] == "increment":
        count = int(action["context"].get("count", 0)) + 1
        return json.dumps({"version": "1.0", "updateDataModel": {
            "surfaceId": "main", "path": "/count", "value": count}})
    if action and action["name"] == "home":
        text = "home"

    lowered = text.lower()
    if "time" in lowered:
        return json.dumps({"callFunction": {"id": "clock#now", "args": {}}})
    if "count" in lowered or "tap" in lowered:
        return surface([
            {"id": "root", "component": "Column", "children": ["title", "card", "tap", "back"]},
            {"id": "title", "component": "Text", "text": "# Counter"},
            {"id": "card", "component": "Card", "child": "count"},
            {"id": "count", "component": "Text", "variant": "h1", "text": {"@path": "/count"}},
            {"id": "tap", "component": "Button", "variant": "primary", "child": "tap_label",
             "action": {"event": {"name": "increment",
                                  "context": {"count": {"@path": "/count"}}}}},
            {"id": "tap_label", "component": "Text", "text": "Tap"},
            *back_button(),
        ], {"count": 0})
    if "shopping" in lowered:
        items = ["Milk", "Eggs", "Bread"]
        comps = [{"id": "root", "component": "Column",
                  "children": ["title", *[f"item{i}" for i in range(len(items))], "back"]},
                 {"id": "title", "component": "Text", "text": "# Shopping list"}]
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
            try:
                text = complete(req["system"], req["messages"])
                reply = {"type": "completion", "id": req["id"], "text": text}
            except Exception as e:  # report every failure to the kernel
                reply = {"type": "error", "id": req["id"], "error": str(e)}
            conn.sendall((json.dumps(reply) + "\n").encode())


def backend(name, model="claude-opus-5-5"):
    if name == "fake":
        return fake_complete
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


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: model_bridge.py SOCKET_PATH fake|anthropic")
    listen(sys.argv[1], backend(sys.argv[2]))
