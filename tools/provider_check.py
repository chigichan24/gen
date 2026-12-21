#!/usr/bin/env python3
"""Check that an external provider speaks gen-provider/1.

Connects to a provider's Unix socket the way gen's kernel does and checks
the shape of every answer: the hello, the package list, results and
AppFunctionException codes. It does not judge what an app's Functions do.
gen checks each metadata document strictly when it boots; this checks the
protocol around it, so a provider can be tested without booting gen. See
docs/providers.md.

  tools/provider_check.py --socket /tmp/provider.sock
  tools/provider_check.py --stub          # check tools/provider_stub.py
  tools/provider_check.py --socket S --call PACKAGE FUNCTION_ID '{"a": 1}'

Exits non-zero if any check fails.
"""

import argparse
import json
import os
import socket
import sys
import tempfile

PROTOCOL = "gen-provider/1"
RETURN_VALUE = "androidAppfunctionsReturnValue"
FUNCTION_NOT_FOUND = 1003
INVALID_ARGUMENT = 1001


class Link:
    def __init__(self, path, timeout=30):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(timeout)
        self.sock.connect(path)
        self.f = self.sock.makefile("rwb")
        self.next_id = 1

    def request(self, req):
        req = dict(req, id=self.next_id)
        self.next_id += 1
        self.f.write((json.dumps(req) + "\n").encode())
        self.f.flush()
        while True:
            line = self.f.readline()
            if not line:
                raise ConnectionError("the provider closed the link")
            reply = json.loads(line)
            if reply.get("id") == req["id"]:
                return reply

    def close(self):
        self.sock.close()


def response_problem(response):
    """None if `response` is a result or an AppFunctionException."""
    if not isinstance(response, dict):
        return "response is not an object"
    if set(response) == {RETURN_VALUE}:
        return None
    if isinstance(response.get("errorCode"), int) and not isinstance(response["errorCode"], bool):
        extra = set(response) - {"errorCode", "errorMessage"}
        if extra:
            return f"an error response has extra fields {sorted(extra)}"
        if "errorMessage" in response and not isinstance(response["errorMessage"], str):
            return "errorMessage is not a string"
        return None
    return f"response is neither a result nor an error: {json.dumps(response)[:120]}"


def metadata_problem(document):
    """The parts of the metadata gen needs to route calls. gen's kernel
    checks the rest when it boots."""
    if not isinstance(document, dict) or not isinstance(document.get("appfunction", []), list):
        return "document is not {appfunction: [...]}"
    for f in document.get("appfunction", []):
        for key in ("id", "functionId"):
            if not isinstance(f.get(key), str) or not f[key]:
                return f"an appfunction has no {key}"
        if not isinstance(f.get("response"), dict):
            return f"{f['id']} has no response"
        for p in f.get("parameters", []):
            if not isinstance(p.get("name"), str):
                return f"{f['id']} has a parameter with no name"
    return None


def check(path):
    """Run every check against the provider on `path`. Returns a list of
    (name, None if passed or the reason it failed)."""
    results = []
    link = Link(path)
    try:
        hello = link.request({"type": "hello", "protocol": PROTOCOL})
        results.append(("hello", None if hello.get("type") == "hello" and hello.get("protocol") == PROTOCOL
                        and isinstance(hello.get("provider"), str)
                        else f"bad hello reply {json.dumps(hello)[:120]}"))

        listed = link.request({"type": "list"})
        packages = listed.get("packages")
        why = None
        if listed.get("type") != "list" or not isinstance(packages, list):
            why = "the list reply has no packages list"
        else:
            for p in packages:
                name = p.get("packageName") if isinstance(p, dict) else None
                if not isinstance(name, str) or not name or name == "gen":
                    why = f"bad packageName {name!r}"
                    break
                why = metadata_problem(p.get("document"))
                if why:
                    why = f"{name}: {why}"
                    break
        results.append(("list", why))

        missing = link.request({"type": "execute", "request": {
            "targetPackageName": "gen.check.missing", "functionIdentifier": "gen.check.Missing#nothing",
            "parameters": {}}})
        r = missing.get("response")
        why = response_problem(r)
        if why is None and r.get("errorCode") != FUNCTION_NOT_FOUND:
            why = f"a missing function is {r}, not ERROR_FUNCTION_NOT_FOUND ({FUNCTION_NOT_FOUND})"
        results.append(("execute_missing_function", why))

        # A Function with a required parameter, called without it, must be
        # refused with ERROR_INVALID_ARGUMENT. Only such Functions are
        # called, so the check never makes an app do anything.
        why = None
        for p in packages if isinstance(packages, list) else []:
            for f in (p.get("document") or {}).get("appfunction", []):
                if f.get("enabledByDefault") == "false":
                    continue
                if not any(q.get("isRequired") == "true" for q in f.get("parameters", [])):
                    continue
                reply = link.request({"type": "execute", "request": {
                    "targetPackageName": p["packageName"], "functionIdentifier": f["id"], "parameters": {}}})
                r = reply.get("response")
                if reply.get("type") != "execute":
                    why = f"{f['id']}: reply type {reply.get('type')!r}"
                elif (problem := response_problem(r)):
                    why = f"{f['id']}: {problem}"
                elif r.get("errorCode") != INVALID_ARGUMENT:
                    why = f"{f['id']} without its required parameters is {json.dumps(r)[:120]}, not ERROR_INVALID_ARGUMENT"
                if why:
                    break
            if why:
                break
        results.append(("execute_missing_required_parameter", why))

        # Optional: a provider that forwards notifications says so in its
        # hello. Its first answer is only a cursor; a later one lists what
        # came after `since`, each with a larger seq.
        if hello.get("notifications") is True:
            first = link.request({"type": "notifications"})
            cursor = first.get("cursor")
            why = None
            if first.get("type") != "notifications" or not isinstance(cursor, int) or isinstance(cursor, bool):
                why = f"the first notifications reply has no integer cursor: {json.dumps(first)[:120]}"
            elif first.get("notifications") != []:
                why = "the first notifications reply lists notifications from before gen asked"
            else:
                later = link.request({"type": "notifications", "since": cursor})
                items = later.get("notifications")
                if not isinstance(items, list) or not isinstance(later.get("cursor"), int):
                    why = "a notifications reply has no notifications list or cursor"
                else:
                    for n in items:
                        if not (isinstance(n, dict) and isinstance(n.get("seq"), int) and n["seq"] > cursor
                                and isinstance(n.get("app"), str) and isinstance(n.get("title", ""), str)
                                and isinstance(n.get("text", ""), str)):
                            why = f"bad notification {json.dumps(n)[:120]}"
                            break
            results.append(("notifications", why))

        unknown = link.request({"type": "gen.check.unknown"})
        results.append(("unknown_request", None if unknown.get("type") == "error"
                        and isinstance(unknown.get("error"), str)
                        else "an unknown request type is not answered with type error"))
    finally:
        link.close()
    return results


def check_stub():
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    import provider_stub
    path = os.path.join(tempfile.mkdtemp(), "provider.sock")
    srv = provider_stub.listen(path)
    try:
        return check(path)
    finally:
        srv.close()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    where = ap.add_mutually_exclusive_group(required=True)
    where.add_argument("--socket", help="the provider's Unix socket")
    where.add_argument("--stub", action="store_true", help="check tools/provider_stub.py")
    ap.add_argument("--call", nargs=3, metavar=("PACKAGE", "FUNCTION_ID", "PARAMETERS"),
                    help="also execute one Function and print the response")
    args = ap.parse_args()

    results = check_stub() if args.stub else check(args.socket)
    for name, why in results:
        print(f"  {'pass' if why is None else 'FAIL'}  {name}" + (f": {why}" if why else ""))
    if args.call and args.socket:
        link = Link(args.socket)
        package, function, params = args.call
        reply = link.request({"type": "execute", "request": {
            "targetPackageName": package, "functionIdentifier": function, "parameters": json.loads(params)}})
        print(json.dumps(reply.get("response"), ensure_ascii=False, indent=2))
        link.close()
    failed = [n for n, why in results if why]
    print(f"provider_check: {len(results) - len(failed)}/{len(results)} pass")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
