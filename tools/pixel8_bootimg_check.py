#!/usr/bin/env python3
"""Check tools/pixel8_bootimg.py without a phone.

Builds stand-ins for the Pixel 8's stock boot image with AOSP's mkbootimg
(header version 4, a ramdisk, optionally a boot signature and an AVB hash
footer padded to the 64 MiB partition, the way factory images ship it),
runs the tool on them, unpacks the result with AOSP's unpack_bootimg and
checks that only the kernel changed: to gen's raw Image, byte for byte,
with every other part and header field as AOSP's tools write them, and the
AVB footer moved to describe the new contents. Also checks that the tool
refuses images that are not a Pixel 8 boot.img, or whose partition gen
would not fit.

  tools/pixel8_bootimg_check.py   (needs: apt install mkbootimg)
"""

import os
import struct
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import pixel8_bootimg  # noqa: E402
import pixel4_bootimg_check  # noqa: E402
from pixel4_bootimg_check import mkbootimg, parts  # noqa: E402

STOCK = ["--header_version", "4", "--os_version", "14.0.0", "--os_patch_level", "2024-10", "--cmdline", ""]
PARTITION = 64 * 1024 * 1024
FOOTER = ">4sIIQQQ28s"  # external/avb avb_footer.h, big-endian
SIGNATURE_SIZE_AT = 1580  # boot_img_hdr_v4.signature_size


def pad4k(data):
    return data + b"\0" * (-len(data) % 4096)


def stock_image(tmp, name, signature=b"", avb=False, partition=PARTITION):
    with open(os.path.join(tmp, "kernel"), "wb") as f:
        f.write(os.urandom(5000))
    with open(os.path.join(tmp, "ramdisk"), "wb") as f:
        f.write(os.urandom(3000))
    out = os.path.join(tmp, name)
    mkbootimg([*STOCK, "--kernel", os.path.join(tmp, "kernel"), "--ramdisk", os.path.join(tmp, "ramdisk"),
               "--output", out], tmp)
    with open(out, "rb") as f:
        image = f.read()
    if signature:  # mkbootimg only makes one with GKI keys; add it the way it would
        image = bytearray(image)
        image[SIGNATURE_SIZE_AT:SIGNATURE_SIZE_AT + 4] = struct.pack("<I", len(signature))
        image = bytes(image) + pad4k(signature)
    if avb:  # what `avbtool add_hash_footer --partition_size` leaves
        vbmeta = b"AVB0" + os.urandom(1500)
        signed = pad4k(image) + vbmeta
        signed += b"\0" * (partition - 64 - len(signed))
        image = signed + struct.pack(FOOTER, b"AVBf", 1, 0, len(image), len(pad4k(image)), len(vbmeta), b"\0" * 28)
    with open(out, "wb") as f:
        f.write(image)
    return out


def check(tmp, kernel, stock, failures, label):
    out = os.path.join(tmp, f"gen-{label}.img")
    pixel8_bootimg.repack(stock, kernel, out)
    (old, old_fields), (new, new_fields) = parts(stock, tmp), parts(out, tmp)
    with open(kernel, "rb") as f:
        if new["--kernel"] != f.read():
            failures.append(f"{label}: the kernel is not gen's Image")
    if new.get("--ramdisk") != old.get("--ramdisk"):
        failures.append(f"{label}: ramdisk changed")
    if new_fields != old_fields:
        failures.append(f"{label}: header fields changed: {old_fields} -> {new_fields}")
    with open(stock, "rb") as f:
        stock_data = f.read()
    with open(out, "rb") as f:
        data = f.read()
    # AOSP's mkbootimg, given the same parts and fields, writes the same
    # bytes up to the boot signature.
    ref = os.path.join(tmp, f"reference-{label}.img")
    ramdisk = os.path.join(tmp, f"ramdisk-{label}")
    with open(ramdisk, "wb") as f:
        f.write(old["--ramdisk"])
    mkbootimg([*new_fields, "--kernel", kernel, "--ramdisk", ramdisk, "--output", ref], tmp)
    with open(ref, "rb") as f:
        reference = f.read()
    signature_size, = struct.unpack_from("<I", stock_data, SIGNATURE_SIZE_AT)
    boot = data[:len(reference) + len(pad4k(b"\0" * signature_size))]
    if boot[:SIGNATURE_SIZE_AT] + boot[SIGNATURE_SIZE_AT + 4:len(reference)] != \
            reference[:SIGNATURE_SIZE_AT] + reference[SIGNATURE_SIZE_AT + 4:]:
        failures.append(f"{label}: differs from what AOSP's mkbootimg writes")
    if signature_size:
        old_sig_at = len(stock_data[:4096]) + len(pad4k(old["--kernel"])) + len(pad4k(old["--ramdisk"]))
        if boot[len(reference):len(reference) + signature_size] != stock_data[old_sig_at:old_sig_at + signature_size]:
            failures.append(f"{label}: boot signature not kept")
    if stock_data[-64:][:4] != b"AVBf":
        if data != boot:
            failures.append(f"{label}: unsigned stock image, but the output has more than the boot image")
        return
    if len(data) != len(stock_data):
        failures.append(f"{label}: {len(data)} bytes, partition is {len(stock_data)}")
    magic, major, minor, size, offset, vbmeta_size, _ = struct.unpack(FOOTER, data[-64:])
    _, _, _, _, old_offset, old_vbmeta_size, _ = struct.unpack(FOOTER, stock_data[-64:])
    if (magic, major, minor) != (b"AVBf", 1, 0) or size != len(boot) or offset != len(pad4k(boot)):
        failures.append(f"{label}: AVB footer does not describe the new image: {size=} {offset=}")
    if data[offset:offset + vbmeta_size] != stock_data[old_offset:old_offset + old_vbmeta_size]:
        failures.append(f"{label}: vbmeta blob not kept")
    if any(data[len(boot):offset]) or any(data[offset + vbmeta_size:-64]):
        failures.append(f"{label}: padding is not zero")


def main():
    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        kernel = os.path.join(tmp, "Image")
        subprocess.run([sys.executable, os.path.join(ROOT, "tools/image.py"),
                        os.path.join(ROOT, "kernel/target/aarch64-unknown-none/debug/gen-kernel"), kernel],
                       check=True, capture_output=True)
        cases = {
            "plain": stock_image(tmp, "stock-plain.img"),
            "signed": stock_image(tmp, "stock-signed.img", avb=True),
            "gki-signature": stock_image(tmp, "stock-gki.img", signature=os.urandom(1024), avb=True),
        }
        for label, stock in cases.items():
            check(tmp, kernel, stock, failures, label)
        not_boot = os.path.join(tmp, "not-a-boot-image.img")
        with open(not_boot, "wb") as f:
            f.write(os.urandom(8192))
        bad = [stock_image(tmp, "stock-small.img", avb=True, partition=8 * 1024 * 1024), not_boot,
               pixel4_bootimg_check.stock_image(tmp)]  # header version 2
        for image in bad:
            try:
                pixel8_bootimg.repack(image, kernel, os.path.join(tmp, "bad.img"))
                failures.append(f"accepted {os.path.basename(image)}")
            except SystemExit:
                pass
    for f in failures:
        print("FAILED:", f)
    print("pixel8 boot image: " + ("ok" if not failures else "FAILED"))
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
