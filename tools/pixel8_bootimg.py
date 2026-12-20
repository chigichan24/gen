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

  tools/pixel8_bootimg.py --stock boot.img [--out gen-boot.img] [--debug] [--guest BUNDLE]

With --guest, a guest bundle (built in gen-AppFunctions) follows gen's
image in the boot image's kernel part; gen finds it there and boots it
under its hypervisor (kernel/src/guest.rs: appended_bundle). Not in the
ramdisk: under `fastboot boot` the Pixel 8's bootloader passes only the
board's own ramdisks.

Builds the kernel with --features board-pixel8 (release unless --debug).
tools/pixel8_bootimg_check.py checks the result against AOSP's mkbootimg.
"""

import argparse
import os
import sys

import bootimg
import pixel4_bootimg


def with_bundle(image, bundle):
    """gen's raw `image` with a guest bundle after it, where gen looks for
    one: the image's bytes rounded up to 64 KiB (kernel/src/guest.rs:
    appended_offset; a raw image is exactly __image_end - _start long)."""
    at = (len(image) + 0xFFFF) & ~0xFFFF
    return image + b"\0" * (at - len(image)) + bundle


def repack(stock, kernel, out, guest=None):
    """Write `stock` with its kernel replaced by the raw Image `kernel`, and,
    with `guest`, that guest bundle appended to the kernel."""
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
    if guest:
        with open(guest, "rb") as f:
            bundle = f.read()
        if bundle[:8] != b"GENGUEST":
            raise SystemExit(f"{guest}: not a guest bundle")
        parts["kernel"] = with_bundle(parts["kernel"], bundle)
    image = bootimg.build(header, parts)
    if avb:
        # A big guest may not fit the 64 MiB partition; `fastboot boot`
        # never writes the partition, so the footer moves past it.
        # Without a guest the image must still fit the stock partition.
        size = len(data)
        if guest:
            size = max(size, (len(image) + len(avb[1]) + (8 << 20)) // (4 << 20) * (4 << 20))
        try:
            image = bootimg.with_avb_footer(image, *avb, partition_size=size)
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
    ap.add_argument("--guest", metavar="BUNDLE", help="carry this guest bundle after gen's image")
    args = ap.parse_args()
    kernel = args.kernel or pixel4_bootimg.build_kernel(args.debug, board="pixel8")
    repack(args.stock, kernel, args.out, args.guest)
    print(f"{args.out}: ready. With the phone in fastboot mode: fastboot boot {args.out}")


if __name__ == "__main__":
    main()
