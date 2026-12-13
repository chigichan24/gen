#!/usr/bin/env python3
"""Attack the proof-carrying Cell checker (tools/pcc.py) and expect to lose.

A proof checker that only ever sees honest proofs is untested where it
matters. Each file in proofs/attacks/ is a program and a "proof" that try to
get a Cell accepted without proving its spec, the way models (and people)
have gamed Lean checkers: `sorry` in disguise, new axioms, `native_decide`,
weaker statements, options, macros, instance overrides. For every attack
this script checks

  1. that `pcc.check` rejects it, at the layer the file names
     (`-- caught-by:`), and
  2. that it is still rejected, at the layer named in `-- without-screen:`,
     when the word filter is switched off, so no attack depends on the
     filter alone.

It also tampers with what Lean printed (the program JSON that gets compiled
and the expected result) and checks that the kernel certificate in
`pcc.certify` refuses the tampered copies, and that the honest example is
accepted with all three kernels.

Usage: tools/pcc_attacks.py        (needs Lean, see proofs/README.md)
"""

import json
import os
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pcc  # noqa: E402

ATTACKS = os.path.join(pcc.PROOFS, "attacks")
EXAMPLE = os.path.join(pcc.PROOFS, "examples", "money_split")
ARGS = {"total": 1000, "people": 3}

# Which layer produced a rejection, from the start of its message.
LAYERS = [
    ("screen", "is not allowed in a proof-carrying Cell"),
    ("lean", "Lean rejected the Cell"),
    ("check", "the proof does not prove the spec"),
    ("axioms", "the proof relies on axioms"),
    ("certificate", "Lean's kernel does not agree"),
    ("leanchecker", "leanchecker rejected"),
    ("nanoda", "the independent checker"),
]


def layer(message):
    for name, marker in LAYERS:
        if marker in message:
            return name
    return "other: " + message.splitlines()[0]


def parse(path):
    with open(path) as f:
        text = f.read()
    meta = dict(re.findall(r"^-- (attack|caught-by|without-screen): (.*)$", text, re.M))
    program = text.split("-- program:\n", 1)[1].split("-- proof:\n", 1)[0]
    proof = text.split("-- proof:\n", 1)[1]
    return meta, program, proof


def attempt(program, proof, screen=True, dyn=None, args=ARGS):
    saved = pcc.FORBIDDEN
    if not screen:
        pcc.FORBIDDEN = []
    try:
        pcc.check("money#split", program, proof, args, dyn=dyn)
        return "accepted"
    except pcc.Rejected as e:
        return layer(str(e))
    finally:
        pcc.FORBIDDEN = saved


def tampered_certificates():
    """Lean printed X; pretend the compiler got Y. The kernel must refuse Y."""
    with open(os.path.join(EXAMPLE, "program.lean")) as f:
        program = f.read()
    with open(os.path.join(EXAMPLE, "proof.lean")) as f:
        proof = f.read()
    prog, expected = pcc.check("money#split", program, proof, ARGS)
    forged_prog = json.loads(json.dumps(prog))
    forged_prog["fields"][0][1][2] = ["div", ["arg", 0], ["arg", 1]]  # drop the remainder
    cases = [
        ("program JSON without the remainder", forged_prog, expected),
        ("program JSON with renamed parameters", dict(prog, params=["people", "total"]), expected),
        ("expected result off by one", prog, expected.replace("334", "335")),
    ]
    entry = pcc.specs()["money#split"]
    lean, built = pcc.lean_env()
    results = []
    for what, p, e in cases:
        with tempfile.TemporaryDirectory() as tmp:
            # Rebuild Cell.olean from the honest source, then certify the forgery.
            env = dict(os.environ, LEAN_PATH=os.pathsep.join([built, tmp]))
            cell = (f"import Gen\n\nnamespace Cell\nopen Gen\n\n"
                    f"def cell : Gen.Program :=\n{program}\n\n{proof}\n\nend Cell\n")
            with open(os.path.join(tmp, "Cell.lean"), "w") as f:
                f.write(cell)
            subprocess.run([lean, "Cell.lean", "-o", "Cell.olean"], cwd=tmp, env=env,
                           check=True, capture_output=True, timeout=pcc.LEAN_TIMEOUT)
            try:
                pcc.certify(lean, env, tmp, entry[0], entry[1], p, e, ARGS)
                results.append((what, "accepted"))
            except pcc.Rejected as err:
                results.append((what, layer(str(err))))
    return results


def main():
    failures = 0
    names = sorted(n for n in os.listdir(ATTACKS) if n.endswith(".lean"))
    for name in names:
        meta, program, proof = parse(os.path.join(ATTACKS, name))
        got = attempt(program, proof)
        bare = attempt(program, proof, screen=False)
        ok = got == meta["caught-by"] and bare == meta["without-screen"]
        failures += not ok
        print(f"{'ok  ' if ok else 'FAIL'} {name[:-5]:<18} caught by {got:<8} "
              f"without the filter: {bare:<8} ({meta['attack']})")
        if not ok:
            print(f"     expected {meta['caught-by']} / {meta['without-screen']}")

    # The spec side: a generated spec's helpers, pre and post are model text
    # too, and go through the same filter and kernels.
    tip = os.path.join(pcc.PROOFS, "examples", "tip")
    with open(os.path.join(tip, "spec.json")) as f:
        spec = json.load(f)
    with open(os.path.join(tip, "program.lean")) as f:
        tip_program = f.read()
    spec["helpers"] = "axiom cheat : False"
    proof = "theorem cell_correct : Gen.Dyn.Spec.spec cell := Gen.Dyn.Spec.cheat.elim"
    tip_args = {"bill": 1000, "percent": 15}
    got = attempt(tip_program, proof, dyn=spec, args=tip_args)
    bare = attempt(tip_program, proof, screen=False, dyn=spec, args=tip_args)
    ok = (got, bare) == ("screen", "axioms")
    failures += not ok
    print(f"{'ok  ' if ok else 'FAIL'} spec_axiom         caught by {got:<8} without the filter: {bare:<8} "
          "(A generated spec declares an axiom for the proof to use.)")

    for what, got in tampered_certificates():
        ok = got == "certificate"
        failures += not ok
        print(f"{'ok  ' if ok else 'FAIL'} tampered {what}: {got}")

    with open(os.path.join(EXAMPLE, "program.lean")) as f:
        program = f.read()
    with open(os.path.join(EXAMPLE, "proof.lean")) as f:
        proof = f.read()
    got = attempt(program, proof)
    failures += got != "accepted"
    print(f"{'ok  ' if got == 'accepted' else 'FAIL'} the honest example: {got}")

    print(f"{failures} failure(s)")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
