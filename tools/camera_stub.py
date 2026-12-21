#!/usr/bin/env python3
"""A stub frame source for gen's camera (docs/camera.md), for tests.

Speaks `gen-camera/1` and answers every capture with a test card: colour
bars over a grey ramp, with a frame counter drawn as white blocks, so two
captures differ. Needs nothing beyond Python. The real frame sources
(image files, a computer's camera) are in the gen-camera repository.

    tools/camera_stub.py SOCKET        listen on a Unix socket (QEMU connects)
"""

import base64
import json
import os
import socket
import sys
import threading

PROTOCOL = "gen-camera/1"
CAMERAS = [{"id": "back", "facing": "back", "name": "Test card"}]

BARS = [(235, 235, 235), (235, 235, 16), (16, 235, 235), (16, 235, 16),
        (235, 16, 235), (235, 16, 16), (16, 16, 235), (16, 16, 16)]


def size_within(max_w, max_h, shape=(4, 3)):
    """The largest 4:3 size within the asked maximum."""
    w = min(max_w, max_h * shape[0] // shape[1])
    h = w * shape[1] // shape[0]
    return max(1, w), max(1, h)


def test_card(width, height, count):
    rows = []
    bars_h = height * 2 // 3
    for y in range(height):
        row = bytearray()
        for x in range(width):
            if y < bars_h:
                row += bytes(BARS[x * len(BARS) // width])
            else:
                v = x * 255 // max(1, width - 1)
                row += bytes((v, v, v))
        rows.append(row)
    # The capture count, as a row of white blocks in the top left corner.
    block = max(2, width // 40)
    for i in range(min(count, 10)):
        for y in range(block, 2 * block):
            for x in range(block * (2 * i + 1), block * (2 * i + 2)):
                if x < width and y < height:
                    rows[y][3 * x:3 * x + 3] = b"\xff\xff\xff"
    return b"".join(rows)


def reply_to(request, state):
    kind = request.get("type")
    base = {"id": request.get("id")}
    if kind == "hello":
        if request.get("protocol") != PROTOCOL:
            return {**base, "type": "error", "error": f"speaks {PROTOCOL} only"}
        return {**base, "type": "hello", "protocol": PROTOCOL, "source": "camera_stub", "cameras": CAMERAS}
    if kind == "capture":
        if request.get("camera") not in [c["id"] for c in CAMERAS]:
            return {**base, "type": "error", "error": "no such camera"}
        w, h = size_within(int(request.get("maxWidth", 640)), int(request.get("maxHeight", 480)))
        state["count"] += 1
        data = test_card(w, h, state["count"])
        return {**base, "type": "frame", "camera": request["camera"], "width": w, "height": h,
                "format": "rgb888", "data": base64.b64encode(data).decode()}
    return {**base, "type": "error", "error": f"unknown request type {kind!r}"}


def serve(conn):
    state = {"count": 0}
    buf = b""
    with conn:
        while chunk := conn.recv(65536):
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                try:
                    request = json.loads(line)
                except ValueError:
                    continue  # a terminal's noise
                print(f"camera_stub: {request.get('type')}", file=sys.stderr)
                conn.sendall(json.dumps(reply_to(request, state)).encode() + b"\n")


def listen(path):
    """Listen on `path` in a thread; serve whoever connects."""
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(path)
    srv.listen(1)

    def accept():
        while True:
            conn, _ = srv.accept()
            serve(conn)

    threading.Thread(target=accept, daemon=True).start()


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    if os.path.exists(sys.argv[1]):
        os.unlink(sys.argv[1])
    listen(sys.argv[1])
    threading.Event().wait()
