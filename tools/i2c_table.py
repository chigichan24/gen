#!/usr/bin/env python3
"""Write a register list to an I2C device on a phone running gen.

    tools/i2c_table.py --bus 1 --addr 0x3d --width 16 TABLE [--serial S]

TABLE is text, one item a line: `REG VAL` (numbers, 0x allowed) or
`delay US`; `#` starts a comment. The items go over the debug bridge as
`adb shell i2c BUS w16|w8 ADDR ...`, a few dozen per call
(kernel/src/zuma_i2c.rs). Sensor tables taken from a phone's own camera
software are the user's own and are never committed to this repository.
"""

import argparse
import subprocess
import sys


def items(path):
    for n, line in enumerate(open(path), 1):
        line = line.split("#", 1)[0].split()
        if not line:
            continue
        if len(line) != 2:
            sys.exit(f"{path}:{n}: expected two fields")
        if line[0] == "delay":
            yield ("d", str(int(line[1], 0)))
        else:
            yield (hex(int(line[0], 0)), hex(int(line[1], 0)))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("table")
    ap.add_argument("--bus", required=True)
    ap.add_argument("--addr", required=True)
    ap.add_argument("--width", type=int, choices=(8, 16), default=16)
    ap.add_argument("--chunk", type=int, default=48)
    ap.add_argument("--serial")
    args = ap.parse_args()
    adb = ["adb"] + (["-s", args.serial] if args.serial else [])
    all_items = list(items(args.table))
    written = 0
    for i in range(0, len(all_items), args.chunk):
        part = all_items[i:i + args.chunk]
        cmd = ["shell", "i2c", args.bus, f"w{args.width}", args.addr] + [x for p in part for x in p]
        out = subprocess.run(adb + cmd, capture_output=True, text=True).stdout.strip()
        if not out.startswith("ok"):
            sys.exit(f"items {i}..{i + len(part)}: {out}")
        written += int(out.split()[1])
    print(f"ok: {written} writes, {len(all_items)} items")


if __name__ == "__main__":
    main()
