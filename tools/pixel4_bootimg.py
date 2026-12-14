#!/usr/bin/env python3
"""Make a boot image that starts gen on a Google Pixel 4, for `fastboot boot`.

The Pixel 4's bootloader takes an Android boot image (header version 2):
a kernel, a ramdisk and the device trees it picks from by board id. gen's
image is the phone's own stock boot image with only the kernel replaced, so
the bootloader finds the device tree it expects (and applies its overlays to
it), and every header field it checks stays as Google set it. gen ignores
the ramdisk. Nothing is written to the phone: `fastboot boot` runs the
image once from RAM, and rebooting returns to Android. See
docs/hardware.md for the whole procedure.

  tools/pixel4_bootimg.py --stock boot.img [--out gen-boot.img] [--debug]

Builds the kernel with --features board-pixel4 (release unless --debug).
Needs only Python and Rust; tools/pixel4_bootimg_check.py checks the
result against AOSP's mkbootimg.
"""

import argparse
import os
import subprocess
import sys

import bootimg

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def build_kernel(debug, board="pixel4"):
    """Build gen for `board` and return the path of its raw Image."""
    target = os.path.join(ROOT, "kernel/target", board)
    profile = [] if debug else ["--release"]
    subprocess.run(["cargo", "build", "--manifest-path", os.path.join(ROOT, "kernel/Cargo.toml"),
                    "--features", f"board-{board}", "--target-dir", target, *profile], check=True)
    elf = os.path.join(target, "aarch64-unknown-none", "debug" if debug else "release", "gen-kernel")
    image = os.path.join(target, "Image")
    subprocess.run([sys.executable, os.path.join(ROOT, "tools/image.py"), elf, image], check=True)
    return image


def repack(stock, kernel, out):
    """Write `stock` with its kernel replaced by the raw Image `kernel`."""
    with open(stock, "rb") as f:
        try:
            header, parts = bootimg.parse(f.read())
        except ValueError as e:
            raise SystemExit(f"{stock}: {e}")
    if header["header_version"] != 2:
        raise SystemExit(f"{stock}: header version {header['header_version']}, expected 2 (Pixel 4 boot.img)")
    if not parts["dtb"]:
        raise SystemExit(f"{stock}: no device tree inside; is this the Pixel 4's boot.img?")
    with open(kernel, "rb") as f:
        parts["kernel"] = f.read()
    if parts["kernel"][56:60] != b"ARM\x64":
        raise SystemExit(f"{kernel}: not an arm64 Image")
    with open(out, "wb") as f:
        f.write(bootimg.build(header, parts))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--stock", required=True, help="boot.img from the Pixel 4 factory image")
    ap.add_argument("--out", default="gen-boot.img")
    ap.add_argument("--kernel", help="use this raw Image instead of building one")
    ap.add_argument("--debug", action="store_true", help="build the kernel without optimizations")
    args = ap.parse_args()
    kernel = args.kernel or build_kernel(args.debug)
    repack(args.stock, kernel, args.out)
    print(f"{args.out}: ready. With the phone in fastboot mode: fastboot boot {args.out}")


if __name__ == "__main__":
    main()
