#!/usr/bin/env python3
"""Check that the kernel copies itself to its link address from any load
address, by running its first instructions in an emulator (Unicorn).

A phone's bootloader picks where the raw Image goes, and QEMU only ever
loads it above the link address. This runs the boot code from addresses
below, above and far from the link address, overlapping and not, and
checks that it reaches its own copy with every byte in place and the
device tree pointer kept.

  tools/relocate_check.py [ELF]    (needs: pip install unicorn)
"""

import os
import struct
import sys

from unicorn import Uc, UcError, UC_ARCH_ARM64, UC_MODE_ARM, UC_HOOK_CODE
from unicorn.arm64_const import UC_ARM64_REG_PC, UC_ARM64_REG_X0, UC_ARM64_REG_X19

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from image import raw_image  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ELF = os.path.join(ROOT, "kernel/target/aarch64-unknown-none/debug/gen-kernel")
MRS_X1_MPIDR = struct.pack("<I", 0xd53800a1)  # first instruction after the copy
MIB = 1 << 20
DEVICE_TREE = 0x1234_5000


def link_address(elf):
    entry, = struct.unpack_from("<Q", elf, 0x18)
    return entry


def run(image, link, load):
    span_lo = min(link, load) & ~(MIB - 1)
    span_hi = (max(link, load) + len(image) + 2 * MIB) & ~(MIB - 1)
    uc = Uc(UC_ARCH_ARM64, UC_MODE_ARM)
    if span_hi - span_lo <= 1 << 30:
        uc.mem_map(span_lo, span_hi - span_lo)
    else:  # far apart (a board whose RAM is above 4 GiB): map each end
        for base in (load, link):
            uc.mem_map(base & ~(MIB - 1), (len(image) + 4 * MIB) & ~(MIB - 1))
    uc.mem_write(load, image)
    uc.reg_write(UC_ARM64_REG_X0, DEVICE_TREE)
    done = []

    def hook(uc, address, size, _):
        if link <= address < link + len(image) and uc.mem_read(address, 4) == MRS_X1_MPIDR:
            done.append(address)
            uc.emu_stop()

    uc.hook_add(UC_HOOK_CODE, hook)
    try:
        uc.emu_start(load, span_hi, count=len(image))  # 1 instruction per byte is plenty
    except UcError as e:
        return f"CPU exception at {uc.reg_read(UC_ARM64_REG_PC):#x}: {e}"
    if not done:
        return f"never reached its copy (pc {uc.reg_read(UC_ARM64_REG_PC):#x})"
    if bytes(uc.mem_read(link, len(image))) != image:
        return "the copy differs from the image"
    if uc.reg_read(UC_ARM64_REG_X19) != DEVICE_TREE:
        return "lost the device tree pointer"
    return None


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else ELF
    with open(path, "rb") as f:
        elf = f.read()
    image, link = raw_image(elf), link_address(elf)
    size = (len(image) + 2 * MIB - 1) & ~(2 * MIB - 1)
    cases = {
        "at the link address": link,
        "2 MiB below (overlapping)": link - 2 * MIB,
        "2 MiB above (overlapping)": link + 2 * MIB,
        "far below": link - size - 4 * MIB,
        "far above": link + size + 4 * MIB,
    }
    if link >= 1 << 32:
        # The kernel lives above 4 GiB (Pixel 8); the bootloader loads it low.
        cases["below 4 GiB, where the bootloader loads it"] = 0x8008_0000
    failed = 0
    for name, load in cases.items():
        error = run(image, link, load)
        print(f"load {load:#x} ({name}): {error or 'ok'}")
        failed += error is not None
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
