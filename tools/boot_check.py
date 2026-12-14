#!/usr/bin/env python3
"""Boot the kernel on each machine configuration gen supports and check it.

Real hardware differs from QEMU's default `virt` machine; each configuration
here stands in for one difference (see docs/hardware.md). A configuration
passes when the kernel reports the expected hardware, its timer interrupts
arrive, the isolation self-test passes (it needs the timer to stop a Cell
that never exits), and the display and touch come up.

  tools/boot_check.py            # build, then check every configuration
  tools/boot_check.py --no-build
"""

import argparse
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

KERNEL = "kernel/target/aarch64-unknown-none/debug/gen-kernel"
IMAGE = "kernel/target/Image"
VTIMER_DIR = "kernel/target/virtual-timer"
VTIMER_KERNEL = VTIMER_DIR + "/aarch64-unknown-none/debug/gen-kernel"

# name -> (extra tools/qemu.py arguments, lines the serial log must contain)
CONFIGS = {
    # QEMU's default, what every other test uses.
    "gicv2": (["--gic", "2"], ["running at EL1", "interrupt controller GICv2"]),
    # Snapdragon phones (Pixel 4): GICv3, entered at EL1 (EL2 is the vendor's).
    "gicv3": (["--gic", "3"], ["running at EL1", "interrupt controller GICv3"]),
    # Tensor phones (Pixel 6 and later): GICv3, entered at EL2.
    "gicv3-el2": (["--gic", "3", "--el2"], ["hypervisor at EL2", "interrupt controller GICv3"]),
    "gicv2-el2": (["--gic", "2", "--el2"], ["hypervisor at EL2", "interrupt controller GICv2"]),
    # The raw Image a phone's bootloader loads: QEMU puts it 2 MiB above
    # the link address and passes a device tree, as a bootloader does.
    "image": (["--kernel", IMAGE], ["device tree at", "running at EL1"]),
    # Snapdragon phones again, ticking with the virtual timer as they must.
    "gicv3-vtimer": (["--gic", "3", "--kernel", VTIMER_KERNEL],
                     ["running at EL1", "interrupt controller GICv3", "timer: virtual"]),
}
ALWAYS = [
    "gen: timer ticked 3 times",
    "ran for 300 ms without exiting and was stopped",
    "gen: display ready, touch ready",
]


def check(name, extra, expect):
    out = subprocess.run(
        [sys.executable, os.path.join(ROOT, "tools", "qemu.py"), "--seconds", "4", *extra],
        cwd=ROOT, capture_output=True, text=True, timeout=120,
    ).stdout
    missing = [line for line in expect + ALWAYS if line not in out]
    if "panic" in out:
        missing.append("(no panic)")
    print(f"{name}: {'ok' if not missing else 'FAILED'}")
    for line in missing:
        print(f"  missing: {line}")
    if missing:
        print("  serial log:\n    " + "\n    ".join(out.splitlines()))
    return not missing


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--no-build", action="store_true")
    ap.add_argument("-k", dest="only", help="only this configuration")
    args = ap.parse_args()
    if not args.no_build:
        subprocess.run(["cargo", "build", "--manifest-path", "kernel/Cargo.toml"], cwd=ROOT, check=True)
        subprocess.run([sys.executable, "tools/image.py", KERNEL, IMAGE], cwd=ROOT, check=True)
        subprocess.run(["cargo", "build", "--manifest-path", "kernel/Cargo.toml", "--features",
                        "virtual-timer", "--target-dir", VTIMER_DIR], cwd=ROOT, check=True)
    results = [check(n, *c) for n, c in CONFIGS.items() if not args.only or n == args.only]
    sys.exit(0 if all(results) else 1)


if __name__ == "__main__":
    main()
