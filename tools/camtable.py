#!/usr/bin/env python3
"""Hand a running gen the Pixel 8 camera's tables, over the debug bridge.

    tools/camtable.py [--serial S] TABLES_DIR

TABLES_DIR holds zuma-dcphy.bin (the receive PHY's ODPH file) and each
camera's register lists, `REG VAL` or `delay US` a line, as
tools/i2c_table.py reads them: gn2-init.txt and gn2-mode.txt for the main
camera, 3j1-init.txt and 3j1-mode.txt for the front one, imx386-init.txt
and imx386-mode.txt for the ultra wide one (any pair may be missing). They come from the phone's own camera software (omamobile's
tools/extract-camera-data), so they are the user's and never committed
here. gen keeps them in memory until it restarts (`adb shell camtable
list`); then `adb shell camera shoot [main|front|wide]`, or camera#capture,
uses the cameras (kernel/src/zuma_csis.rs).

Sensor tables go as 4-byte big-endian items (register, value; register
0xFFFF is a wait in 100 us units), kernel/src/camera_tables.rs.
"""

import argparse
import os
import struct
import subprocess
import sys

CHUNK = 1024  # bytes per `camtable put`


def sensor_bytes(path):
    out = bytearray()
    for n, line in enumerate(open(path), 1):
        f = line.split("#", 1)[0].split()
        if not f:
            continue
        if len(f) != 2:
            sys.exit(f"{path}:{n}: expected two fields")
        if f[0] == "delay":
            units = (int(f[1], 0) + 99) // 100
            if units > 0xFFFF:
                sys.exit(f"{path}:{n}: wait too long")
            out += struct.pack(">HH", 0xFFFF, units)
        else:
            reg, val = int(f[0], 0), int(f[1], 0)
            if reg >= 0xFFFF or val > 0xFFFF:
                sys.exit(f"{path}:{n}: out of range")
            out += struct.pack(">HH", reg, val)
    return bytes(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dir")
    ap.add_argument("--serial")
    args = ap.parse_args()
    adb = ["adb"] + (["-s", args.serial] if args.serial else [])

    def shell(*a):
        return subprocess.run(adb + ["shell", *a], capture_output=True, text=True).stdout.strip()

    tables = {"dcphy": open(os.path.join(args.dir, "zuma-dcphy.bin"), "rb").read()}
    for name in ("gn2-init", "gn2-mode", "3j1-init", "3j1-mode", "imx386-init", "imx386-mode"):
        path = os.path.join(args.dir, name + ".txt")
        if os.path.exists(path):
            tables[name] = sensor_bytes(path)
    for name, data in tables.items():
        shell("camtable", "clear", name)
        for i in range(0, len(data), CHUNK):
            out = shell("camtable", "put", name, data[i:i + CHUNK].hex())
            if not out.startswith("ok"):
                sys.exit(f"{name} at {i}: {out}")
        print(f"{name}: {len(data)} bytes")
    print(shell("camtable", "list"))


if __name__ == "__main__":
    main()
