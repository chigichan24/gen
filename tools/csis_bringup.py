#!/usr/bin/env python3
"""Bring up one Pixel 8 camera receive path over gen's debug bridge.

    tools/csis_bringup.py --phy PHY.bin --link 0 [--lanes 4] [--rate 1440]
    tools/csis_bringup.py --phy PHY.bin --all [--cphy] [--state-only]   (find the link)
                          [--width 4080 --height 3072] [--state-only]

Everything goes through `adb shell peek/poke/pmu-poke` on a phone running
gen (fastboot boot), so the order can be tried without rebuilding gen; what
works moves into the kernel afterwards. Steps:

  1. state: ISP-FE power domain, DC-PHY isolation, slave resets, link.
  2. DC-PHY: isolation off (PMU 0x15463EBC bit 0, through the monitor's
     set alias 0x1546FEBC as Linux does), the
     link's slaves out of reset (SYSREG_ISPFE 0x1c020500), then the bias
     block, clock lane and data lanes from PHY.bin for --rate Mbps a lane.
  3. CSIS link --link: soft reset, channel 0 = VC 0 RAW10 (DT 0x2b) at
     --width x --height, interrupts on, enable with --lanes lanes.

Start the sensor streaming afterwards (tools/i2c_table.py, then its
streaming register), and read the link's counters with --state-only.

PHY.bin is the DC-PHY receive settings file in the "ODPH" format of
omamobile's phy-gs201-mipi-dcphy-rx.c, made from the phone's own camera
software (omamobile's tools/extract-camera-data). It is the user's own
and never committed here.

Layout (Google's zuma DT, the same as zumapro's in omamobile's driver):
nine PHY slaves at 0x1c100000 + 0x1200, 0x1700, 0x2200, 0x2700, 0x2c00,
0x3100, 0x3600, 0x3700, 0x3c00 (reset bits 0..8); the four-lane links are
0 (slave 0), 1 (1), 2 (2), 4 (3, with slave 4's clock lane) and 6 (5,
with slave 6's). The shared bias block is at 0x1c101000. CSIS link n is
at 0x1c040000 + n * 0x10000.
"""

import argparse
import re
import struct
import subprocess
import sys
import time

PHY = 0x1C10_0000
BIAS = PHY + 0x1000
LANE = 0x100
PMU_PHY_ISO = 0x1546_3EBC
PD_ISPFE_STATUS = 0x1546_2484
SYSREG_RESET = 0x1C02_0500

# link -> (slave offset, clock-only partner offset, reset bits)
LAYOUT = {
    0: (0x1200, 0, 1 << 0),
    1: (0x1700, 0, 1 << 1),
    2: (0x2200, 0, 1 << 2),
    4: (0x2700, 0x2C00, (1 << 3) | (1 << 4)),
    6: (0x3100, 0x3600, (1 << 5) | (1 << 6)),
}

# CSIS link registers (omamobile gs201-csis-regs.h; zuma's link is
# version 0x08010000, as zumapro's).
CMN_CTRL, UPD_SDW = 0x04, 0x0C
INT_MSK0, INT_SRC0, INT_MSK1, INT_SRC1 = 0x10, 0x14, 0x18, 0x1C
INT_MSK_FS, INT_SRC_FS, INT_MSK_FE, INT_SRC_FE = 0x20, 0x24, 0x28, 0x2C
ISP_CONFIG = lambda ch: 0x40 + 0x10 * ch
ISP_RESOL = lambda ch: 0x44 + 0x10 * ch
FRM_CNT = lambda ch: 0x500 + 4 * ch
LRTE_CONFIG, DBG_OPTION = 0x600, 0x690
INT0_ERRORS = 0x7F | (0xFFF << 12)
INT1_FS, INT1_FE, INT1_ERRORS = 1 << 2, 1 << 1, 0xF << 3

ADB = ["adb"]


def shell(*args):
    out = subprocess.run(ADB + ["shell"] + [str(a) for a in args], capture_output=True, text=True)
    return out.stdout.strip()


def peek(addr, words=1):
    out = shell("peek", hex(addr), words)
    vals = []
    for line in out.splitlines():
        m = re.match(r"0x[0-9a-f]+:\s+(.*)", line.strip())
        if m:
            vals += [int(v, 16) for v in m.group(1).split()]
    if len(vals) != words:
        sys.exit(f"peek {addr:#x}: {out}")
    return vals if words > 1 else vals[0]


def poke(addr, value):
    out = shell("poke", hex(addr), hex(value & 0xFFFF_FFFF))
    if "error" in out.lower() or "must" in out:
        sys.exit(f"poke {addr:#x}: {out}")


def update(addr, mask, value):
    poke(addr, (peek(addr) & ~mask) | (value & mask))


def link_base(n):
    return 0x1C04_0000 + 0x10000 * n


def state(link):
    b = link_base(link)
    print(f"pd_ispfe status {peek(PD_ISPFE_STATUS):#x}, PHY iso {peek(PMU_PHY_ISO):#x}, "
          f"slave resets {peek(SYSREG_RESET):#x}")
    regs = peek(b, 12)
    print(f"link {link}: version {regs[0]:#010x} CMN_CTRL {regs[1]:#010x} "
          f"INT_MSK0/SRC0 {regs[4]:#x}/{regs[5]:#x} INT_MSK1/SRC1 {regs[6]:#x}/{regs[7]:#x} "
          f"FS {regs[9]:#x} FE {regs[11]:#x}")
    print(f"link {link}: ch0 config {peek(b + ISP_CONFIG(0)):#x} resol {peek(b + ISP_RESOL(0)):#x} "
          f"frames {peek(b + FRM_CNT(0))}")
    if link in LAYOUT:
        off, partner, _ = LAYOUT[link]
        clk = PHY + off
        print(f"PHY slave {off:#x}: clock GNR_CON0 {peek(clk):#x}, "
              f"lane0 GNR_CON0 {peek(clk + LANE):#x} TIME_CON0 {peek(clk + LANE + 0x30):#x}; "
              f"bias {[hex(v) for v in peek(BIAS, 5)]}")


def load_phy(path):
    data = open(path, "rb").read()
    magic, version, n, _ = struct.unpack_from("<IHHI", data, 0)
    if magic != 0x4850444F or version != 1:
        sys.exit(f"{path}: not an ODPH v1 file")
    pos, sections = 12, {}
    for _ in range(n):
        typ, cols, n_ops, n_rates, _, lo, hi = struct.unpack_from("<BBHHHII", data, pos)
        pos += 16
        ops = [struct.unpack_from("<BBHII", data, pos + 12 * i) for i in range(n_ops)]
        pos += 12 * n_ops
        row = 1 + cols
        rates = struct.unpack_from(f"<{n_rates * row}I", data, pos)
        pos += 4 * n_rates * row
        sections[typ] = (ops, [rates[i * row:(i + 1) * row] for i in range(n_rates)], lo, hi)
    return sections


def run_block(ops, cols, block, base):
    for blk, op, off, value, mask in ops:
        if blk != block:
            continue
        if op == 0:
            poke(base + off, value)
        elif op == 1:
            update(base + off, mask, value)
        else:
            update(base + off, mask, cols[value])


def phy_on(sections, link, lanes, rate):
    ops, rows, lo, hi = sections[0]  # D-PHY
    if not lo <= rate <= hi:
        sys.exit(f"rate {rate} outside {lo}..{hi}")
    cols = [r for r in rows if r[0] <= rate][-1][1:]
    off, partner, reset_bits = LAYOUT[link]
    clk = PHY + off
    if peek(PMU_PHY_ISO) & 1 == 0:
        # As Linux's exynos_pmu_update: the monitor's atomic "set" alias
        # (offset | 0xC000) with the bit number. A plain write of 1 to
        # 0x15463EBC through the same SMC reset the phone.
        alias = (PMU_PHY_ISO & ~0xFFFF) | (PMU_PHY_ISO & 0x3FFF) | 0xC000
        print("smc:", shell("smc", "0x82000504", hex(alias), "1", "0"))
        if peek(PMU_PHY_ISO) & 1 == 0:
            sys.exit("DC-PHY isolation still on")
    update(SYSREG_RESET, reset_bits, reset_bits)
    poke(clk, 0)
    if partner:
        poke(PHY + partner, 0)
    for i in range(lanes):
        poke(clk + LANE * (i + 1), 0)
    time.sleep(0.001)
    run_block(ops, cols, 0, BIAS)
    run_block(ops, cols, 2, clk)
    if partner and lanes > 2:
        poke(PHY + partner, peek(clk))
    for i in range(lanes):
        run_block(ops, cols, 1, clk + LANE * (i + 1))
    time.sleep(0.001)


# Every PHY slave in the phone's DT (offset, data lanes; 0 = clock lane only).
SLAVES = [(0x1200, 4), (0x1700, 4), (0x2200, 4), (0x2700, 4), (0x2C00, 0),
          (0x3100, 4), (0x3600, 0), (0x3700, 4), (0x3C00, 0)]


def phy_all_on(sections, rate, cphy=False):
    """Every slave out of reset and on (clock lane, then its data lanes; in
    C-PHY mode up to three trios, no clock lane), for finding a sensor's
    link when the wiring is unknown."""
    if (1 if cphy else 0) not in sections:
        sys.exit(f"no {'C' if cphy else 'D'}-PHY section in the PHY file")
    ops, rows, lo, hi = sections[1 if cphy else 0]
    if not lo <= rate <= hi:
        sys.exit(f"rate {rate} outside {lo}..{hi}")
    cols = [r for r in rows if r[0] <= rate][-1][1:]
    if peek(PMU_PHY_ISO) & 1 == 0:
        alias = (PMU_PHY_ISO & ~0xFFFF) | (PMU_PHY_ISO & 0x3FFF) | 0xC000
        print("smc:", shell("smc", "0x82000504", hex(alias), "1", "0"))
        if peek(PMU_PHY_ISO) & 1 == 0:
            sys.exit("DC-PHY isolation still on")
    update(SYSREG_RESET, 0x1FF, 0x1FF)
    run_block(ops, cols, 0, BIAS)
    for off, lanes in SLAVES:
        clk = PHY + off
        if cphy:
            lanes = min(lanes, 3)
        else:
            run_block(ops, cols, 2, clk)
        for i in range(lanes):
            run_block(ops, cols, 1, clk + LANE * (i + 1))


def link_on(link, lanes, width, height, cphy=False):
    b = link_base(link)
    poke(b + CMN_CTRL, peek(b + CMN_CTRL) | 2)  # soft reset
    time.sleep(0.002)
    keep = peek(b + CMN_CTRL) & ~(1 | 2 | (3 << 8) | (3 << 10) | (7 << 13) | (1 << 21))
    poke(b + DBG_OPTION, 0)
    poke(b + INT_SRC0, 0xFFFF_FFFF)
    poke(b + INT_SRC1, 0xFFFF_FFFF)
    for ch in range(4):
        used = ch == 0
        dt = 0x2B if used else 0x3F
        vc = 0 if used else 15
        poke(b + ISP_CONFIG(ch), (dt << 2) | (3 << 12) | (vc << 16))
        poke(b + ISP_RESOL(ch), (height << 16 | width) if used else 0)
    poke(b + LRTE_CONFIG, 0x7FFF)
    poke(b + UPD_SDW, 0xF)
    poke(b + INT_MSK0, INT0_ERRORS)
    poke(b + INT_MSK1, INT1_FS | INT1_FE | INT1_ERRORS)
    poke(b + CMN_CTRL, keep | 1 | ((lanes - 1) << 8) | (3 << 10) | (2 << 13) | (1 << 12)
         | ((1 << 21) if cphy else 0))


def main():
    global ADB
    ap = argparse.ArgumentParser()
    ap.add_argument("--phy")
    ap.add_argument("--link", type=int, default=0)
    ap.add_argument("--all", action="store_true", help="every PHY slave and all 12 links at once")
    ap.add_argument("--cphy", action="store_true", help="C-PHY: --lanes are trios (at most 3), --rate in Msps (with --all)")
    ap.add_argument("--lanes", type=int, default=4)
    ap.add_argument("--rate", type=int, default=1440, help="Mbps a lane")
    ap.add_argument("--width", type=int, default=4080)
    ap.add_argument("--height", type=int, default=3072)
    ap.add_argument("--state-only", action="store_true")
    ap.add_argument("--serial")
    args = ap.parse_args()
    if args.serial:
        ADB = ["adb", "-s", args.serial]
    if not 0 <= args.link < 12:
        sys.exit("--link is 0..11")
    if peek(PD_ISPFE_STATUS) & 1 == 0:
        sys.exit("the ISP-FE power domain is off")
    if args.all:
        if args.state_only:
            for n in range(12):
                b = link_base(n)
                r = peek(b, 12)
                print(f"link {n:2}: CMN {r[1]:#x} SRC0 {r[5]:#x} SRC1 {r[7]:#x} FS {r[9]:#x} FE {r[11]:#x} "
                      f"frames {peek(b + FRM_CNT(0))} last pkt {peek(b + 0x6A0):#x}")
            return
        lanes = min(args.lanes, 3) if args.cphy else args.lanes
        phy_all_on(load_phy(args.phy), args.rate, args.cphy)
        for n in range(12):
            link_on(n, lanes, args.width, args.height, args.cphy)
        print("all slaves and links on")
        return
    if args.state_only:
        state(args.link)
        return
    if args.link not in LAYOUT or not args.phy:
        sys.exit(f"--phy is needed, and --link one of {sorted(LAYOUT)}")
    phy_on(load_phy(args.phy), args.link, args.lanes, args.rate)
    link_on(args.link, args.lanes, args.width, args.height)
    state(args.link)


if __name__ == "__main__":
    main()
