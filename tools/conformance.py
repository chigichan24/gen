#!/usr/bin/env python3
"""Check gen's compatibility with A2UI and Android AppFunctions.

Builds the kernel with `--features conformance`, boots it in QEMU, serves it
one case at a time over virtio-console, and grades what it observed. See
docs/compatibility.md.

Suites:
  a2ui                  conformance/upstream/a2ui/message_processor_v1_0.yaml
                        (the A2UI project's own conformance suite)
  appfunctions-metadata every golden app_functions XML from the androidx
                        AppFunctions compiler, imported and exported again
  appfunctions          gen's own cases in conformance/cases/

conformance/expected_failures.txt lists the cases gen fails today. The run
fails on any other failure (a regression) and on any listed case that now
passes; --update-baseline rewrites the list.

Examples:
  tools/conformance.py
  tools/conformance.py -k appfunctions -v
  tools/conformance.py --update-baseline
"""

import argparse
import glob
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import xml.etree.ElementTree as ET

try:
    import yaml
except ImportError:
    sys.exit("conformance.py needs PyYAML: pip install pyyaml")

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CONF = os.path.join(ROOT, "conformance")
BASELINE = os.path.join(CONF, "expected_failures.txt")
TARGET_DIR = os.path.join(ROOT, "kernel", "target", "conformance")
KERNEL = os.path.join(TARGET_DIR, "aarch64-unknown-none", "debug", "gen-kernel")


# ------------------------------------------------------------------ cases

class Case:
    def __init__(self, name, ops, grade, skip=None):
        self.name = name      # "suite/case"
        self.ops = ops        # sent to the kernel
        self.grade = grade    # observed ops -> None if passed, else a reason
        self.skip = skip      # a reason not to run it


def a2ui_cases():
    path = os.path.join(CONF, "upstream", "a2ui", "message_processor_v1_0.yaml")
    cases = []
    for case in yaml.safe_load(open(path)):
        name = "a2ui/" + case["name"]
        if case["action"] != "process_messages":
            cases.append(Case(name, [], None, skip=f"action {case['action']} is not run yet"))
            continue
        if "messages" in case or "payload" in case:
            steps = [{
                "messages": case.get("messages") or [case["payload"]],
                "expect": case.get("expect") or {},
                "expectError": case.get("expectError"),
            }]
        else:
            steps = []
            for i, step in enumerate(case["steps"]):
                last = i == len(case["steps"]) - 1
                steps.append({
                    "messages": step.get("messages") or [],
                    "expect": step.get("expect") or (case.get("expect") or {} if last else {}),
                    "expectError": step.get("expectError") or (case.get("expectError") if last else None),
                })
        ops = [{"op": "a2ui.process", "messages": s["messages"]} for s in steps]
        cases.append(Case(name, ops, lambda obs, steps=steps: grade_a2ui(steps, obs)))
    return cases


def grade_a2ui(steps, observed):
    """Follows python/a2ui_core/tests/conformance/processing_cases.py in A2UI."""
    for i, (step, obs) in enumerate(zip(steps, observed)):
        at = f"step {i}: "
        if step["expectError"]:
            if obs.get("error") is None:
                return at + f"expected an error ({step['expectError'].get('category', '?')}), got none"
            continue
        if obs.get("error") is not None:
            return at + f"unexpected error: {obs['error']}"
        surfaces = obs.get("surfaces", {})
        for sid, exp in (step["expect"].get("surfaces") or {}).items():
            exp = exp or {}
            if exp.get("exists") is False:
                if sid in surfaces:
                    return at + f"surface {sid} should not exist"
                continue
            if sid not in surfaces:
                return at + f"surface {sid} is missing"
            got = surfaces[sid]
            for key in exp:
                if key not in ("exists", "components", "dataModel"):
                    return at + f"surface field {key} is not reported by gen"
            if "dataModel" in exp and got.get("dataModel") != exp["dataModel"]:
                return at + f"dataModel {got.get('dataModel')} != {exp['dataModel']}"
            if "components" in exp:
                why = grade_components(exp["components"], got.get("components", []))
                if why:
                    return at + f"surface {sid}: {why}"
    return None


def grade_components(expected, got_list):
    got = {c.get("id"): c for c in got_list}
    items = (list(expected.items()) if isinstance(expected, dict)
             else [(c.get("id"), c) for c in expected])
    for cid, exp in items:
        if cid not in got:
            return f"component {cid} is missing"
        for key, value in (exp or {}).items():
            if key in ("id", "@metadata"):
                continue
            have = got[cid].get(key)
            if have != value and not (isinstance(have, int) and str(have) == value):
                return f"component {cid}.{key} is {have!r}, expected {value!r}"
    if isinstance(expected, list) and len(got) != len(items):
        return f"{len(got)} components, expected {len(items)}"
    return None


LIST_TAGS = {"appfunction", "parameters", "properties", "dataTypes", "required", "enumValues", "allOf"}


def xml_to_json(element):
    """AppFunctions XML -> JSON with the same names (docs/compatibility.md)."""
    if len(element) == 0:
        return element.text or ""
    out = {}
    for child in element:
        value = xml_to_json(child)
        if child.tag in LIST_TAGS:
            out.setdefault(child.tag, []).append(value)
        elif child.tag in out:
            raise ValueError(f"<{child.tag}> repeats but is not a known list")
        else:
            out[child.tag] = value
    return out


def metadata_cases():
    cases = []
    for path in sorted(glob.glob(os.path.join(CONF, "upstream", "androidx-appfunctions", "*.xml"))):
        name = "appfunctions-metadata/" + os.path.basename(path)[:-4]
        doc = xml_to_json(ET.parse(path).getroot())

        def grade(obs, doc=doc):
            if "error" in obs[0]:
                return "refused: " + obs[0]["error"]
            if obs[0].get("document") != doc:
                return "changed in the round trip: " + diff(doc, obs[0].get("document"))
            return None

        cases.append(Case(name, [{"op": "appfunctions.roundtrip", "document": doc}], grade))
    return cases


def diff(a, b, path=""):
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            if k not in b:
                return f"{path}/{k} lost"
            if k not in a:
                return f"{path}/{k} added"
            if a[k] != b[k]:
                return diff(a[k], b[k], f"{path}/{k}")
    if isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        for i, (x, y) in enumerate(zip(a, b)):
            if x != y:
                return diff(x, y, f"{path}/{i}")
    return f"{path}: {json.dumps(a)[:80]} != {json.dumps(b)[:80]}"


def gen_cases():
    cases = []
    for path in sorted(glob.glob(os.path.join(CONF, "cases", "*.yaml"))):
        for case in yaml.safe_load(open(path)):
            def grade(obs, expect=case["expect"]):
                for i, (exp, got) in enumerate(zip(expect, obs)):
                    why = match(exp, got)
                    if why:
                        return f"op {i}: {why} (observed {json.dumps(got)[:200]})"
                return None
            cases.append(Case("appfunctions/" + case["name"], case["ops"], grade))
    return cases


def match(exp, got, path=""):
    if isinstance(exp, dict) and "$present" in exp:
        return None if got is not None else f"{path or '/'} is missing"
    if isinstance(exp, dict) and "$type" in exp:
        kinds = {"integer": int, "string": str, "object": dict, "array": list}
        ok = isinstance(got, kinds[exp["$type"]]) and not isinstance(got, bool)
        return None if ok else f"{path} is not {exp['$type']}"
    if isinstance(exp, dict):
        if not isinstance(got, dict):
            return f"{path} is not an object"
        for k, v in exp.items():
            why = match(v, got.get(k), f"{path}/{k}")
            if why:
                return why
        return None
    if isinstance(exp, list):
        if not isinstance(got, list):
            return f"{path} is not a list"
        for i, item in enumerate(exp):
            if all(match(item, g) for g in got):
                return f"{path}: no item matches #{i}"
        return None
    return None if exp == got else f"{path} is {got!r}, expected {exp!r}"


# ------------------------------------------------------------------ running

def build():
    subprocess.run(
        ["cargo", "build", "--features", "conformance", "--target-dir", TARGET_DIR],
        cwd=os.path.join(ROOT, "kernel"), check=True)


def boot_and_serve(queue, results, log, timeout):
    """Boot once and serve cases from `queue` until the kernel stops.
    Returns the case it was running if the kernel died during one."""
    tmp = tempfile.mkdtemp()
    sock_path = os.path.join(tmp, "link.sock")
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(sock_path)
    srv.listen(1)
    cmd = [
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "128M", "-semihosting", "-display", "none", "-monitor", "none",
        "-serial", "file:" + os.path.join(tmp, "serial.log"),
        "-global", "virtio-mmio.force-legacy=false",
        "-device", "virtio-serial-device",
        "-chardev", f"socket,id=link,path={sock_path}",
        "-device", "virtconsole,chardev=link",
        "-kernel", KERNEL,
    ]
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    srv.settimeout(timeout)
    current = None
    try:
        conn, _ = srv.accept()
        conn.settimeout(timeout)
        f = conn.makefile("rwb")
        while True:
            line = f.readline()
            if not line:
                break
            req = json.loads(line)
            if req.get("result") is not None and current is not None:
                results[current.name] = req["result"]["observed"]
                current = None
            if req["type"] == "conformance.reboot" or not queue:
                reply = {"type": "done"}
                current = None
            else:
                current = queue.pop(0)
                reply = {"type": "case", "case": {"name": current.name, "ops": current.ops}}
            reply["id"] = req["id"]
            f.write((json.dumps(reply) + "\n").encode())
            f.flush()
            if reply["type"] == "done":
                break
    except (socket.timeout, OSError) as e:
        print(f"conformance: lost the kernel: {e}", file=sys.stderr)
    finally:
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
        with open(os.path.join(tmp, "serial.log"), errors="replace") as s:
            log.append(s.read())
    return current


def run(cases, timeout):
    queue = [c for c in cases if not c.skip]
    results, log = {}, []
    while queue:
        died_on = boot_and_serve(queue, results, log, timeout)
        if died_on is not None:
            results[died_on.name] = None  # the kernel crashed or hung on it
    return results, "".join(log)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("-k", dest="filter", help="only cases whose name contains this")
    ap.add_argument("-v", "--verbose", action="store_true", help="print every failure")
    ap.add_argument("--update-baseline", action="store_true")
    ap.add_argument("--no-build", action="store_true")
    ap.add_argument("--timeout", type=float, default=30, help="seconds the kernel may stay silent")
    ap.add_argument("--report", help="write a JSON report here")
    args = ap.parse_args()

    cases = a2ui_cases() + metadata_cases() + gen_cases()
    if args.filter:
        cases = [c for c in cases if args.filter in c.name]
    if not args.no_build:
        build()
    started = time.time()
    results, log = run(cases, args.timeout)

    outcome = {}
    for c in cases:
        if c.skip:
            outcome[c.name] = ("skip", c.skip)
        elif results.get(c.name) is None:
            outcome[c.name] = ("fail", "the kernel crashed or hung")
        else:
            why = c.grade(results[c.name])
            outcome[c.name] = ("pass", None) if why is None else ("fail", why)

    baseline = set()
    if os.path.exists(BASELINE):
        baseline = {l.strip() for l in open(BASELINE) if l.strip() and not l.startswith("#")}
    if args.filter:
        baseline = {b for b in baseline if args.filter in b}
    failed = {n for n, (s, _) in outcome.items() if s == "fail"}
    regressions = sorted(failed - baseline)
    fixed = sorted(n for n in baseline & set(outcome) if outcome[n][0] == "pass")

    print(f"\nconformance: {len(cases)} cases in {time.time() - started:.0f} s")
    suites = {}
    for name, (status, _) in outcome.items():
        suites.setdefault(name.split("/")[0], {"pass": 0, "fail": 0, "skip": 0})[status] += 1
    for suite, n in suites.items():
        run_count = n["pass"] + n["fail"]
        print(f"  {suite:24} {n['pass']:4} / {run_count:<4} pass   ({n['skip']} not run)")
    for name in regressions if not args.verbose else sorted(failed):
        mark = "REGRESSION" if name in regressions else "known"
        print(f"  {mark}: {name}: {outcome[name][1]}")
    for name in fixed:
        print(f"  now passing: {name}")
    if args.report:
        with open(args.report, "w") as r:
            json.dump({"outcome": outcome, "serial": log}, r, indent=1)

    if args.update_baseline:
        if args.filter:
            sys.exit("--update-baseline needs the full run, without -k")
        with open(BASELINE, "w") as b:
            b.write("# Cases gen fails today; see docs/compatibility.md.\n"
                    "# Regenerate with: tools/conformance.py --update-baseline\n")
            for name in sorted(failed):
                b.write(name + "\n")
        print(f"conformance: wrote {len(failed)} expected failures")
        return
    if regressions or fixed:
        if fixed:
            print("conformance: update the baseline with --update-baseline")
        sys.exit(1)


if __name__ == "__main__":
    main()
