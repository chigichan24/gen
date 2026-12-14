#!/usr/bin/env python3
"""Turn the kernel ELF into a raw arm64 Image, the form bootloaders load.

The kernel starts with the arm64 Linux Image header (kernel/src/main.rs),
so the raw bytes from its first loaded address on are a valid Image:
QEMU's -kernel and a phone's bootloader both accept it. The kernel copies
itself to its link address wherever it is loaded.

  tools/image.py ELF OUT
"""

import struct
import sys

PT_LOAD = 1


def raw_image(elf):
    if elf[:4] != b"\x7fELF" or elf[4] != 2 or elf[5] != 1:
        raise SystemExit("not a 64-bit little-endian ELF")
    phoff, = struct.unpack_from("<Q", elf, 0x20)
    phentsize, phnum = struct.unpack_from("<HH", elf, 0x36)
    segments = []
    for i in range(phnum):
        p_type, _, offset, _, paddr, filesz, _, _ = struct.unpack_from("<IIQQQQQQ", elf, phoff + i * phentsize)
        if p_type == PT_LOAD and filesz:
            segments.append((paddr, elf[offset:offset + filesz]))
    if not segments:
        raise SystemExit("no loadable segments")
    base = min(addr for addr, _ in segments)
    end = max(addr + len(data) for addr, data in segments)
    out = bytearray(end - base)
    for addr, data in segments:
        out[addr - base:addr - base + len(data)] = data
    if out[56:60] != b"ARM\x64":
        raise SystemExit("the first loaded byte is not an arm64 Image header")
    return bytes(out)


def main():
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    with open(sys.argv[1], "rb") as f:
        image = raw_image(f.read())
    with open(sys.argv[2], "wb") as f:
        f.write(image)
    print(f"{sys.argv[2]}: {len(image)} bytes")


if __name__ == "__main__":
    main()
