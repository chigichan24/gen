#!/usr/bin/env python3
"""A stand-in external provider that speaks gen-provider/1.

It plays one small Android app, `com.example.notes`, with three
AppFunctions, and answers the way the platform would: results under
`androidAppfunctionsReturnValue`, failures as AppFunctionException codes.
It exists so gen's side of the protocol can be tested without an Android
guest. The real provider, which calls AppFunctions of installed APKs, lives
in https://github.com/chigichan24/gen-AppFunctions. See docs/providers.md.

  tools/provider_stub.py --socket /tmp/provider.sock

then give QEMU a second console connected to that socket (tools/qemu.py
--provider /tmp/provider.sock). The stub listens and serves one connection
after another, so it outlives reboots.
"""

import argparse
import json
import os
import socket
import threading

PROTOCOL = "gen-provider/1"
RETURN_VALUE = "androidAppfunctionsReturnValue"

# AppFunctionException codes (androidx AppFunctionException).
INVALID_ARGUMENT = 1001
FUNCTION_NOT_FOUND = 1003
RESOURCE_NOT_FOUND = 1500

PACKAGE = "com.example.notes"
CREATE = "com.example.notes.NoteFunctions#createNote"
LIST = "com.example.notes.NoteFunctions#listNotes"
DELETE = "com.example.notes.NoteFunctions#deleteNote"
ARCHIVE = "com.example.notes.NoteFunctions#archiveNotes"
TAG = "com.example.notes.NoteFunctions#tagNotes"


def scalar(code):
    return {"id": "unused", "type": code, "isNullable": "false"}


def note_type():
    return {
        "id": "unused", "type": "3", "isNullable": "false",
        "objectQualifiedName": "com.example.notes.Note",
        "properties": [
            {"id": "unused", "name": "id", "dataTypeMetadata": scalar("7")},
            {"id": "unused", "name": "title", "dataTypeMetadata": scalar("8")},
        ],
        "required": ["id", "title"],
    }


def param(name, code, required=True, description=None, data_type=None):
    p = {"id": "unused", "name": name, "isRequired": "true" if required else "false",
         "dataTypeMetadata": data_type or scalar(code)}
    if description:
        p["description"] = description
    return p


def note_ref():
    return {"id": "unused", "type": "11", "isNullable": "false", "dataTypeReference": "com.example.notes.Note"}


# The app's metadata, in the JSON form of app_functions_v2.xml.
DOCUMENT = {"appfunction": [
    {"id": CREATE, "functionId": CREATE, "enabledByDefault": "true",
     "description": "Create a note with a title.",
     "parameters": [param("title", "8", description="The note's title")],
     "response": {"id": "unused", "valueType": note_type()}},
    {"id": LIST, "functionId": LIST, "enabledByDefault": "true",
     "description": "List every note, oldest first.",
     "response": {"id": "unused", "valueType": {
         "id": "unused", "type": "10", "isNullable": "false", "itemType": note_type()}}},
    {"id": DELETE, "functionId": DELETE, "enabledByDefault": "true",
     "description": "Delete the note with this id.",
     "parameters": [param("id", "7")],
     "response": {"id": "unused", "valueType": scalar("0")}},
    {"id": ARCHIVE, "functionId": ARCHIVE, "enabledByDefault": "false",
     "description": "Archive every note (disabled by the app).",
     "response": {"id": "unused", "valueType": scalar("0")}},
    {"id": TAG, "functionId": TAG, "enabledByDefault": "true",
     "description": "Tag notes.",
     "parameters": [
         param("ids", None, data_type={"id": "unused", "type": "10", "isNullable": "false",
                                       "itemType": scalar("7")}),
         param("tag", None, required=False, data_type=dict(scalar("8"), enumValues=["work", "home"])),
     ],
     "response": {"id": "unused", "valueType": {
         "id": "unused", "type": "10", "isNullable": "false", "itemType": note_ref()}}},
],
    # Types shared by reference, as the androidx compiler writes them.
    "AppFunctionComponentMetadataDocument": {
        "id": "com.example.notes.NoteFunctions",
        "dataTypes": [{"id": "unused", "name": "com.example.notes.Note", "dataTypeMetadata": note_type()}],
    },
}


class NotesApp:
    """The app's state lives as long as the stub, across gen's reboots."""

    def __init__(self):
        self.notes = []
        self.next_id = 1

    def packages(self):
        return [{"packageName": PACKAGE, "document": DOCUMENT}]

    def execute(self, request):
        package = request.get("targetPackageName")
        function = request.get("functionIdentifier")
        params = request.get("parameters")
        if package != PACKAGE or function not in (CREATE, LIST, DELETE, ARCHIVE, TAG):
            return error(FUNCTION_NOT_FOUND, f"{package} has no {function}")
        if not isinstance(params, dict):
            return error(INVALID_ARGUMENT, "parameters must be an object")
        if function == ARCHIVE:
            return error(1002, "archiveNotes is disabled")
        if function == CREATE:
            title = params.get("title")
            if not isinstance(title, str) or set(params) != {"title"}:
                return error(INVALID_ARGUMENT, "createNote takes one string, title")
            note = {"id": self.next_id, "title": title}
            self.next_id += 1
            self.notes.append(note)
            return {RETURN_VALUE: note}
        if function == TAG:
            ids, tag = params.get("ids"), params.get("tag", "work")
            if not isinstance(ids, list) or tag not in ("work", "home") or set(params) - {"ids", "tag"}:
                return error(INVALID_ARGUMENT, "tagNotes takes ids, a list of integers, and an optional tag")
            return {RETURN_VALUE: [dict(n, tag=tag) for n in self.notes if n["id"] in ids]}
        if function == LIST:
            if params:
                return error(INVALID_ARGUMENT, "listNotes takes no parameters")
            return {RETURN_VALUE: list(self.notes)}
        note_id = params.get("id")
        if not isinstance(note_id, int) or isinstance(note_id, bool) or set(params) != {"id"}:
            return error(INVALID_ARGUMENT, "deleteNote takes one integer, id")
        before = len(self.notes)
        self.notes = [n for n in self.notes if n["id"] != note_id]
        if len(self.notes) == before:
            return error(RESOURCE_NOT_FOUND, f"no note {note_id}")
        return {RETURN_VALUE: None}


def error(code, message):
    return {"errorCode": code, "errorMessage": message}


class Notifications:
    """Notifications of the stub's apps, for gen's `notifications` request:
    each line appended to FILE ({"app", "title", "text"}) is one, and its
    line number is its seq. Without a file there are none."""

    def __init__(self, path=None):
        self.path = path

    def all(self):
        if not self.path or not os.path.exists(self.path):
            return []
        with open(self.path) as f:
            lines = [json.loads(line) for line in f if line.strip()]
        return [dict(n, seq=i + 1) for i, n in enumerate(lines)]

    def answer(self, req):
        posted = self.all()
        cursor = len(posted)
        since = req.get("since")
        if since is None:
            return {"type": "notifications", "cursor": cursor, "notifications": []}
        return {"type": "notifications", "cursor": cursor,
                "notifications": [n for n in posted if n["seq"] > since]}


NOTIFICATIONS = Notifications(os.environ.get("GEN_STUB_NOTIFICATIONS"))


def answer(app, req):
    kind = req.get("type")
    if kind == "hello":
        return {"type": "hello", "protocol": PROTOCOL, "provider": "stub", "notifications": True}
    if kind == "notifications":
        return NOTIFICATIONS.answer(req)
    if kind == "list":
        return {"type": "list", "packages": app.packages()}
    if kind == "execute":
        return {"type": "execute", "response": app.execute(req.get("request") or {})}
    return {"type": "error", "error": f"unknown request type {kind!r}"}


def serve_connection(conn, app):
    f = conn.makefile("rwb")
    for line in f:
        try:
            req = json.loads(line)
        except json.JSONDecodeError:
            continue  # not a request; gen never sends these
        reply = answer(app, req)
        reply["id"] = req.get("id")
        f.write((json.dumps(reply) + "\n").encode())
        f.flush()


def listen(path, app=None):
    """Listen on `path` and serve connections in a background thread."""
    app = app or NotesApp()
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(path)
    srv.listen(1)

    def loop():
        while True:
            try:
                conn, _ = srv.accept()
            except OSError:
                return  # closed
            with conn:
                try:
                    serve_connection(conn, app)
                except OSError:
                    pass

    threading.Thread(target=loop, daemon=True).start()
    return srv


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--socket", required=True, help="Unix socket to listen on")
    ap.add_argument("--notifications", metavar="FILE",
                    help="notifications to forward: one JSON line each, appended while running")
    args = ap.parse_args()
    if args.notifications:
        NOTIFICATIONS.path = args.notifications
    if os.path.exists(args.socket):
        os.unlink(args.socket)
    listen(args.socket)
    print(f"provider_stub: {PACKAGE} on {args.socket}", flush=True)
    threading.Event().wait()


if __name__ == "__main__":
    main()
