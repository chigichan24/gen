#!/usr/bin/env python3
"""Proof-carrying Cells: check a model's proof with Lean, then compile.

A Function with a spec in proofs/Gen/Specs/ gets a proof-carrying Cell. The
model answers with a program in gen's Cell language (proofs/Gen/Cell.lean)
and a Lean proof that the program meets the spec. This module

  1. rejects source that could change how Lean reads the check (macros,
     options, axioms, `#` commands and the like),
  2. elaborates the program and proof as their own module, then checks, in
     a module written here, that the proof has exactly the spec's type and
     uses no axioms beyond Lean's standard three,
  3. asks Lean for the program as JSON and for its result on the test
     arguments,
  4. certifies those answers: Lean's kernel proves by `rfl` that the JSON
     is the proved `cell` and that the result is `cell.run` of the
     arguments, then the whole result is checked again by two more kernels
     (`leanchecker` replays it, `nanoda`, an independent checker written in
     Rust, re-checks the exported declarations; see `certify`), and
  5. compiles the program to AArch64 assembly (trusted, see `compile`).

The kernel test-runs the compiled Cell and compares its output with Lean's
result, so a compiler bug shows up as a failed Cell, not a wrong answer.
See docs/verification.md.

Usage:
  tools/pcc.py specs
  tools/pcc.py check money#split PROGRAM.lean PROOF.lean '{"total":1000,"people":3}'
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROOFS = os.path.join(ROOT, "proofs")
SPECS = os.path.join(PROOFS, "Gen", "Specs")
LEAN_TIMEOUT = 120
ERROR = re.compile(r":\d+:\d+: error")
ALLOWED_AXIOMS = {"propext", "Classical.choice", "Quot.sound"}

# Words that could change what Lean checks, run code at check time, or
# assume instead of prove. The model's text may contain none of them.
FORBIDDEN = [
    r"#", r"@\[", r"\bimport\b", r"\bnamespace\b", r"\bsection\b", r"\bend\b",
    r"\bmacro\b", r"\bmacro_rules\b", r"\bsyntax\b", r"\belab\b", r"\belab_rules\b",
    r"\bnotation\b", r"\binfixl?\b", r"\binfixr\b", r"\bprefix\b", r"\bpostfix\b",
    r"\bset_option\b", r"\baxiom\b", r"\bunsafe\b", r"\bpartial\b", r"\bopaque\b",
    r"\bextern\b", r"\bimplemented_by\b", r"\binitialize\b", r"\bbuiltin_initialize\b",
    r"\battribute\b", r"\brun_(?:cmd|tac|elab|meta)\b", r"\bsorry\b", r"\badmit\b", r"\bnative_decide\b",
    r"\bLean\.", r"\bdeclare_\w+", r"\bscoped\b", r"\blocal\b",
]


class Rejected(Exception):
    """The program or proof was not accepted; the message goes to the model."""


# ------------------------------------------------------------------- specs

def specs():
    """{function id: (Lean module, spec constant, source)} from proofs/Gen/Specs."""
    found = {}
    for name in sorted(os.listdir(SPECS)):
        if not name.endswith(".lean"):
            continue
        with open(os.path.join(SPECS, name)) as f:
            source = f.read()
        m = re.search(r"^-- function: (\S+)$", source, re.M)
        d = re.search(r"^-- description: (.*)$", source, re.M)
        ns = re.search(r"^namespace (\S+)$", source, re.M)
        if m and ns:
            module = "Gen.Specs." + name[:-5]
            found[m.group(1)] = (module, ns.group(1) + ".spec", source, d.group(1) if d else "")
    return found


def available():
    """Can this host check proofs? Without Lean, Functions get ordinary Cells."""
    return bool(shutil.which("lean") or os.environ.get("GEN_LEAN"))


def descriptions():
    return [{"id": fid, "description": entry[3]} for fid, entry in specs().items()] if available() else []


def language_source():
    """The part of Cell.lean the model needs: the language and its meaning."""
    with open(os.path.join(PROOFS, "Gen", "Cell.lean")) as f:
        source = f.read()
    return source.split("/-! ## Export for the compiler")[0].rstrip() + "\n\nend Gen\n"


def spec_for(function_id):
    entry = specs().get(function_id)
    if entry is None or not available():
        return None
    module, constant, source, _ = entry
    return {"spec": source, "language": language_source(), "theorem": f"theorem cell_correct : {constant} cell"}


# ------------------------------------------------------------------- Lean

def lean_env():
    lean = shutil.which("lean") or os.environ.get("GEN_LEAN")
    if not lean:
        raise RuntimeError("Lean is not installed on the host (see proofs/README.md)")
    # With elan, `lean` is a shim that picks the toolchain from the current
    # directory's lean-toolchain; checks run in a temporary directory, so
    # resolve the real binary for proofs/ once here.
    prefix = subprocess.run([lean, "--print-prefix"], cwd=PROOFS, capture_output=True, text=True, timeout=600)
    real = os.path.join(prefix.stdout.strip(), "bin", "lean")
    if prefix.returncode == 0 and os.path.exists(real):
        lean = real
    built = os.path.join(PROOFS, ".lake", "build", "lib", "lean")
    if not os.path.exists(os.path.join(built, "Gen.olean")):
        lake = shutil.which("lake") or os.path.join(os.path.dirname(lean), "lake")
        subprocess.run([lake, "build"], cwd=PROOFS, check=True, capture_output=True, timeout=600)
    return lean, built


def screen(text, what):
    for pattern in FORBIDDEN:
        m = re.search(pattern, text)
        if m:
            raise Rejected(f"{what} uses `{m.group(0)}`, which is not allowed in a proof-carrying Cell")


def lean_messages(output, limit=4000):
    text = output.strip()
    return text if len(text) <= limit else text[:limit] + "\n... (cut)"


# ------------------------------------------------------- generated specs
#
# A Function nobody wrote a spec for gets one from a spec model. The model
# writes only the bodies of `pre` and `post` (and optional helper defs); the
# signatures, `spec` itself and the example theorems are written here, so a
# generated spec always has this shape:
#
#   def pre (x y : Int) : Prop := ...
#   def post (x y : Int) (out : List (String × Value)) : Prop := ...
#   def spec (p : Program) : Prop :=
#     p.params = ["x", "y"] ∧ ∀ x y : Int, pre x y → post x y (p.run [x, y])
#
# Every example the user is shown becomes a theorem `pre args ∧ post args
# result`, and every wrong answer a theorem `pre args ∧ ¬ post args result`.
# A spec that does not accept its examples or does not reject its wrong
# answers never reaches the user.

DYN_MODULE, DYN_NAMESPACE = "GenDynSpec", "Gen.Dyn.Spec"
IDENT = re.compile(r"^[a-z][a-z0-9_]{0,31}$")
LEAN_KEYWORDS = {"at", "by", "do", "end", "fun", "have", "if", "in", "let", "match", "open", "show",
                 "then", "else", "with", "from", "where", "def", "theorem", "out", "pre", "post", "spec", "p"}
EXAMPLE_TACTIC = "first | decide | (simp [{names}]) | (simp [{names}] <;> omega) | (simp [{names}] <;> decide)"


def lean_value(result, what):
    if not isinstance(result, dict) or not result:
        raise Rejected(f"{what}: a result must be a non-empty JSON object")
    fields = []
    for key, value in result.items():
        if isinstance(value, int) and not isinstance(value, bool):
            fields.append(f"({json.dumps(key, ensure_ascii=False)}, .int ({value}))")
        elif isinstance(value, list) and all(isinstance(v, int) and not isinstance(v, bool) for v in value):
            fields.append(f"({json.dumps(key, ensure_ascii=False)}, .list [{', '.join(f'({v})' for v in value)}])")
        else:
            raise Rejected(f"{what}: field {key!r} must be an integer or a list of integers")
    return "[" + ", ".join(fields) + "]"


def dyn_source(spec):
    """The Lean module for a generated spec (dict from the spec model)."""
    if isinstance(spec, str):
        spec = json.loads(spec)
    params = spec.get("params")
    if (not isinstance(params, list) or not 1 <= len(params) <= 8 or len(set(params)) != len(params)
            or not all(isinstance(x, str) and IDENT.match(x) and x not in LEAN_KEYWORDS for x in params)):
        raise Rejected("params must be 1 to 8 distinct lowercase identifiers (not Lean keywords)")
    pre, post, helpers = spec.get("pre"), spec.get("post"), spec.get("helpers", "")
    if not isinstance(pre, str) or not isinstance(post, str) or not isinstance(helpers, str):
        raise Rejected("pre and post must be Lean source strings")
    for text, what in ((pre, "pre"), (post, "post"), (helpers, "helpers")):
        screen(text, what)
    examples, wrong = spec.get("examples", []), spec.get("wrong", [])
    if not isinstance(examples, list) or not 1 <= len(examples) <= 6:
        raise Rejected("give 1 to 6 examples")
    if not isinstance(wrong, list) or len(wrong) > 6:
        raise Rejected("give at most 6 wrong answers")

    ps = " ".join(params)
    names = ", ".join(["pre", "post", *re.findall(r"\bdef\s+(\w+)", helpers)])
    tactic = EXAMPLE_TACTIC.format(names=names)

    def args_of(case, what):
        args = case.get("args") if isinstance(case, dict) else None
        if not isinstance(args, dict) or set(args) != set(params) or not all(
                isinstance(v, int) and not isinstance(v, bool) and I64_MIN <= v <= I64_MAX for v in args.values()):
            raise Rejected(f"{what}: args must give every parameter ({', '.join(params)}) as a 64-bit integer")
        return " ".join(f"({args[x]})" for x in params)

    theorems = []
    for i, case in enumerate(examples, 1):
        a = args_of(case, f"example {i}")
        out = lean_value(case.get("result"), f"example {i}")
        theorems.append(f"/-- Example {i}: the spec accepts this answer. -/\n"
                        f"theorem example_{i} : pre {a} ∧ post {a} {out} := by\n  {tactic}")
    for i, case in enumerate(wrong, 1):
        a = args_of(case, f"wrong answer {i}")
        out = lean_value(case.get("result"), f"wrong answer {i}")
        theorems.append(f"/-- Wrong answer {i}: the spec rejects this answer. -/\n"
                        f"theorem wrong_{i} : pre {a} ∧ ¬ post {a} {out} := by\n  {tactic}")

    body = f"""import Gen

namespace {DYN_NAMESPACE}
open Gen

{helpers.strip()}

def pre ({ps} : Int) : Prop :=
{pre.strip()}

def post ({ps} : Int) (out : List (String × Value)) : Prop :=
{post.strip()}

def spec (p : Program) : Prop :=
  p.params = {json.dumps(params)} ∧
  ∀ {ps} : Int, pre {ps} → post {ps} (p.run [{', '.join(params)}])

{chr(10).join(chr(10) + t for t in theorems).strip()}

end {DYN_NAMESPACE}
"""
    return body


def compile_dyn(spec, tmp, lean, built):
    """Compile a generated spec into `tmp`; raise Rejected with Lean's messages."""
    source = dyn_source(spec)
    with open(os.path.join(tmp, DYN_MODULE + ".lean"), "w") as f:
        f.write(source)
    env = dict(os.environ, LEAN_PATH=os.pathsep.join([built, tmp]))
    run = subprocess.run([lean, DYN_MODULE + ".lean", "-o", DYN_MODULE + ".olean"], cwd=tmp, env=env,
                         capture_output=True, text=True, timeout=LEAN_TIMEOUT)
    out = run.stdout + run.stderr
    if run.returncode != 0 or ERROR.search(out):
        # Line numbers point into the module; show it so they make sense.
        lines = source.splitlines()
        numbered = "\n".join(f"{n:3} | {line}" for n, line in enumerate(lines, 1))
        # Name the example or wrong answer whose theorem failed.
        verdicts = []
        for n in sorted({int(m) for m in re.findall(DYN_MODULE + r"\.lean:(\d+):", out)}):
            owner = next((l for l in reversed(lines[:n]) if l.startswith("theorem ")), "")
            m = re.match(r"theorem (example|wrong)_(\d+)", owner)
            if m and m.group(1) == "example":
                verdicts.append(f"example {m.group(2)} is not accepted by the spec (or its args fail pre)")
            elif m:
                verdicts.append(f"wrong answer {m.group(2)} is not rejected by the spec (or its args fail pre)")
        summary = "".join(v + "\n" for v in dict.fromkeys(verdicts))
        raise Rejected("Lean rejected the spec:\n" + summary + lean_messages(out.replace(DYN_MODULE + ".lean", "spec"))
                       + "\n\nThe spec module as checked:\n" + numbered)
    return source


def check_spec(spec):
    """Check a generated spec. Returns what the implementation model needs."""
    lean, built = lean_env()
    with tempfile.TemporaryDirectory() as tmp:
        source = compile_dyn(spec, tmp, lean, built)
    return {"lean": source, "theorem": f"theorem cell_correct : {DYN_NAMESPACE}.spec cell"}


def check(function_id, program, proof, test_args, dyn=None):
    """Check `proof` for `program` against the spec of `function_id`, or
    against the generated spec `dyn` when given.

    Returns (program as a dict, expected result JSON text for `test_args`).
    Raises Rejected with Lean's messages when the check fails."""
    if dyn is not None:
        module, constant = DYN_MODULE, DYN_NAMESPACE + ".spec"
    else:
        entry = specs().get(function_id)
        if entry is None:
            raise Rejected(f"{function_id} has no spec")
        module, constant, _, _ = entry
    screen(program, "the program")
    screen(proof, "the proof")
    if not re.search(r"\btheorem\s+cell_correct\b", proof):
        raise Rejected("the proof must declare `theorem cell_correct`")
    if not isinstance(test_args, dict) or not all(
            isinstance(k, str) and isinstance(v, int) and not isinstance(v, bool) for k, v in test_args.items()):
        raise Rejected("test arguments must be a JSON object of integers")

    lean, built = lean_env()
    with tempfile.TemporaryDirectory() as tmp:
        if dyn is not None:
            compile_dyn(dyn, tmp, lean, built)
        imports = f"import {module}\n" if dyn is not None else ""
        cell = (f"import Gen\n{imports}\nnamespace Cell\nopen Gen\n\n"
                f"def cell : Gen.Program :=\n{program}\n\n{proof}\n\nend Cell\n")
        with open(os.path.join(tmp, "Cell.lean"), "w") as f:
            f.write(cell)
        env = dict(os.environ, LEAN_PATH=os.pathsep.join([built, tmp]))
        run = subprocess.run([lean, "Cell.lean", "-o", "Cell.olean"], cwd=tmp, env=env,
                             capture_output=True, text=True, timeout=LEAN_TIMEOUT)
        if run.returncode != 0 or ERROR.search(run.stdout):
            raise Rejected("Lean rejected the Cell:\n" + lean_messages(run.stdout + run.stderr))

        pairs = ", ".join(f"({json.dumps(k)}, ({v} : Int))" for k, v in test_args.items())
        check_src = f"""import Gen
import Cell

theorem gen_check : @_root_.{constant} _root_.Cell.cell := _root_.Cell.cell_correct

#print axioms gen_check

def gen_test_args : List (String × Int) := [{pairs}]
#eval IO.println ("GEN-PROGRAM " ++ _root_.Gen.Program.toJson _root_.Cell.cell)
#eval IO.println ("GEN-EXPECTED " ++ _root_.Gen.resultJson (_root_.Cell.cell.run
  (_root_.Cell.cell.params.map fun n => (gen_test_args.lookup n).getD 0)))
"""
        with open(os.path.join(tmp, "Check.lean"), "w") as f:
            f.write(check_src.replace("import Gen\n", f"import Gen\nimport {module}\n", 1))
        run = subprocess.run([lean, "Check.lean"], cwd=tmp, env=env,
                             capture_output=True, text=True, timeout=LEAN_TIMEOUT)
        out = run.stdout
        if run.returncode != 0 or ERROR.search(out):
            raise Rejected("the proof does not prove the spec:\n" + lean_messages(out + run.stderr))
        axioms = re.search(r"depends on axioms: \[([^\]]*)\]", out)
        used = {a.strip() for a in axioms.group(1).split(",")} if axioms else set()
        if not used <= ALLOWED_AXIOMS:
            raise Rejected(f"the proof relies on axioms {sorted(used - ALLOWED_AXIOMS)}")
        prog = re.search(r"^GEN-PROGRAM (.*)$", out, re.M)
        expected = re.search(r"^GEN-EXPECTED (.*)$", out, re.M)
        if not prog or not expected:
            raise Rejected("Lean did not print the program:\n" + lean_messages(out))
        prog_json, expected_text = json.loads(prog.group(1)), expected.group(1)
        certify(lean, env, tmp, module, constant, prog_json, expected_text, test_args)
        return prog_json, expected_text


# ------------------------------------------------------------ certificate
#
# `#eval` above runs Lean's compiler, not its kernel, and the program JSON it
# prints is what gets compiled. `certify` closes that gap and does not rely
# on one checker: it writes `Validate.lean`, whose theorems say (by `rfl`,
# so the kernel evaluates them) that the printed JSON *is* `Cell.cell` and
# the printed result *is* `Cell.cell.run` of the test arguments. Then it
# replays the modules in the kernel with `leanchecker` and has `nanoda`, an
# independent type checker that ships with the Lean toolchain, check the
# spec theorem and both certificates from an export. Every step fails closed.

CERT_TIMEOUT = 120


def lean_str(s):
    """A Lean string literal for `s`. Only printable text is accepted."""
    if any(ord(c) < 0x20 or ord(c) == 0x7f for c in s):
        raise Rejected(f"name {s!r} contains control characters")
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def lean_int(n):
    if not isinstance(n, int) or isinstance(n, bool):
        raise Rejected(f"bad integer {n!r}")
    return f"({n} : Int)"


def lean_expr(e):
    if not isinstance(e, list) or not e:
        raise Rejected(f"bad expression {e!r}")
    op, args = e[0], e[1:]
    arity = {"lit": 1, "arg": 1, "idx": 0, "ite": 3}.get(op, 2)
    if len(args) != arity:
        raise Rejected(f"bad expression {e!r}")
    if op == "lit":
        return f"(Gen.Expr.lit {lean_int(args[0])})"
    if op == "arg":
        if not isinstance(args[0], int) or isinstance(args[0], bool) or args[0] < 0:
            raise Rejected(f"bad expression {e!r}")
        return f"(Gen.Expr.arg {args[0]})"
    if op == "idx":
        return "Gen.Expr.idx"
    if op not in ("add", "sub", "mul", "div", "mod", "lt", "eq", "ite"):
        raise Rejected(f"unknown expression {op!r}")
    return f"(Gen.Expr.{op} " + " ".join(lean_expr(a) for a in args) + ")"


def lean_program(prog):
    """`prog` (as exported) written back as a Lean term."""
    fields = []
    for entry in prog["fields"]:
        name, f = entry
        if f[0] == "int" and len(f) == 2:
            body = f"Gen.Field.int {lean_expr(f[1])}"
        elif f[0] == "list" and len(f) == 3:
            body = f"Gen.Field.list {lean_expr(f[1])} {lean_expr(f[2])}"
        else:
            raise Rejected(f"bad field {f!r}")
        fields.append(f"({lean_str(name)}, {body})")
    params = ", ".join(lean_str(p) for p in prog["params"])
    return f"({{ params := [{params}], fields := [{', '.join(fields)}] }} : Gen.Program)"


def lean_result(expected_text):
    """Lean's printed result (`Gen.resultJson`) as a `List (String × Value)` term."""
    try:
        pairs = json.loads(expected_text, object_pairs_hook=list)
    except ValueError:
        raise Rejected("Lean printed a result that is not JSON")
    items = []
    for name, v in pairs:
        if isinstance(v, list):
            value = "Gen.Value.list [" + ", ".join(lean_int(x) for x in v) + "]"
        else:
            value = f"Gen.Value.int {lean_int(v)}"
        items.append(f"({lean_str(name)}, {value})")
    return "([" + ", ".join(items) + "] : List (String × Gen.Value))"


def tool(name, lean):
    """A binary from the same Lean toolchain as `lean`."""
    path = os.path.join(os.path.dirname(lean), name)
    if not os.path.exists(path):
        raise RuntimeError(f"{name} is missing from the Lean toolchain at {os.path.dirname(lean)}")
    return path


def certify(lean, env, tmp, module, constant, prog, expected_text, test_args):
    # leanchecker starts `lean` itself, from PATH. With elan that is a shim
    # that finds no toolchain in the temporary directory, so put this
    # toolchain's bin first.
    env = dict(env, PATH=os.pathsep.join([os.path.dirname(lean), env.get("PATH", "")]))
    args = [test_args.get(p, 0) for p in prog["params"]]
    validate = f"""import Gen
import {module}
import Cell

set_option maxRecDepth 100000

theorem gen_check : @_root_.{constant} _root_.Cell.cell := _root_.Cell.cell_correct

theorem gen_program : _root_.Cell.cell = {lean_program(prog)} := rfl

theorem gen_expected :
    _root_.Cell.cell.run [{", ".join(lean_int(a) for a in args)}] = {lean_result(expected_text)} := rfl
"""
    with open(os.path.join(tmp, "Validate.lean"), "w") as f:
        f.write(validate)
    run = subprocess.run([lean, "Validate.lean", "-o", "Validate.olean"], cwd=tmp, env=env,
                         capture_output=True, text=True, timeout=CERT_TIMEOUT)
    if run.returncode != 0 or ERROR.search(run.stdout):
        raise Rejected("Lean's kernel does not agree with what it printed:\n" + lean_messages(run.stdout + run.stderr))

    # Replay every declaration of the model's modules (a generated spec
    # too), and of the certificate, in Lean's kernel from the .olean files.
    modules = ([module] if module == DYN_MODULE else []) + ["Cell", "Validate"]
    for mod in modules:
        run = subprocess.run([tool("leanchecker", lean), mod], cwd=tmp, env=env,
                             capture_output=True, text=True, timeout=CERT_TIMEOUT)
        if run.returncode != 0:
            raise Rejected(f"leanchecker rejected {mod}:\n" + lean_messages(run.stdout + run.stderr))

    # A second, independent kernel: export the three theorems with
    # everything they depend on, and check them with nanoda.
    names = ["gen_check", "gen_program", "gen_expected"]
    export = os.path.join(tmp, "cell.ndjson")
    with open(export, "w") as f:
        run = subprocess.run([tool("leanexport", lean), "Validate", "--"] + names, cwd=tmp, env=env,
                             stdout=f, stderr=subprocess.PIPE, text=True, timeout=CERT_TIMEOUT)
    if run.returncode != 0:
        raise Rejected("leanexport failed:\n" + lean_messages(run.stderr))
    config = os.path.join(tmp, "nanoda.json")
    with open(config, "w") as f:
        json.dump({"export_file_path": export, "use_stdin": False,
                   "permitted_axioms": sorted(ALLOWED_AXIOMS), "unpermitted_axiom_hard_error": True,
                   "nat_extension": True, "string_extension": True,
                   "pp_declars": ["gen_check"], "pp_to_stdout": True,
                   "pp_options": {"proofs": False, "width": 1000},
                   "print_success_message": True}, f)
    run = subprocess.run([tool("nanoda_bin", lean), config], cwd=tmp,
                         capture_output=True, text=True, timeout=CERT_TIMEOUT)
    if run.returncode != 0 or "with no errors" not in run.stdout:
        raise Rejected("the independent checker (nanoda) rejected the proof:\n" + lean_messages(run.stdout + run.stderr))
    statement = f"theorem gen_check : {constant} Cell.cell"
    if not re.search(r"^" + re.escape(statement) + r" :=", run.stdout, re.M):
        raise Rejected("the independent checker saw a different statement:\n" + lean_messages(run.stdout))


# --------------------------------------------------------------- compiler
#
# Trusted. Calling convention of a compiled Cell (set up by the kernel,
# cell::run_proved):
#   x0 = pointer to the arguments as i64, in `params` order; x1 = their count
#   x2 = result buffer, x3 = its size
# The Cell writes the JSON object `Gen.resultJson (cell.run args)` and exits
# with its length. If a 64-bit operation would overflow, or the result does
# not fit, it writes {"error":"OVERFLOW"} or {"error":"RESULT_TOO_LARGE"}
# instead, so it never returns a value different from Lean's.

I64_MIN, I64_MAX = -(1 << 63), (1 << 63) - 1
MAX_DEPTH = 64
MAX_FIELDS = 32


class Compiler:
    def __init__(self, params):
        self.params = params
        self.lines = []
        self.labels = 0
        self.strings = []

    def emit(self, line):
        self.lines.append("    " + line)

    def label(self):
        self.labels += 1
        return f".L{self.labels}"

    def string(self, text):
        name = f"s_{len(self.strings)}"
        self.strings.append((name, text))
        return name

    def mov_imm(self, reg, value):
        bits = value & ((1 << 64) - 1)
        self.emit(f"movz {reg}, #{bits & 0xffff}")
        for shift in (16, 32, 48):
            part = (bits >> shift) & 0xffff
            if part:
                self.emit(f"movk {reg}, #{part}, lsl #{shift}")

    def expr(self, e, depth=0):
        """Evaluate `e` into x0. Uses x1..x3 and the stack."""
        if depth > MAX_DEPTH:
            raise Rejected("the program is nested too deeply")
        if not isinstance(e, list) or not e:
            raise Rejected(f"bad expression {e!r}")
        op, args = e[0], e[1:]
        binary = {"add", "sub", "mul", "div", "mod", "lt", "eq"}
        if op == "lit":
            n = args[0]
            if not I64_MIN <= n <= I64_MAX:
                raise Rejected(f"literal {n} does not fit in 64 bits")
            self.mov_imm("x0", n)
        elif op == "arg":
            k = args[0]
            if k < len(self.params):
                self.emit(f"ldr x0, [x19, #{8 * k}]")
            else:
                self.emit("mov x0, #0")  # List.getD k 0
        elif op == "idx":
            self.emit("mov x0, x23")
        elif op in binary:
            self.expr(args[0], depth + 1)
            self.emit("str x0, [sp, #-16]!")
            self.expr(args[1], depth + 1)
            self.emit("mov x1, x0")
            self.emit("ldr x0, [sp], #16")
            self.binary(op)
        elif op == "ite":
            other, done = self.label(), self.label()
            self.expr(args[0], depth + 1)
            self.emit(f"cbz x0, {other}")
            self.expr(args[1], depth + 1)
            self.emit(f"b {done}")
            self.lines.append(f"{other}:")
            self.expr(args[2], depth + 1)
            self.lines.append(f"{done}:")
        else:
            raise Rejected(f"unknown expression {op!r}")

    def binary(self, op):
        """x0 = x0 <op> x1, with Lean's Int semantics or a jump to overflow."""
        if op == "add":
            self.emit("adds x0, x0, x1")
            self.emit("b.vs overflow")
        elif op == "sub":
            self.emit("subs x0, x0, x1")
            self.emit("b.vs overflow")
        elif op == "mul":
            self.emit("mul x2, x0, x1")
            self.emit("smulh x3, x0, x1")
            self.emit("cmp x3, x2, asr #63")
            self.emit("b.ne overflow")
            self.emit("mov x0, x2")
        elif op in ("div", "mod"):
            self.emit("bl ediv" if op == "div" else "bl emod")
        elif op == "lt":
            self.emit("cmp x0, x1")
            self.emit("cset x0, lt")
        elif op == "eq":
            self.emit("cmp x0, x1")
            self.emit("cset x0, eq")

    def program(self, fields):
        if len(fields) > MAX_FIELDS:
            raise Rejected("too many result fields")
        self.emit("mov x23, #0")
        self.put("{")
        for i, (name, field) in enumerate(fields):
            if not isinstance(name, str):
                raise Rejected("field names must be strings")
            self.put(("," if i else "") + json.dumps(name, ensure_ascii=False) + ":")
            kind = field[0]
            if kind == "int":
                self.emit("mov x23, #0")
                self.expr(field[1])
                self.emit("bl put_int")
            elif kind == "list":
                loop, first, done = self.label(), self.label(), self.label()
                self.emit("mov x23, #0")
                self.expr(field[1])
                self.emit("mov x24, x0")       # length; <= 0 means empty
                self.put("[")
                self.emit("mov x23, #0")
                self.lines.append(f"{loop}:")
                self.emit("cmp x23, x24")
                self.emit(f"b.ge {done}")
                self.emit(f"cbz x23, {first}")
                self.put(",")
                self.lines.append(f"{first}:")
                self.emit("str x24, [sp, #-16]!")
                self.expr(field[2])
                self.emit("bl put_int")
                self.emit("ldr x24, [sp], #16")
                self.emit("add x23, x23, #1")
                self.emit(f"b {loop}")
                self.lines.append(f"{done}:")
                self.put("]")
            else:
                raise Rejected(f"unknown field kind {kind!r}")
        self.put("}")

    def put(self, text):
        name = self.string(text)
        self.emit(f"adr x0, {name}")
        self.emit(f"mov x1, #{len(text.encode())}")
        self.emit("bl put_str")


RUNTIME = r"""
finish:
    mov x0, x22
    mov x8, #0
    svc #0
overflow:
    mov x22, #0
    adr x0, s_overflow
    mov x1, #20
    bl put_raw
    b finish
too_large:
    mov x22, #0
    adr x0, s_too_large
    mov x1, #28
    bl put_raw
    b finish

// put_str(x0 = bytes, x1 = length): append to the result or stop.
put_str:
    add x9, x22, x1
    add x9, x9, #28                 // always leave room for an error object
    cmp x9, x21
    b.hi too_large
put_raw:
    cbz x1, 2f
1:  ldrb w9, [x0], #1
    strb w9, [x20, x22]
    add x22, x22, #1
    subs x1, x1, #1
    b.ne 1b
2:  ret

// put_int(x0): append x0 in decimal. Uses x9..x12 and 32 bytes of stack.
put_int:
    str x30, [sp, #-48]!
    mov x10, x0
    cmp x10, #0
    b.ge 1f
    neg x10, x10                    // INT64_MIN stays 2^63 as unsigned
1:  add x11, sp, #48                // digits are written backwards
    mov x12, #10
2:  udiv x9, x10, x12
    msub x13, x9, x12, x10
    add x13, x13, #48
    strb w13, [x11, #-1]!
    mov x10, x9
    cbnz x10, 2b
    cmp x0, #0
    b.ge 3f
    mov x13, #45                    // '-'
    strb w13, [x11, #-1]!
3:  mov x0, x11
    add x1, sp, #48
    sub x1, x1, x11
    bl put_str
    ldr x30, [sp], #48
    ret

// ediv(x0 = a, x1 = b) -> x0 = a / b as Lean's Int division.
ediv:
    cbz x1, 2f
    mov x9, #-1
    cmp x1, x9
    b.ne 1f
    mov x9, #0x8000000000000000
    cmp x0, x9
    b.eq overflow                   // INT64_MIN / -1
1:  sdiv x9, x0, x1
    msub x10, x9, x1, x0            // truncated remainder
    cmp x10, #0
    b.ge 3f
    cmp x1, #0
    b.gt 4f
    add x9, x9, #1
    b 3f
4:  sub x9, x9, #1
3:  mov x0, x9
    ret
2:  mov x0, #0                      // x / 0 = 0
    ret

// emod(x0 = a, x1 = b) -> x0 = a % b as Lean's Int remainder.
emod:
    cbz x1, 2f                      // x % 0 = x
    sdiv x9, x0, x1                 // INT64_MIN / -1 gives INT64_MIN: fine here
    msub x10, x9, x1, x0
    cmp x10, #0
    b.ge 1f
    cmp x1, #0
    b.gt 3f
    sub x10, x10, x1                // + |b| for b < 0
    b 1f
3:  add x10, x10, x1
1:  mov x0, x10
2:  ret

s_overflow:  .ascii "{\"error\":\"OVERFLOW\"}"
s_too_large: .ascii "{\"error\":\"RESULT_TOO_LARGE\"}"
"""


def asm_string(text):
    return text.encode().decode("latin-1").replace("\\", "\\\\").replace('"', '\\"')


def compile_program(prog):
    """AArch64 assembly (GNU syntax) for a program exported by Lean."""
    params = prog.get("params")
    fields = prog.get("fields")
    if not isinstance(params, list) or not isinstance(fields, list):
        raise Rejected("bad program")
    c = Compiler(params)
    c.lines.append("_start:")
    c.emit("mov x19, x0")    # arguments (i64 array)
    c.emit("mov x20, x2")    # result buffer
    c.emit("mov x21, x3")    # its size
    c.emit("mov x22, #0")    # bytes written
    c.emit(f"cmp x1, #{len(params)}")
    c.emit("b.ne overflow")  # the kernel decoded a different number of params
    c.program(fields)
    c.emit("b finish")
    out = "\n".join(c.lines) + "\n" + RUNTIME
    out += "\n".join(f'{name}: .ascii "{asm_string(text)}"' for name, text in c.strings) + "\n"
    return out


# --------------------------------------------------------------- the bridge

def prove(function_id, program, proof, test_args, spec=None):
    """Everything the kernel needs: assembly, params and the expected result.
    `test_args` may be JSON text; only its integer fields are used."""
    if isinstance(test_args, str):
        try:
            test_args = json.loads(test_args)
        except ValueError:
            test_args = {}
    if isinstance(test_args, dict):
        test_args = {k: v for k, v in test_args.items()
                     if isinstance(v, int) and not isinstance(v, bool) and I64_MIN <= v <= I64_MAX}
    prog, expected = check(function_id, program, proof, test_args, dyn=spec)
    return {"asm": compile_program(prog), "params": prog["params"], "expected": expected}


def main(argv):
    if len(argv) >= 1 and argv[0] == "specs":
        for fid, (module, constant, _, _) in specs().items():
            print(f"{fid}: {constant} ({module})")
        return 0
    if len(argv) == 5 and argv[0] == "check":
        _, fid, program, proof, args = argv
        with open(program) as f:
            program = f.read()
        with open(proof) as f:
            proof = f.read()
        try:
            result = prove(fid, program, proof, json.loads(args))
        except Rejected as e:
            print(f"rejected: {e}", file=sys.stderr)
            return 1
        print(result["asm"])
        print(f"// params: {result['params']}\n// expected: {result['expected']}")
        return 0
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
