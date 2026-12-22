#!/usr/bin/env python3
"""Run the Kani harnesses in verify/ and refuse vacuous proofs.

A model-checking proof can pass for the wrong reason: if a harness's
`kani::assume` rules out every input, or the interesting branch is never
reached, every assertion holds trivially. Kani reports `kani::cover!`
conditions it cannot reach as UNSATISFIABLE but still calls the run
successful. This script runs `cargo kani` and fails unless every harness
verified and every cover condition was SATISFIED, so each harness shows it
reaches the cases it is about (see docs/verification.md, docs/prior-art.md).

The memory layout differs per board (kernel/src/isolation.rs), so the
harnesses run once for every board.

A harness the solver cannot decide would otherwise run until CI gives up
after hours, so each one has HARNESS_TIMEOUT and fails when it passes it.

Usage: tools/kani_check.py [extra cargo kani arguments]
"""

import os
import re
import subprocess
import sys

VERIFY = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "verify")


# cargo arguments that select each board (verify/Cargo.toml features).
BOARDS = {"QEMU virt": [], "Pixel 4": ["--features", "board-pixel4"],
          "Pixel 8": ["--features", "board-pixel8"]}

# The slowest harness takes a minute or two; one that needs far more is
# stuck on something a SAT solver is bad at (two unknowns multiplied, say).
HARNESS_TIMEOUT = "10m"


def main(argv):
    results = []
    for board, features in BOARDS.items():
        print(f"== {board}", flush=True)
        results.append(check(features + argv))
    return max(results)


def check(argv):
    run = subprocess.run(["cargo", "kani", "-Z", "unstable-options", "--harness-timeout", HARNESS_TIMEOUT, *argv], cwd=VERIFY, capture_output=True, text=True)
    out = run.stdout + run.stderr
    harnesses = re.findall(r"^Checking harness (\S+)\.\.\.$", out, re.M)
    covers = re.findall(r"^Check \d+: (\S+\.cover\.\d+)\n\s+- Status: (\w+)\n\s+- Description: \"([^\"]*)\"", out, re.M)
    bad = [(name, status, desc) for name, status, desc in covers if status != "SATISFIED"]
    without = sorted({h for h in harnesses if not any(c[0].startswith(h + ".cover") for c in covers)})
    print(f"{len(harnesses)} harnesses, {len(covers)} cover conditions, {len(bad)} not reached")
    for name, status, desc in bad:
        print(f"  {status}: {name} ({desc})")
    for h in without:
        print(f"  no cover condition: {h}")
    for h in re.findall(r"^Checking harness (\S+)\.\.\.$(?:(?!^Checking harness )[\s\S])*?^CBMC timed out", out, re.M):
        print(f"  no answer within {HARNESS_TIMEOUT}: {h}")
    summary = re.search(r"^Complete - .*$", out, re.M)
    print(summary.group(0) if summary else out[-2000:])
    return 0 if run.returncode == 0 and not bad and not without and harnesses else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
