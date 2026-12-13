#!/usr/bin/env python3
"""Differential test of the proof-carrying Cell compiler (tools/pcc.py).

The compiler is trusted: Lean proves things about `Gen.Program.run`, and the
Cell must compute exactly that. This test makes random programs, asks Lean
for their results on edge-case arguments, runs the compiled AArch64 code in
an emulator (unicorn) with the kernel's calling convention, and checks that
every answer is either Lean's or one of the compiler's error objects, and
that an error object appears only when a 64-bit value really overflowed.

Usage: tools/pcc_selftest.py [--programs N] [--seed S]
Needs Lean (see proofs/README.md), clang, and `pip install unicorn`.
"""

import argparse
import json
import os
import random
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pcc  # noqa: E402
from model_bridge import assemble  # noqa: E402

I64_MIN, I64_MAX = pcc.I64_MIN, pcc.I64_MAX
EDGES = [0, 1, -1, 2, -2, 3, 7, -7, 10, 1000, -1000, 12345,
         I64_MAX, I64_MIN, I64_MAX - 1, I64_MIN + 1, 1 << 32, -(1 << 32), 1 << 62]
BINARY = ["add", "sub", "mul", "div", "mod", "lt", "eq"]


def rand_expr(rng, depth, in_list):
    if depth == 0 or rng.random() < 0.25:
        choice = rng.random()
        if choice < 0.4:
            return ["arg", rng.randrange(3)]
        if choice < 0.6 and in_list:
            return ["idx"]
        return ["lit", rng.choice(EDGES) if rng.random() < 0.3 else rng.randint(-20, 20)]
    if rng.random() < 0.15:
        return ["ite", rand_expr(rng, depth - 1, in_list), rand_expr(rng, depth - 1, in_list),
                rand_expr(rng, depth - 1, in_list)]
    return [rng.choice(BINARY), rand_expr(rng, depth - 1, in_list), rand_expr(rng, depth - 1, in_list)]


def rand_program(rng):
    fields = []
    for i in range(rng.randint(1, 3)):
        if rng.random() < 0.5:
            fields.append([f"f{i}", ["int", rand_expr(rng, 4, False)]])
        else:
            length = ["lit", rng.randint(-2, 6)] if rng.random() < 0.6 else ["mod", ["arg", 0], ["lit", 7]]
            fields.append([f"l{i}", ["list", length, rand_expr(rng, 4, True)]])
    return {"params": ["a", "b"], "fields": fields}


def lean_expr(e):
    op = e[0]
    if op == "lit":
        return f"(.lit ({e[1]}))"
    if op == "arg":
        return f"(.arg {e[1]})"
    if op == "idx":
        return ".idx"
    return f"(.{op} " + " ".join(lean_expr(x) for x in e[1:]) + ")"


def lean_program(p):
    fields = []
    for name, f in p["fields"]:
        body = f"(.int {lean_expr(f[1])})" if f[0] == "int" else f"(.list {lean_expr(f[1])} {lean_expr(f[2])})"
        fields.append(f"({json.dumps(name)}, {body})")
    return f"{{ params := {json.dumps(p['params'])}, fields := [{', '.join(fields)}] }}"


def lean_results(programs, arg_sets):
    lean, built = pcc.lean_env()
    lines = ["import Gen", "open Gen"]
    for i, p in enumerate(programs):
        lines.append(f"def p{i} : Program := {lean_program(p)}")
        for j, (a, b) in enumerate(arg_sets):
            lines.append(f'#eval IO.println ("R {i} {j} " ++ resultJson (p{i}.run [({a} : Int), ({b} : Int)]))')
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "T.lean")
        with open(path, "w") as f:
            f.write("\n".join(lines) + "\n")
        out = subprocess.run([lean, path], env=dict(os.environ, LEAN_PATH=built),
                             capture_output=True, text=True, timeout=600).stdout
    results = {}
    for line in out.splitlines():
        if line.startswith("R "):
            _, i, j, text = line.split(" ", 3)
            results[(int(i), int(j))] = text
    if len(results) != len(programs) * len(arg_sets):
        raise SystemExit("Lean did not evaluate every program:\n" + out[:3000])
    return results


def run_cell(code, args, out_cap=64 * 1024):
    from unicorn import Uc, UC_ARCH_ARM64, UC_MODE_ARM, UC_HOOK_INTR
    from unicorn.arm64_const import UC_ARM64_REG_X0, UC_ARM64_REG_X1, UC_ARM64_REG_X2, \
        UC_ARM64_REG_X3, UC_ARM64_REG_X8, UC_ARM64_REG_SP
    base, size = 0x47e00000, 2 * 1024 * 1024
    args_at, out_at = base + 0x100000, base + 0x110000
    uc = Uc(UC_ARCH_ARM64, UC_MODE_ARM)
    uc.mem_map(base, size)
    uc.mem_write(base, code)
    uc.mem_write(args_at, b"".join(v.to_bytes(8, "little", signed=True) for v in args))
    regs = {UC_ARM64_REG_X0: args_at, UC_ARM64_REG_X1: len(args), UC_ARM64_REG_X2: out_at,
            UC_ARM64_REG_X3: out_cap, UC_ARM64_REG_SP: base + size}
    for reg, value in regs.items():
        uc.reg_write(reg, value)
    exit_code = []

    def on_svc(uc, intno, _):
        assert uc.reg_read(UC_ARM64_REG_X8) == 0, "only exit is used"
        exit_code.append(uc.reg_read(UC_ARM64_REG_X0))
        uc.emu_stop()

    uc.hook_add(UC_HOOK_INTR, on_svc)
    uc.emu_start(base, base + len(code), count=5_000_000)
    assert exit_code, "the Cell did not exit"
    return bytes(uc.mem_read(out_at, exit_code[0])).decode()


def overflowed(program, args):
    """Does evaluating the program (Lean semantics) leave 64 bits anywhere?"""
    def ev(e, i):
        op = e[0]
        if op == "lit":
            v = e[1]
        elif op == "arg":
            v = args[e[1]] if e[1] < len(args) else 0
        elif op == "idx":
            v = i
        elif op == "ite":
            c = ev(e[1], i)
            v = ev(e[2], i) if c != 0 else ev(e[3], i)
        else:
            a, b = ev(e[1], i), ev(e[2], i)
            if op == "add": v = a + b
            elif op == "sub": v = a - b
            elif op == "mul": v = a * b
            elif op == "div": v = 0 if b == 0 else (a // b if b > 0 else -(a // -b))
            elif op == "mod": v = a if b == 0 else a - b * (0 if b == 0 else (a // b if b > 0 else -(a // -b)))
            elif op == "lt": v = int(a < b)
            else: v = int(a == b)
        if not I64_MIN <= v <= I64_MAX:
            raise OverflowError
        return v
    try:
        for _, f in program["fields"]:
            if f[0] == "int":
                ev(f[1], 0)
            else:
                for i in range(max(0, ev(f[1], 0))):
                    ev(f[2], i)
    except OverflowError:
        return True
    return False


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--programs", type=int, default=200)
    ap.add_argument("--seed", type=int, default=1)
    opts = ap.parse_args()
    rng = random.Random(opts.seed)
    programs = [rand_program(rng) for _ in range(opts.programs)]
    arg_sets = [(rng.choice(EDGES), rng.choice(EDGES)) for _ in range(4)] + [(1000, 3), (-7, 2), (7, -2), (-7, -2)]
    expected = lean_results(programs, arg_sets)
    checked = errors = 0
    for i, p in enumerate(programs):
        code = assemble(pcc.compile_program(p))
        for j, args in enumerate(arg_sets):
            got = run_cell(code, list(args))
            want = expected[(i, j)]
            if got == want:
                checked += 1
            elif got == '{"error":"OVERFLOW"}' and overflowed(p, args):
                errors += 1
            else:
                print(f"MISMATCH program {json.dumps(p)} args {args}\n  Lean: {want}\n  Cell: {got}")
                return 1
    print(f"pcc selftest: {checked} results equal Lean's, {errors} overflows stopped, "
          f"{len(programs)} programs x {len(arg_sets)} argument sets")
    return 0


if __name__ == "__main__":
    sys.exit(main())
