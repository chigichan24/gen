#!/usr/bin/env python3
"""Run the gen kernel in QEMU and drive it from the host.

Examples:
  tools/qemu.py                                  # run, serial on stdout
  tools/qemu.py --seconds 4 --screenshot out.png # run 4 s, save the screen
  tools/qemu.py --tap 180,400 --screenshot a.png # tap at (x, y) in pixels

The kernel never exits on its own; this script stops QEMU when done.
"""

import argparse
import json
import os
import socket
import subprocess
import sys
import tempfile
import time

WIDTH, HEIGHT = 360, 720
KERNEL = "kernel/target/aarch64-unknown-none/debug/gen-kernel"


def qmp_connect(path, deadline):
    while True:
        try:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.connect(path)
            break
        except OSError:
            if time.time() > deadline:
                raise
            time.sleep(0.05)
    f = s.makefile("rw")
    json.loads(f.readline())  # greeting
    qmp(f, "qmp_capabilities")
    return s, f


def qmp(f, command, **arguments):
    msg = {"execute": command}
    if arguments:
        msg["arguments"] = arguments
    f.write(json.dumps(msg) + "\n")
    f.flush()
    while True:
        reply = json.loads(f.readline())
        if "return" in reply or "error" in reply:
            return reply


def tap(f, x, y):
    # virtio-tablet takes absolute positions scaled to 0..0x7fff.
    ax, ay = x * 0x7FFF // (WIDTH - 1), y * 0x7FFF // (HEIGHT - 1)
    move = [
        {"type": "abs", "data": {"axis": "x", "value": ax}},
        {"type": "abs", "data": {"axis": "y", "value": ay}},
    ]
    qmp(f, "input-send-event", events=move)
    for down in (True, False):
        qmp(f, "input-send-event",
            events=[{"type": "btn", "data": {"down": down, "button": "left"}}])
        time.sleep(0.1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seconds", type=float, default=3.0)
    ap.add_argument("--screenshot")
    ap.add_argument("--tap", action="append", default=[],
                    help="x,y in screen pixels; repeatable")
    ap.add_argument("--kernel", default=KERNEL)
    args = ap.parse_args()

    tmp = tempfile.mkdtemp()
    sock = os.path.join(tmp, "qmp.sock")
    cmd = [
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "128M", "-semihosting", "-display", "none",
        "-serial", "stdio", "-monitor", "none",
        "-global", "virtio-mmio.force-legacy=false",
        "-device", f"virtio-gpu-device,xres={WIDTH},yres={HEIGHT}",
        "-device", "virtio-tablet-device",
        "-qmp", f"unix:{sock},server=on,wait=off",
        "-kernel", args.kernel,
    ]
    proc = subprocess.Popen(cmd)
    _, f = qmp_connect(sock, time.time() + 10)
    time.sleep(args.seconds)
    for t in args.tap:
        x, y = (int(v) for v in t.split(","))
        tap(f, x, y)
        time.sleep(1.0)
    if args.screenshot:
        out = os.path.abspath(args.screenshot)
        reply = qmp(f, "screendump", filename=out, format="png")
        if "error" in reply:
            print(reply["error"], file=sys.stderr)
    qmp(f, "quit")
    proc.wait(timeout=10)


if __name__ == "__main__":
    main()
