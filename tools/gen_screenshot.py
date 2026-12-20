#!/usr/bin/env python3
"""Save what gen's screen shows as a PNG, through the debug bridge
(docs/debug-bridge.md).

  tools/gen_screenshot.py screen.png                  # the one adb device
  tools/gen_screenshot.py -s 127.0.0.1:5555 shot.png  # a given adb device
  tools/gen_screenshot.py --tcp 127.0.0.1:5555 s.png  # without adb installed

The PNG is in the same pixels that `adb shell input tap X Y` takes.
"""

import argparse
import os
import shutil
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import adb_client  # noqa: E402


def capture(serial=None, tcp=None):
    if tcp or not shutil.which("adb"):
        if not tcp:
            sys.exit("adb is not installed: give --tcp HOST:PORT")
        device = adb_client.Device(tcp)
        try:
            return device.exec_out("screencap", "-p")
        finally:
            device.close()
    cmd = ["adb", *(["-s", serial] if serial else []), "exec-out", "screencap", "-p"]
    return subprocess.run(cmd, check=True, capture_output=True).stdout


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("out")
    ap.add_argument("-s", dest="serial", help="adb device serial")
    ap.add_argument("--tcp", help="HOST:PORT of a bridge, without adb")
    args = ap.parse_args()
    png = capture(args.serial, args.tcp)
    if not png.startswith(b"\x89PNG"):
        sys.exit("not a PNG: " + png[:200].decode(errors="replace"))
    with open(args.out, "wb") as f:
        f.write(png)
    width, height = int.from_bytes(png[16:20], "big"), int.from_bytes(png[20:24], "big")
    print(f"{args.out}: {width}x{height}")


if __name__ == "__main__":
    main()
