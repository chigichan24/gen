#!/usr/bin/env python3
"""Assemble every Cell the demo can show and write site/web/demo/cells.json.

The page has no assembler of its own for these: the fake model's Cells, the
kernel's hand-written Cells and a Cell written by a real model are assembled
here with the same code as the host bridge (tools/model_bridge.py), so the
bytes are exactly what the kernel would run.
"""

import json
import os
import re
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import model_bridge  # noqa: E402


def builtin_cells():
    """The kernel's hand-written Cells from kernel/src/cells_builtin.rs."""
    src = open(os.path.join(ROOT, "kernel/src/cells_builtin.rs")).read()
    body = src.split('r#"', 1)[1].split('"#', 1)[0]
    # global_asm! uses format syntax: {{ and }} are literal braces.
    body = body.replace("{{", "{").replace("}}", "}")
    # Named `const` operands of the global_asm!, with the QEMU virt board's
    # values (the board the demo shows): RAM at 0x4000_0000, the kernel image
    # 0x8_0000 above it, a 2 MiB user window.
    consts = {"kernel_hi": (0x4000_0000 + 0x8_0000) >> 16, "window_hi": (2 << 20) >> 16}
    body = re.sub(r"\{(\w+)\}", lambda m: hex(consts[m.group(1)]) if m.group(1) in consts else m.group(0), body)
    cells = {}
    for name in ("hello", "snoop", "clock"):
        m = re.search(rf"cell_{name}_start:\n(.*?)cell_{name}_end:", body, re.S)
        source = m.group(1)
        cells[name] = {"source": source.strip("\n"), "code": model_bridge.assemble(source).hex()}
    return cells


def main():
    out = {"assembled": {}, "fake": {}, "builtin": builtin_cells(), "recorded": {}}

    def add(reply):
        asm = json.loads(reply)["cell"]["asm"]
        out["assembled"][asm] = model_bridge.assemble(asm).hex()
        return reply

    # The fake model's Cell for dice#roll: attempt 1 faults on purpose.
    out["fake"]["dice#roll"] = [
        add(model_bridge.fake_cell([{}])),
        add(model_bridge.fake_cell([{}, {}, {}])),
    ]

    # A Cell written by Claude in an isolated session during verification
    # (2026-12-13): it saw only the kernel's Cell prompt for money#split.
    asm = open(os.path.join(ROOT, "site/recorded/money_split.s")).read()
    reply = json.dumps({"cell": {
        "instructions": "Splits a bill. Args: {\"total\": int, \"people\": int > 0}. "
                        "Result: {\"each\": int, \"remainder\": int}.",
        "grants": [],
        "asm": asm,
    }})
    out["recorded"]["money#split"] = [add(reply)]

    path = os.path.join(ROOT, "site/web/demo/cells.json")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        json.dump(out, f, indent=1)
    print(f"wrote {path}: {len(out['assembled'])} generated, {len(out['builtin'])} built-in Cells")


if __name__ == "__main__":
    main()
