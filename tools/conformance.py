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
  providers             conformance/cases/providers.yaml, against the stub
                        external provider (tools/provider_stub.py), and
                        without any provider
  provider-protocol     tools/provider_check.py run on the stub provider
  appfunctions-describe the same golden files, described for the model
  registry              signed Function bundles (docs/registry.md): honest
                        ones install, tampered ones are refused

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
import itertools
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import xml.etree.ElementTree as ET

import provider_check
import camera_stub
import provider_stub
import registry

try:
    import yaml
except ImportError:
    sys.exit("conformance.py needs PyYAML: pip install pyyaml")

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CONF = os.path.join(ROOT, "conformance")
BASELINE = os.path.join(CONF, "expected_failures.txt")
TARGET_DIR = os.path.join(ROOT, "kernel", "target", "conformance")
SMP = 1
KERNEL = os.path.join(TARGET_DIR, "aarch64-unknown-none", "debug", "gen-kernel")
# One app for the whole run: like a real app, its state outlives gen's reboots.
PROVIDER_APP = provider_stub.NotesApp()


# ------------------------------------------------------------------ cases

class Case:
    def __init__(self, name, ops, grade, skip=None, provider="stub", camera=False):
        self.name = name      # "suite/case"
        self.provider = provider  # what answers the provider link: stub, none, silent
        self.camera = camera  # boot with tools/camera_stub.py's test card on the camera link
        self.ops = ops        # sent to the kernel
        self.grade = grade    # observed ops -> None if passed, else a reason
        self.skip = skip      # a reason not to run it


BASIC_V1 = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"
BASIC_V09 = "https://a2ui.org/specification/v0_9/catalogs/basic/catalog.json"
BASIC_V08 = "https://a2ui.org/specification/v0_8/basic_catalog.json"


def canonical(version):
    parts = str(version).lstrip("v").replace("_", ".").split(".")
    return ".".join((parts + ["0"])[:2])


def a2ui_catalogs(case):
    """The catalogs a case runs with, built as the A2UI Python harness does
    (python/a2ui_core/tests/conformance/catalogs.py, get_catalogs_for_test_case).
    A catalog is sent as {catalogId, protocolVersion} plus either
    "basic": "full" | "components" (the kernel's built-in Basic Catalog, with
    or without its functions) or "doc" (an inline catalog)."""
    single_spec = case.get("catalog") if isinstance(case.get("catalog"), dict) else {}
    version = case.get("protocolVersion") or single_spec.get("protocolVersion") or next(
        (c["protocolVersion"] for c in case.get("catalogs") or [] if c.get("protocolVersion")), None) or "v0.9"
    v1 = canonical(version) == "1.0"

    def basic(cid, ver="1.0", part="full"):
        if canonical(ver) != "1.0":
            return {"catalogId": cid, "protocolVersion": str(ver)}
        return {"catalogId": cid, "protocolVersion": "1.0", "basic": part}

    cur_basic_id = BASIC_V1 if v1 else BASIC_V09
    base = {
        BASIC_V1: basic(BASIC_V1),
        BASIC_V09: basic(BASIC_V09, "v0.9"),
        BASIC_V08: basic(BASIC_V08, "v0.8"),
        "basic": basic("basic") if v1 else basic("basic", "v0.9"),
        "standard": basic("standard", "v0.9"),
        "v0.8:basic": basic("v0.8:basic", "v0.8"),
        "v0.9:basic": basic("v0.9:basic", "v0.9"),
        "v1.0:basic": basic("v1.0:basic"),
    }
    specified = {}
    for item in case.get("catalogs") or []:
        cid = item.get("catalogId")
        if not cid:
            continue
        ver = item.get("protocolVersion") or version
        if item.get("components") or item.get("functions"):
            doc = {k: item[k] for k in ("components", "functions", "$defs") if k in item}
            specified[cid] = {"catalogId": cid, "protocolVersion": str(ver), "doc": doc}
        else:
            specified[cid] = basic(cid, ver, "components")
    for path in case.get("catalogPaths") or []:
        if "basic/" in path:
            continue  # the Basic Catalog of the case's version, already in `base`
        c_json = json.load(open(os.path.join(CONF, "upstream", "a2ui", "catalogs", os.path.basename(path))))
        cid = c_json.get("catalogId") or "test-catalog"
        doc = {k: c_json[k] for k in ("components", "functions", "$defs") if k in c_json}
        specified[cid] = {"catalogId": cid, "protocolVersion": str(c_json.get("protocolVersion") or version), "doc": doc}
    single = case.get("catalog")
    if isinstance(single, dict) and isinstance(single.get("catalogSchema"), dict):
        single = {"protocolVersion": single.get("protocolVersion"), **single["catalogSchema"]}
    if isinstance(single, dict) and (single.get("components") or single.get("catalogId")):
        cid = single.get("catalogId") or f"catalog-{case.get('name')}"
        ver = single.get("protocolVersion") or version
        if single.get("components") or single.get("functions"):
            doc = {k: single[k] for k in ("components", "functions", "$defs") if k in single}
            doc.setdefault("functions", {})
            specified[cid] = {"catalogId": cid, "protocolVersion": str(ver), "doc": doc}
        else:
            specified[cid] = basic(cid, ver, "components")
    known = {**base, **specified}
    expect_error = case.get("expectError")
    catalog_error_case = isinstance(expect_error, dict) and expect_error.get("category") == "CatalogError"
    if not catalog_error_case:
        stack, scan_version = [case.get("messages") or case.get("payload")], None
        stack += [s.get("messages") or s.get("payload") for s in case.get("steps") or []]
        while stack:
            item = stack.pop(0)
            if isinstance(item, list):
                stack[:0] = item
                continue
            if not isinstance(item, dict):
                continue
            if isinstance(item.get("version"), str):
                scan_version = item["version"]
            if "messages" in item:
                stack.insert(0, item["messages"])
            cid = (item.get("createSurface") or {}).get("catalogId")
            if isinstance(cid, str) and cid and cid not in known:
                known[cid] = basic(cid, scan_version or version, "components")
    ordered = list(specified.values()) + [known[cur_basic_id]]
    ordered += [c for cid, c in known.items() if cid not in specified and cid != cur_basic_id]
    return ordered


VALIDATION_FLAGS = ("allowOrphanComponents", "allowDanglingReferences", "allowMissingRoot", "allowUnknownElements")


A2UI_SUITES = {
    # file -> suite name; message_processor is the suite gen was developed
    # against, the others were added afterwards as a held-out check.
    "message_processor_v1_0.yaml": "a2ui",
    "validator_v1_0.yaml": "a2ui-validator",
    "error_responses.yaml": "a2ui-errors",
    "composition_constraints.yaml": "a2ui-composition",
    "reserved_keys.yaml": "a2ui-reserved-keys",
    "data_model_pointers.yaml": "a2ui-data-pointers",
    "data_deletion.yaml": "a2ui-data-deletion",
    "validation_result.yaml": "a2ui-validation-result",
}


def a2ui_cases():
    cases = []
    for filename, suite in A2UI_SUITES.items():
        for case in yaml.safe_load(open(os.path.join(CONF, "upstream", "a2ui", filename))):
            cases.append(a2ui_case(suite, case))
    return cases


def a2ui_case(suite, case):
    name = f"{suite}/{case['name']}"
    action = case["action"]
    if action not in ("process_messages", "validate"):
        return Case(name, [], None, skip=f"action {action} is not run yet")

    def step_messages(step):
        if "messages" in step:
            return step["messages"]
        if "payload" in step:
            return step["payload"] if isinstance(step["payload"], list) else [step["payload"]]
        return [step["message"]] if "message" in step else []

    if "steps" not in case:
        steps = [{"messages": step_messages(case), "expect": case.get("expect") or {},
                  "expectError": case.get("expectError") or case.get("expect_error")}]
    else:
        steps = []
        for i, step in enumerate(case["steps"]):
            last = i == len(case["steps"]) - 1
            steps.append({
                "messages": step_messages(step),
                "validationConfig": step.get("validationConfig"),
                "expect": step.get("expect") or (case.get("expect") or {} if last else {}),
                "expectError": step.get("expectError") or step.get("expect_error")
                or (case.get("expectError") if last else None),
            })
    if action == "validate":
        # STRICT unless the case says strictMode: false (then RELAXED).
        relaxed = case.get("strictMode") is False
        validation = {f: relaxed for f in VALIDATION_FLAGS}
    elif "validationConfig" in case:
        validation = {f: bool(case["validationConfig"].get(f)) for f in VALIDATION_FLAGS}
    elif case.get("strictMode") or case.get("strict_mode"):
        validation = {f: False for f in VALIDATION_FLAGS}
    else:
        validation = None
    ops = [{"op": "a2ui.configure", "catalogs": a2ui_catalogs(case), "validation": validation}]
    for s in steps:
        op = {"op": "a2ui.process", "messages": s["messages"]}
        if s.get("validationConfig") is not None:
            op["validation"] = {f: bool(s["validationConfig"].get(f)) for f in VALIDATION_FLAGS}
        ops.append(op)
    return Case(name, ops, lambda obs, steps=steps: grade_a2ui(steps, obs[1:]))


# Error categories, as the A2UI Python harness maps them to exception
# classes, subclasses included (IntegrityError and RecursionError are
# ValidationErrors in a2ui.core.exceptions).
CATEGORY_ACCEPTS = {
    "ValidationError": {"ValidationError", "IntegrityError", "RecursionError"},
    "IntegrityError": {"IntegrityError", "RecursionError"},
    "ParseError": {"ParseError", "ExpressionError"},
}


def grade_error(expected, error):
    """None if `error` (gen's "Category: message") is the expected error."""
    if error is None:
        return f"expected an error ({expected})"
    category, _, message = error.partition(": ")
    if isinstance(expected, dict):
        want = expected.get("category")
        if want and category not in CATEGORY_ACCEPTS.get(want, {want}):
            return f"expected {want}, got {error}"
        text = "" if expected.get("code") else expected.get("message", "")
    else:
        text = str(expected)
    if text and not message_matches(text, error):
        return f"expected an error mentioning {text!r}, got {error}"
    return None


def message_matches(expected, actual):
    """The A2UI Python harness's _error_message_matches (errors.py): the
    suites state a message in one SDK's wording, and these alternations
    accept other wordings of the same condition."""
    e = expected.lower().replace('"', "'")
    a = actual.lower().replace('"', "'")
    return (e in a
            or ("not of type" in e and ("input should be" in a or "must be" in a))
            or ("is a required property" in e and "field required" in a)
            or ("orphan" in e and "not reachable" in a)
            or ("circular" in e and ("circular" in a or "self-reference" in a)))


def grade_a2ui(steps, observed):
    """Follows python/a2ui_core/tests/conformance/processing_cases.py in A2UI."""
    for i, (step, obs) in enumerate(zip(steps, observed)):
        at = f"step {i}: "
        if step["expectError"]:
            why = grade_error(step["expectError"], obs.get("error"))
            if why:
                return at + why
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
                if key not in ("exists", "components", "dataModel", "sendDataModel", "metadata"):
                    return at + f"surface field {key} is not reported by gen"
            for key in ("dataModel", "sendDataModel", "metadata"):
                if key in exp and got.get(key) != exp[key]:
                    return at + f"{key} {got.get(key)} != {exp[key]}"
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
            if key == "id":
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

        # The same metadata described for a model: every Function gets a
        # line, and recursive types do not hang the kernel.
        def grade_describe(obs, doc=doc):
            lines = obs[0].get("functions") if isinstance(obs[0], dict) else None
            if not isinstance(lines, list):
                return f"no description: {json.dumps(obs[0])[:200]}"
            want = len(doc.get("appfunction", []))
            if len(lines) != want or not all(isinstance(l, str) and "(" in l for l in lines):
                return f"{len(lines)} lines for {want} Functions: {json.dumps(lines)[:200]}"
            return None

        cases.append(Case("appfunctions-describe/" + os.path.basename(path)[:-4],
                          [{"op": "appfunctions.describe", "document": doc}], grade_describe))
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
            stem = os.path.splitext(os.path.basename(path))[0]
            suite = "appfunctions" if stem.startswith("appfunctions") else stem
            cases.append(Case(suite + "/" + case["name"], case["ops"], grade, provider=case.get("provider", "stub"),
                              camera=case.get("camera") == "stub"))
    return cases


def registry_cases():
    """Bundles built here and signed with a throwaway key: one honest, the
    rest each broken in one way gen must notice (kernel/src/registry.rs)."""
    import model_bridge  # noqa: PLC0415  the host's assembler
    try:
        code = model_bridge.assemble(model_bridge.DICE_CELL.replace("{BUG}", "nop")).hex()
    except (RuntimeError, ValueError) as e:
        return [Case("registry/all", [], lambda obs: None, skip=f"no assembler: {e}")]
    seed, other = bytes(range(32)), bytes(range(1, 33))
    dice = {"id": "dice#roll", "kind": "cell", "instructions": "Rolls a die. Result: {\"value\": 1..6}.",
            "grants": ["clock#now"], "code": code}
    example = [{"args": {}, "result": {"value": 4}, "exact": False}]

    def bundle(function=dice, examples=example, key=seed, publisher="conformance"):
        b = registry.make_bundle(function, examples, key, publisher)
        b.pop("note")
        return b

    honest = bundle()
    flipped = json.loads(json.dumps(honest))
    flipped["function"]["code"] = ("ff" if code[:2] != "ff" else "00") + code[2:]
    resigned_by_nobody = json.loads(json.dumps(flipped))
    resigned_by_nobody["digest"] = registry.digest_of(resigned_by_nobody)
    renamed = json.loads(json.dumps(honest))
    renamed["publisher"]["name"] = "gen official"
    foreign_key = json.loads(json.dumps(honest))
    foreign_key["publisher"]["key"] = registry.public_key(other).hex()
    proved = dict(dice, kind="proved", params=["total"], spec=None)
    proved.pop("grants")

    def case(name, ops, expect):
        def grade(obs):
            for i, (exp, got) in enumerate(zip(expect, obs)):
                why = match(exp, got)
                if why:
                    return f"op {i}: {why} (observed {json.dumps(got)[:200]})"
            return None if len(obs) >= len(expect) else f"only {len(obs)} results"
        return Case("registry/" + name, ops, grade, provider="none")

    check = lambda b, fid="dice#roll", op="registry.check": {"op": op, "id": fid, "bundle": b}  # noqa: E731
    return [
        case("honest_bundle_installs",
             [check(honest), check(honest, op="registry.pull"),
              {"op": "function.call", "id": "dice#roll", "args": {}},
              {"op": "function.call", "id": "registry#settings", "args": {}}],
             [{"ok": {"publisher": "conformance", "kind": "cell", "grants": ["clock#now"]}},
              {"installed": "dice#roll"},
              {"result": {"value": {"$type": "integer"}}},
              {"result": {"mode": "ask", "pulled": [{"id": "dice#roll", "publisher": "conformance"}]}}]),
        case("changed_code_is_refused", [check(flipped)], [{"refused": {"$contains": "digest"}}]),
        case("changed_code_with_new_digest_is_refused", [check(resigned_by_nobody)],
             [{"refused": {"$contains": "signature"}}]),
        case("renamed_publisher_is_refused", [check(renamed)], [{"refused": {"$contains": "digest"}}]),
        case("someone_elses_key_is_refused", [check(foreign_key)], [{"refused": {"$contains": "digest"}}]),
        case("wrong_function_is_refused", [check(honest, fid="dice#rolls")],
             [{"refused": {"$contains": "not dice#rolls"}}]),
        case("unknown_grant_is_refused", [check(bundle(dict(dice, grants=["net#send"])))],
             [{"refused": {"$contains": "net#send"}}]),
        case("proved_cell_needs_its_proof", [check(bundle(proved))],
             [{"refused": {"$contains": "proof"}}]),
        case("no_examples_is_refused", [check(bundle(examples=[]))], [{"refused": {"$contains": "examples"}}]),
        case("example_that_does_not_hold_is_refused",
             [check(bundle(dict(dice, id="dice#d6"), [{"args": {}, "result": {"value": "four"}, "exact": False}]),
                    fid="dice#d6", op="registry.pull"),
              {"op": "function.call", "id": "dice#d6", "args": {}}],
             [{"refused": {"$contains": "example 1"}}, {"error": {"$contains": "NotFound"}}]),
        case("registries_can_be_turned_off",
             [{"op": "function.call", "id": "registry#set", "args": {"mode": "off"}}],
             [{"result": {"mode": "off"}}]),
    ]


def match(exp, got, path=""):
    if isinstance(exp, dict) and "$none" in exp:
        if not isinstance(got, list):
            return f"{path} is not a list"
        hit = next((g for g in got if not match(exp["$none"], g)), None)
        return None if hit is None else f"{path}: an item matches but none should: {json.dumps(hit)[:80]}"
    if isinstance(exp, dict) and "$contains" in exp:
        ok = isinstance(got, str) and exp["$contains"] in got
        return None if ok else f"{path or '/'} does not contain {exp['$contains']!r}"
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


def boot_and_serve(queue, results, log, timeout, provider_mode="stub", guest=None, camera=False):
    """Boot once and serve cases from `queue` until the kernel stops.
    Returns the case it was running if the kernel died during one.

    `provider_mode` says what is on the provider link: the stub provider,
    nothing (no second console), or a peer that never answers."""
    tmp = tempfile.mkdtemp()
    sock_path = os.path.join(tmp, "link.sock")
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(sock_path)
    srv.listen(1)
    # The second console is the external provider link (docs/providers.md),
    # served by the stub provider. It must come after the host link.
    provider_path = os.path.join(tmp, "provider.sock")
    if provider_mode == "stub":
        provider = provider_stub.listen(provider_path, PROVIDER_APP)
    else:
        provider = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        provider.bind(provider_path)
        provider.listen(1)  # QEMU connects; nobody ever answers
    cmd = [
        # Started at EL2 with room for a guest, so every boot also runs the
        # hypervisor's self-test (docs/hypervisor.md); tools/qemu.py boots
        # at EL1, which keeps that path checked too.
        "qemu-system-aarch64", "-machine", "virt,virtualization=on", "-cpu", "cortex-a72",
        "-m", "384M", "-semihosting", "-display", "none", "-monitor", "none",
        "-serial", "file:" + os.path.join(tmp, "serial.log"),
        "-global", "virtio-mmio.force-legacy=false",
        "-device", "virtio-serial-device,id=linkbus",
        "-chardev", f"socket,id=link,path={sock_path}",
        "-device", "virtconsole,chardev=link,bus=linkbus.0",
        # Without bus=, QEMU would put this console on the first device as
        # a second port, which gen does not use.
        "-device", "virtio-serial-device,id=providerbus",
        "-chardev", f"socket,id=provider,path={provider_path}",
        "-device", "virtconsole,chardev=provider,bus=providerbus.0",
        "-kernel", KERNEL,
    ]
    if provider_mode == "none" or (guest and provider_mode == "stub"):
        cmd = cmd[:cmd.index("virtio-serial-device,id=providerbus") - 1] + ["-kernel", KERNEL]
    if guest and provider_mode == "stub":
        # The provider is the guest under gen's hypervisor instead of the
        # stub on the host (docs/hypervisor.md); gen finds the bundle at
        # guest physical 0x5400_0000 (kernel/src/guest.rs).
        cmd += ["-device", f"loader,file={guest},addr=0x54000000,force-raw=on"]
        if SMP > 1:
            # The guest gets SMP vCPUs, which needs GICv3, and gen the
            # device tree (an Image) to find the other cores (smp.rs).
            from image import raw_image  # noqa: PLC0415
            with open(KERNEL, "rb") as k:
                kernel = raw_image(k.read())
            image = os.path.join(tmp, "Image")
            with open(image, "wb") as k:
                k.write(kernel)
            cmd[cmd.index("virt,virtualization=on")] = "virt,virtualization=on,gic-version=3"
            cmd[cmd.index("-kernel") + 1] = image
            cmd += ["-smp", str(SMP), "-append", f"gen.vcpus={SMP}"]
    if camera:
        # The camera's console sits on a two-port bus (kernel/src/console.rs).
        camera_path = os.path.join(tmp, "camera.sock")
        camera_stub.listen(camera_path)
        at = cmd.index("-kernel")
        cmd[at:at] = [
            "-device", "virtio-serial-device,id=camerabus,max_ports=2",
            "-chardev", f"socket,id=camera,path={camera_path}",
            "-device", "virtconsole,chardev=camera,bus=camerabus.0",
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
        provider.close()
        with open(os.path.join(tmp, "serial.log"), errors="replace") as s:
            log.append(s.read())
    return current


def run(cases, timeout, guest=None):
    results, log = {}, []
    for mode, camera in itertools.product(("stub", "none", "silent"), (False, True)):
        queue = [c for c in cases if not c.skip and c.provider == mode and c.camera == camera]
        while queue:
            died_on = boot_and_serve(queue, results, log, timeout, mode, guest, camera)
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
    ap.add_argument("--smp", type=int, default=1,
                    help="with --guest: cores, and as many vCPUs for the guest (GICv3)")
    ap.add_argument("--guest", help="a guest bundle whose provider replaces the stub (gen-AppFunctions "
                    "builds it); use with -k provider")
    args = ap.parse_args()

    cases = a2ui_cases() + metadata_cases() + gen_cases() + registry_cases()
    if args.filter:
        cases = [c for c in cases if args.filter in c.name]
    if not args.no_build:
        build()
    started = time.time()
    global SMP
    SMP = args.smp
    results, log = run(cases, args.timeout, args.guest and os.path.abspath(args.guest))

    outcome = {}
    for c in cases:
        if c.skip:
            outcome[c.name] = ("skip", c.skip)
        elif results.get(c.name) is None:
            outcome[c.name] = ("fail", "the kernel crashed or hung")
        else:
            why = c.grade(results[c.name])
            outcome[c.name] = ("pass", None) if why is None else ("fail", why)

    # The provider protocol checker, run on the stub: it is what the real
    # provider in gen-AppFunctions is checked with, so it must hold here.
    for name, why in provider_check.check_stub():
        name = "provider-protocol/" + name
        if not args.filter or args.filter in name:
            outcome[name] = ("pass", None) if why is None else ("fail", why)

    baseline = set()
    if os.path.exists(BASELINE):
        baseline = {l.strip() for l in open(BASELINE) if l.strip() and not l.startswith("#")}
    if args.filter:
        baseline = {b for b in baseline if args.filter in b}
    failed = {n for n, (s, _) in outcome.items() if s == "fail"}
    regressions = sorted(failed - baseline)
    fixed = sorted(n for n in baseline & set(outcome) if outcome[n][0] == "pass")

    print(f"\nconformance: {len(outcome)} cases in {time.time() - started:.0f} s")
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
