#!/usr/bin/env python3
"""Check tools/pixel4_bootimg.py without a phone.

Builds a stand-in for the Pixel 4's stock boot image with AOSP's mkbootimg
(header version 2, the Pixel 4's page size and load addresses, a ramdisk
and a device tree), runs the tool on it, unpacks the result with AOSP's
unpack_bootimg and checks that only the kernel changed: to gen's raw Image,
byte for byte, with every other part and header field (the SHA-1 id
recomputed) as AOSP's tools write them. Also checks that the tool refuses
images that are not a Pixel 4 boot.img.

  tools/pixel4_bootimg_check.py   (needs: apt install mkbootimg)
"""

import os
import shlex
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import pixel4_bootimg  # noqa: E402

# What the Pixel 4's stock boot.img uses (Android 10 launch device).
STOCK = ["--header_version", "2", "--pagesize", "4096", "--base", "0x00000000",
         "--kernel_offset", "0x00008000", "--ramdisk_offset", "0x01000000",
         "--tags_offset", "0x00000100", "--dtb_offset", "0x01f00000",
         "--os_version", "13.0.0", "--os_patch_level", "2022-10",
         "--cmdline", "console=null androidboot.hardware=flame"]


def mkbootimg(args, tmp):
    """AOSP's mkbootimg. Debian/Ubuntu's package imports a GKI signing
    module it does not ship; boot images without GKI signatures never use
    it, so a stand-in module lets the tool start."""
    stub = os.path.join(tmp, "stub", "gki")
    os.makedirs(stub, exist_ok=True)
    with open(os.path.join(stub, "generate_gki_certificate.py"), "w") as f:
        f.write("def generate_gki_certificate(*args, **kwargs):\n    raise SystemExit('GKI signing not available')\n")
    open(os.path.join(stub, "__init__.py"), "w").close()
    env = dict(os.environ, PYTHONPATH=os.path.join(tmp, "stub"))
    subprocess.run(["mkbootimg", *args], check=True, env=env)


def stock_image(tmp, header_version="2"):
    parts = {"kernel": os.urandom(5000), "ramdisk": os.urandom(3000), "dtb": os.urandom(2000)}
    for name, data in parts.items():
        with open(os.path.join(tmp, name), "wb") as f:
            f.write(data)
    args = list(STOCK)
    args[args.index("--header_version") + 1] = header_version
    if header_version != "2":
        i = args.index("--dtb_offset")
        del args[i:i + 2]
    out = os.path.join(tmp, f"stock-v{header_version}.img")
    mkbootimg([*args, "--kernel", os.path.join(tmp, "kernel"), "--ramdisk", os.path.join(tmp, "ramdisk"),
               *(["--dtb", os.path.join(tmp, "dtb")] if header_version == "2" else []),
               "--output", out], tmp)
    return out


def parts(boot_img, tmp):
    out = os.path.join(tmp, os.path.basename(boot_img) + ".d")
    args = shlex.split(subprocess.run(
        ["unpack_bootimg", "--boot_img", boot_img, "--out", out, "--format", "mkbootimg"],
        check=True, capture_output=True, text=True).stdout)
    files = {}
    for flag in ("--kernel", "--ramdisk", "--dtb"):
        if flag in args:
            with open(args[args.index(flag) + 1], "rb") as f:
                files[flag] = f.read()
    # Header fields: everything but the file paths.
    paths = ("--kernel", "--ramdisk", "--dtb")
    fields = [a for i, a in enumerate(args) if a not in paths and not (i > 0 and args[i - 1] in paths)]
    return files, fields


def main():
    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        kernel = os.path.join(tmp, "Image")
        subprocess.run([sys.executable, os.path.join(ROOT, "tools/image.py"),
                        os.path.join(ROOT, "kernel/target/aarch64-unknown-none/debug/gen-kernel"), kernel],
                       check=True, capture_output=True)
        stock = stock_image(tmp)
        out = os.path.join(tmp, "gen-boot.img")
        pixel4_bootimg.repack(stock, kernel, out)
        (old, old_fields), (new, new_fields) = parts(stock, tmp), parts(out, tmp)
        # AOSP's mkbootimg, given the same parts and fields, must write the
        # very same bytes (header id included).
        ref = os.path.join(tmp, "reference.img")
        mkbootimg([*new_fields, "--kernel", kernel,
                   "--ramdisk", os.path.join(tmp, "ramdisk"), "--dtb", os.path.join(tmp, "dtb"),
                   "--output", ref], tmp)
        with open(ref, "rb") as a, open(out, "rb") as b:
            if a.read() != b.read():
                failures.append("differs from what AOSP's mkbootimg writes")
        with open(kernel, "rb") as f:
            if new["--kernel"] != f.read():
                failures.append("the kernel is not gen's Image")
        for flag in ("--ramdisk", "--dtb"):
            if new.get(flag) != old.get(flag):
                failures.append(f"{flag[2:]} changed")
        if new_fields != old_fields:
            failures.append(f"header fields changed: {old_fields} -> {new_fields}")
        not_boot = os.path.join(tmp, "not-a-boot-image.img")
        with open(not_boot, "wb") as f:
            f.write(os.urandom(8192))
        for bad in (stock_image(tmp, header_version="1"), not_boot):
            try:
                pixel4_bootimg.repack(bad, kernel, os.path.join(tmp, "bad.img"))
                failures.append(f"accepted {os.path.basename(bad)}")
            except SystemExit:
                pass
    for f in failures:
        print("FAILED:", f)
    print("pixel4 boot image: " + ("ok" if not failures else "FAILED"))
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
