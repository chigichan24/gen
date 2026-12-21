#!/usr/bin/env python3
"""Write a DC-PHY receive settings file ("ODPH", the format of omamobile's
phy-gs201-mipi-dcphy-rx.c and tools/csis_bringup.py) from the D-PHY values
in Google's GPL phy-exynos-mipi.c (__set_phy_cfg_0504_0000_dcphy, DC-PHY
version 0x0504, 4 lanes).

    tools/dcphy_gpl.py OUT.bin [--settle N]

These are not the values the phone's camera software uses (its analog
words and settle table differ, and its CTLE preset is not applied here);
they are a public starting point for finding which link a sensor is on.
The HS settle count depends on the lane rate in the real tables; here it
is one number for every rate (--settle, default 0x1c).
"""

import argparse
import struct

WRITE, UPDATE, RATE = 0, 1, 2
BIAS, LANE, CLOCK = 0, 1, 2


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--settle", type=lambda s: int(s, 0), default=0x1C)
    args = ap.parse_args()
    ops = [
        (BIAS, WRITE, 0x00, 0x10, 0),
        (BIAS, WRITE, 0x04, 0x110, 0),
        (BIAS, WRITE, 0x08, 0x3223, 0),
        (CLOCK, WRITE, 0x04, 0x1450, 0),
        (CLOCK, WRITE, 0x10, 0x2, 0),
        (CLOCK, WRITE, 0x14, 0x600, 0),
        (CLOCK, WRITE, 0x30, 0x301, 0),
        (CLOCK, WRITE, 0x00, 0x1, 0),
        (LANE, WRITE, 0x04, 0x1450, 0),
        (LANE, WRITE, 0x10, 0x2, 0),
        (LANE, RATE, 0x10, 0, 0x300),  # skew delay select, 9:8
        (LANE, WRITE, 0x14, 0x600, 0),
        (LANE, WRITE, 0x24, 0x40, 0),
        (LANE, RATE, 0x30, 1, 0x1FF),  # settle count 7:0, settle clock select 8
        (LANE, WRITE, 0x34, 0x3, 0),
        (LANE, UPDATE, 0x40, 0x1, 0x1),  # skew calibration
        (LANE, WRITE, 0x50, 0x81A, 0),
        (LANE, WRITE, 0x00, 0x1, 0),
    ]
    s = args.settle & 0xFF
    # (from Mbps, skew delay select, settle clock select)
    rows = [(80, 0, 1), (1500, 3, 0), (2000, 2, 0), (3000, 1, 0), (4000, 0, 0)]
    out = struct.pack("<IHHI", 0x4850444F, 1, 1, 0)
    out += struct.pack("<BBHHHII", 0, 2, len(ops), len(rows), 0, 80, 6500)
    for block, op, off, value, mask in ops:
        out += struct.pack("<BBHII", block, op, off, value, mask)
    for rate, skew, clk in rows:
        out += struct.pack("<III", rate, skew << 8, s | clk << 8)
    open(args.out, "wb").write(out)
    print(f"{args.out}: {len(ops)} writes, settle {s:#x}")


if __name__ == "__main__":
    main()
