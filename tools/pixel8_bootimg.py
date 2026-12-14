#!/usr/bin/env python3
"""Make a boot image that starts gen on a Google Pixel 8, for `fastboot boot`.

The Pixel 8 (Tensor G3, "shiba") boots Android boot images of header
version 4: boot.img holds only the kernel (and possibly a boot signature);
the device trees, the board's ramdisk and the load addresses live in
vendor_boot and vendor_kernel_boot, which this leaves alone. So gen's image
is the phone's own stock boot.img with only the kernel replaced, and the
bootloader still builds the device tree it always does and passes it to
gen.

The stock image from a factory zip is signed: an AVB hash footer at the end
of the 64 MiB partition image. The footer is kept, moved to describe the
new contents; the signed hash inside it no longer matches, which an
unlocked bootloader reports (orange state) and accepts. `fastboot boot`
runs the image once from RAM; rebooting returns to Android. See
docs/hardware.md for the whole procedure.

  tools/pixel8_bootimg.py --stock boot.img [--out gen-boot.img] [--debug]

Builds the kernel with --features board-pixel8 (release unless --debug).
tools/pixel8_bootimg_check.py checks the result against AOSP's mkbootimg.
"""

import argparse
import os
import sys

import bootimg
import pixel4_bootimg


def repack(stock, kernel, out):
    """Write `stock` with its kernel replaced by the raw Image `kernel`."""
    with open(stock, "rb") as f:
        data = f.read()
    try:
        header, parts = bootimg.parse(data)
        avb = bootimg.avb_footer(data)
    except ValueError as e:
        raise SystemExit(f"{stock}: {e}")
    if header["header_version"] != 4:
        raise SystemExit(f"{stock}: header version {header['header_version']}, expected 4 (Pixel 8 boot.img)")
    with open(kernel, "rb") as f:
        parts["kernel"] = f.read()
    if parts["kernel"][56:60] != b"ARM\x64":
        raise SystemExit(f"{kernel}: not an arm64 Image")
    image = bootimg.build(header, parts)
    if avb:
        try:
            image = bootimg.with_avb_footer(image, *avb, partition_size=len(data))
        except ValueError as e:
            raise SystemExit(f"{stock}: {e}")
    with open(out, "wb") as f:
        f.write(image)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--stock", required=True, help="boot.img from the Pixel 8 factory image")
    ap.add_argument("--out", default="gen-boot.img")
    ap.add_argument("--kernel", help="use this raw Image instead of building one")
    ap.add_argument("--debug", action="store_true", help="build the kernel without optimizations")
    args = ap.parse_args()
    kernel = args.kernel or pixel4_bootimg.build_kernel(args.debug, board="pixel8")
    repack(args.stock, kernel, args.out)
    print(f"{args.out}: ready. With the phone in fastboot mode: fastboot boot {args.out}")


if __name__ == "__main__":
    main()
