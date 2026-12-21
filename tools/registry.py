#!/usr/bin/env python3
"""Publish gen Functions to a Function registry, and read them back.

A registry is a directory of static files (docs/registry.md), served from
anywhere: a local checkout, GitHub Pages, any HTTPS host.

  index.json                {"format": "gen-registry/1",
                             "functions": {"dice#roll": ["<digest>", ...]},
                             "collections": {"camera": {"title": ..., "needs": [device
                                 Function ids], "functions": [ids]}}}  (optional)
  functions/<digest>.json   one signed bundle (format gen-function/1)

The loop that extends a device and the loop that develops gen are the same
loop: a Cell a device generated on a function fault, and a Cell a developer
wrote by hand, are published the same way and pulled the same way.

  tools/registry.py keygen                       # your publisher key
  tools/registry.py publish --store tmp/gen.img --id dice#roll --to ../gen-registry
  tools/registry.py publish --asm cell.s --id dice#roll --grants clock#now \\
      --instructions "..." --example '{"args": {}, "result": {"value": 3}}' --to DIR
  tools/registry.py publish --from other.json --id money#split --to DIR
                                                 # someone's Function, under your key
  tools/registry.py list ../gen-registry         # what a registry offers
  tools/registry.py verify ../gen-registry       # every bundle checks out,
                                                 # proofs re-checked by Lean
  tools/registry.py find ../gen-registry dice#roll

gen itself checks every bundle it is offered (kernel/src/registry.rs): the
host that fetches bundles is not trusted. Only the standard library is
used, including the Ed25519 signer below.
"""

import argparse
import datetime
import hashlib
import json
import os
import sys
import urllib.request

FORMAT = "gen-function/1"
INDEX_FORMAT = "gen-registry/1"
DEFAULT_KEY = os.path.expanduser("~/.config/gen/publisher.key")
SECTOR = 512


# ------------------------------------------------- Ed25519 (RFC 8032, 5.1)
# A small, slow, straightforward implementation: publishing signs a few
# bundles, and verification on the device uses a vetted crate.

_P = 2 ** 255 - 19
_L = 2 ** 252 + 27742317777372353535851937790883648493
_D = -121665 * pow(121666, _P - 2, _P) % _P
_I = pow(2, (_P - 1) // 4, _P)


def _inv(x):
    return pow(x, _P - 2, _P)


def _xrecover(y):
    xx = (y * y - 1) * _inv(_D * y * y + 1)
    x = pow(xx, (_P + 3) // 8, _P)
    if (x * x - xx) % _P != 0:
        x = x * _I % _P
    if x % 2 != 0:
        x = _P - x
    return x


_BY = 4 * _inv(5) % _P
_B = (_xrecover(_BY), _BY, 1, _xrecover(_BY) * _BY % _P)


def _add(p, q):
    x1, y1, z1, t1 = p
    x2, y2, z2, t2 = q
    a = (y1 - x1) * (y2 - x2) % _P
    b = (y1 + x1) * (y2 + x2) % _P
    c = 2 * t1 * t2 * _D % _P
    d = 2 * z1 * z2 % _P
    e, f, g, h = b - a, d - c, d + c, b + a
    return (e * f % _P, g * h % _P, f * g % _P, e * h % _P)


def _mul(s, p):
    q = (0, 1, 1, 0)
    while s > 0:
        if s & 1:
            q = _add(q, p)
        p = _add(p, p)
        s >>= 1
    return q


def _encode(p):
    x, y, z, _ = p
    zi = _inv(z)
    x, y = x * zi % _P, y * zi % _P
    return (y | ((x & 1) << 255)).to_bytes(32, "little")


def _expand(seed):
    h = hashlib.sha512(seed).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    return a, h[32:]


def public_key(seed):
    a, _ = _expand(seed)
    return _encode(_mul(a, _B))


def sign(seed, message):
    a, prefix = _expand(seed)
    pk = _encode(_mul(a, _B))
    r = int.from_bytes(hashlib.sha512(prefix + message).digest(), "little") % _L
    rs = _encode(_mul(r, _B))
    k = int.from_bytes(hashlib.sha512(rs + pk + message).digest(), "little") % _L
    s = (r + k * a) % _L
    return rs + s.to_bytes(32, "little")


def _decode(b):
    y = int.from_bytes(b, "little") & ((1 << 255) - 1)
    x = _xrecover(y)
    if (x & 1) != (b[31] >> 7):
        x = _P - x
    p = (x, y, 1, x * y % _P)
    if (-x * x + y * y - 1 - _D * x * x * y * y) % _P != 0:
        raise ValueError("not a point")
    return p


def verify(key, message, signature):
    """Used only by `verify` here, to catch a broken bundle before gen
    does; gen re-checks with its own verifier."""
    if len(signature) != 64 or len(key) != 32:
        return False
    try:
        a, r = _decode(key), _decode(signature[:32])
    except ValueError:
        return False
    s = int.from_bytes(signature[32:], "little")
    if s >= _L:
        return False
    k = int.from_bytes(hashlib.sha512(signature[:32] + key + message).digest(), "little") % _L
    return _encode(_mul(s, _B)) == _encode(_add(r, _mul(k, a)))


# ---------------------------------------------------------------- bundles

def canonical(value):
    """The same bytes as serde_json's `to_string` on gen (sorted keys)."""
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def signed_body(bundle):
    return {"function": bundle["function"], "examples": bundle["examples"],
            "publisher": bundle["publisher"]}


def digest_of(bundle):
    return hashlib.sha256(canonical(signed_body(bundle)).encode()).hexdigest()


def make_bundle(function, examples, seed, publisher, note=None):
    bundle = {
        "format": FORMAT,
        "function": function,
        "examples": examples,
        "publisher": {"name": publisher, "key": public_key(seed).hex()},
    }
    digest = digest_of(bundle)
    bundle["digest"] = digest
    bundle["signature"] = sign(seed, f"{FORMAT}:{digest}".encode()).hex()
    # Not signed: for people browsing the registry, not for gen.
    bundle["note"] = {"published": datetime.date.today().isoformat(), **(note or {})}
    return bundle


def check_bundle(bundle):
    """Why a bundle would be refused, or None. gen checks more (grants
    against the device, and runs the examples)."""
    if bundle.get("format") != FORMAT:
        return "wrong format"
    digest = digest_of(bundle)
    if bundle.get("digest") != digest:
        return "digest does not match"
    key = bytes.fromhex(bundle["publisher"]["key"])
    if not verify(key, f"{FORMAT}:{digest}".encode(), bytes.fromhex(bundle["signature"])):
        return "signature does not verify"
    if bundle["function"].get("kind") == "proved" and "proof" not in bundle:
        return "a proved Cell needs its proof"
    if not bundle["examples"]:
        return "no examples"
    return None


def recheck_proof(bundle):
    """Lean, again: the proof must check against the spec, the proved
    program must compile to exactly the bundle's code, and Lean's value of
    the program must be each example's result. Why not, or None."""
    import model_bridge  # noqa: PLC0415  the assembler gen's host uses
    import pcc  # noqa: PLC0415
    f = bundle["function"]
    if f.get("kind") != "proved":
        return "not a proved Cell"
    if not pcc.available():
        return "Lean is not installed here"
    spec = f.get("spec")
    for i, example in enumerate(bundle["examples"], 1):
        try:
            proved = pcc.prove(f["id"], bundle["proof"]["program"], bundle["proof"]["proof"],
                               example["args"], spec=spec)
        except Exception as e:  # pcc.Rejected and friends
            return f"Lean rejects the proof: {str(e)[:300]}"
        if model_bridge.assemble(proved["asm"]).hex() != f["code"]:
            return "the proved program does not compile to the bundle's code"
        if json.loads(proved["expected"]) != example["result"]:
            return f"example {i}: Lean computes {proved['expected']}, the bundle says {json.dumps(example['result'])}"
    return None


# ---------------------------------------------------------------- the Store

def read_store(path):
    """The JSON document of a gen Store disk (kernel/src/store.rs)."""
    with open(path, "rb") as f:
        header = f.read(SECTOR)
        if header[:8] != b"GENSTORE":
            raise SystemExit(f"{path} is not a gen Store")
        length = int.from_bytes(header[12:16], "little")
        return json.loads(f.read(length))


def from_store(doc, fid):
    for cell in doc.get("cells", []):
        if cell["id"] != fid:
            continue
        prov = cell.get("provenance") or {}
        if not prov.get("examples"):
            raise SystemExit(f"{fid} has no example in the Store; it was made before gen kept them")
        if "params" in cell:
            if not prov.get("proof"):
                raise SystemExit(f"{fid} is a proved Cell without its proof in the Store")
            function = {"id": fid, "kind": "proved", "instructions": cell["instructions"],
                        "params": cell["params"], "spec": cell.get("spec"), "code": cell["code"]}
            return function, prov["examples"], prov["proof"]
        function = {"id": fid, "kind": "cell", "instructions": cell["instructions"],
                    "grants": cell.get("grants", []), "code": cell["code"]}
        return function, prov["examples"], None
    ids = ", ".join(c["id"] for c in doc.get("cells", [])) or "none"
    raise SystemExit(f"{fid} is not in the Store (it has: {ids})")


# ------------------------------------------------------------- registries

def is_url(source):
    return source.startswith("https://") or source.startswith("http://")


def read(source, path):
    if is_url(source):
        with urllib.request.urlopen(source.rstrip("/") + "/" + path, timeout=20) as r:
            return json.loads(r.read())
    with open(os.path.join(source, path)) as f:
        return json.load(f)


def index(source):
    try:
        idx = read(source, "index.json")
    except FileNotFoundError:
        return {"format": INDEX_FORMAT, "functions": {}}
    if idx.get("format") != INDEX_FORMAT:
        raise ValueError(f"{source} is not a {INDEX_FORMAT} registry")
    return idx


def find(source, fid, limit=4):
    """Bundles for `fid`, newest first. Used by the model bridge."""
    digests = index(source)["functions"].get(fid, [])[:limit]
    return [read(source, f"functions/{d}.json") for d in digests]


def add(directory, bundle):
    os.makedirs(os.path.join(directory, "functions"), exist_ok=True)
    path = os.path.join(directory, "functions", bundle["digest"] + ".json")
    with open(path, "w") as f:
        json.dump(bundle, f, indent=2, ensure_ascii=False)
        f.write("\n")
    idx = index(directory)
    entries = idx["functions"].setdefault(bundle["function"]["id"], [])
    if bundle["digest"] in entries:
        entries.remove(bundle["digest"])
    entries.insert(0, bundle["digest"])
    idx["functions"] = dict(sorted(idx["functions"].items()))
    with open(os.path.join(directory, "index.json"), "w") as f:
        json.dump(idx, f, indent=2, ensure_ascii=False)
        f.write("\n")
    return path


# -------------------------------------------------------------------- CLI

def load_key(path):
    try:
        with open(path) as f:
            return bytes.fromhex(f.read().strip())
    except FileNotFoundError:
        raise SystemExit(f"no publisher key at {path}; run `tools/registry.py keygen` first")


def cmd_keygen(args):
    if os.path.exists(args.key) and not args.force:
        raise SystemExit(f"{args.key} exists; --force to replace it")
    os.makedirs(os.path.dirname(args.key), exist_ok=True)
    seed = os.urandom(32)
    fd = os.open(args.key, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(seed.hex() + "\n")
    print(f"publisher key written to {args.key}")
    print(f"public key: {public_key(seed).hex()}")


def cmd_publish(args):
    seed = load_key(args.key)
    proof = None
    if args.store:
        function, examples, proof = from_store(read_store(args.store), args.id)
        source = "generated on a device"
    elif args.source:
        with open(args.source) as f:
            original = json.load(f)
        problem = check_bundle(original)
        if problem:
            raise SystemExit(f"{args.source}: {problem}")
        function, examples, proof = original["function"], original["examples"], original.get("proof")
        if function["id"] != args.id:
            raise SystemExit(f"{args.source} holds {function['id']}, not {args.id}")
        source = f"re-published from {original['publisher']['name']} ({original['digest'][:16]})"
    else:
        import model_bridge  # the same assembler the device's host uses
        with open(args.asm) as f:
            code = model_bridge.assemble(f.read())
        function = {"id": args.id, "kind": "cell", "instructions": args.instructions or "",
                    "grants": [g for g in (args.grants or "").split(",") if g], "code": code.hex()}
        examples = [json.loads(e) for e in args.example]
        for e in examples:
            e.setdefault("exact", False)
        source = "written by hand"
    if args.instructions:
        function["instructions"] = args.instructions
    bundle = make_bundle(function, examples, seed, args.publisher, {"source": source})
    if proof:
        bundle["proof"] = proof
    problem = check_bundle(bundle)
    if not problem and function["kind"] == "proved":
        problem = recheck_proof(bundle)
    elif not problem and args.proved_only:
        problem = "--proved-only: this Cell carries no proof"
    if problem:
        raise SystemExit(f"refusing to publish: {problem}")
    print(add(args.to, bundle))
    print(f"{args.id} digest {bundle['digest']}")


def cmd_list(args):
    idx = index(args.registry)
    for name, c in idx.get("collections", {}).items():
        needs = f", needs {', '.join(c['needs'])}" if c.get("needs") else ""
        print(f"[{name}] {c.get('title', '')}: {', '.join(c.get('functions', [])) or '-'}{needs}")
    for fid, digests in idx["functions"].items():
        b = read(args.registry, f"functions/{digests[0]}.json")
        print(f"{fid:24} {b['function']['kind']:6} {b['publisher']['name']} "
              f"({b['publisher']['key'][:16]})  {len(digests)} version(s)")


def cmd_verify(args):
    idx = index(args.registry)
    bad = 0
    listed = set()
    for fid, digests in idx["functions"].items():
        for d in digests:
            listed.add(d)
            b = read(args.registry, f"functions/{d}.json")
            problem = check_bundle(b) or (None if b["function"]["id"] == fid else "listed under another id") \
                or (None if b["digest"] == d else "file name is not its digest")
            if not problem and b["function"]["kind"] == "proved" and not args.no_lean:
                problem = recheck_proof(b)
            elif not problem and b["function"]["kind"] != "proved" and args.proved_only:
                problem = "carries no proof, and this registry takes only proved Cells"
            print(f"{'ok ' if not problem else 'BAD'} {fid} {d[:16]} {problem or ''}")
            bad += bool(problem)
    for name, collection in idx.get("collections", {}).items():
        for fid in collection.get("functions", []):
            if fid not in idx["functions"]:
                print(f"BAD collection {name} lists {fid}, which has no bundle")
                bad += 1
    if not is_url(args.registry):
        for name in os.listdir(os.path.join(args.registry, "functions")):
            if name.startswith("."):
                continue
            if name.removesuffix(".json") not in listed:
                print(f"BAD functions/{name} is not in index.json")
                bad += 1
    if bad:
        raise SystemExit(f"{bad} bad bundle(s)")
    print(f"{len(listed)} bundle(s) verified")


def cmd_find(args):
    print(json.dumps(find(args.registry, args.id), indent=2, ensure_ascii=False))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    k = sub.add_parser("keygen")
    k.add_argument("--key", default=DEFAULT_KEY)
    k.add_argument("--force", action="store_true")
    p = sub.add_parser("publish")
    src = p.add_mutually_exclusive_group(required=True)
    src.add_argument("--store", help="a Store disk image (tools/qemu.py --disk)")
    src.add_argument("--asm", help="a Cell's AArch64 assembly, written by hand")
    src.add_argument("--from", dest="source", metavar="BUNDLE",
                     help="another bundle (from any registry): publish its Function under your key")
    p.add_argument("--id", required=True)
    p.add_argument("--to", required=True, help="the registry directory")
    p.add_argument("--key", default=DEFAULT_KEY)
    p.add_argument("--publisher", default=os.environ.get("GEN_PUBLISHER", "me"))
    p.add_argument("--instructions")
    p.add_argument("--grants", help="comma-separated Function ids (with --asm)")
    p.add_argument("--example", action="append", default=[],
                   help='JSON {"args": {...}, "result": ..., "exact": bool} (with --asm)')
    p.add_argument("--proved-only", action="store_true",
                   help="refuse Cells without a Lean proof (the official registry's rule)")
    ls = sub.add_parser("list")
    ls.add_argument("registry")
    ls.set_defaults(fn=cmd_list)
    v = sub.add_parser("verify")
    v.add_argument("registry")
    v.add_argument("--proved-only", action="store_true",
                   help="every bundle must carry a Lean proof")
    v.add_argument("--no-lean", action="store_true",
                   help="check digests and signatures only, not proofs")
    v.set_defaults(fn=cmd_verify)
    f = sub.add_parser("find")
    f.add_argument("registry")
    f.add_argument("id")
    k.set_defaults(fn=cmd_keygen)
    p.set_defaults(fn=cmd_publish)
    f.set_defaults(fn=cmd_find)
    args = ap.parse_args()
    if args.cmd == "publish" and args.asm and not args.example:
        ap.error("--asm needs at least one --example")
    args.fn(args)


if __name__ == "__main__":
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    main()
