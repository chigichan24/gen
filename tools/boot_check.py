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
import json
import socket
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

KERNEL = "kernel/target/aarch64-unknown-none/debug/gen-kernel"
IMAGE = "kernel/target/Image"
FB_DIR = "kernel/target/simple-framebuffer"
FB_KERNEL = FB_DIR + "/aarch64-unknown-none/debug/gen-kernel"
FB_IMAGE = FB_DIR + "/Image"
FB_BASE, FB_WIDTH, FB_HEIGHT = 0x4800_0000, 1080, 2280  # board/qemu_virt.rs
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
    "image": (["--kernel", IMAGE], ["running at EL1", "gen's memory is free"]),
    "image-el2": (["--kernel", IMAGE, "--el2"], ["hypervisor at EL2", "gen's memory is free"]),
    # Snapdragon phones again, ticking with the virtual timer as they must.
    "gicv3-vtimer": (["--gic", "3", "--kernel", VTIMER_KERNEL],
                     ["running at EL1", "interrupt controller GICv3", "timer: virtual"]),
}
# The raw Image with a device tree like a phone's: what the bootloader
# says about memory decides whether gen may boot. QEMU's own device tree is
# edited (needs dtc) to add what phones have: reserved firmware regions.
# name -> (QEMU arguments, device tree additions, line the log must contain,
# whether the boot must stop)
RESERVED = """
    reserved-memory {
        #address-cells = <2>; #size-cells = <2>; ranges;
        firmware@%x { reg = <0x0 0x%x 0x0 0x100000>; no-map; };
    };
"""
DEVICE_TREES = {
    "image-too-little-ram": (["-m", "64M"], None,
                             "kernel memory 0x40000000..0x48000000 is not RAM", True),
    "image-no-guest-ram": (["-m", "128M", "-machine", "virtualization=on"], None,
                           "guest memory 0x48000000..0x58000000 is not RAM", True),
    # Guest RAM beyond 256 MiB: whole free GiBs after gen's (isolation.rs).
    "image-guest-gibs": (["-m", "3G", "-machine", "virtualization=on"], None,
                         "and 2 GiB more at 0x80000000", False),
    "image-guest-gibs-reserved": (["-m", "3G", "-machine", "virtualization=on"],
                                  ("", RESERVED % (0xc0000000, 0xc0000000)),
                                  "and 1 GiB more at 0x80000000", False),
    "image-reserved-inside": (["-m", "128M"], ("", RESERVED % (0x47000000, 0x47000000)),
                              "overlaps reserved 0x47000000..0x47100000", True),
    "image-memreserve-inside": (["-m", "128M"], ("/memreserve/ 0x40100000 0x1000;", ""),
                                "overlaps reserved 0x40100000..0x40101000", True),
    "image-reserved-elsewhere": (["-m", "256M"], ("", RESERVED % (0x4c000000, 0x4c000000)),
                                 "1 RAM ranges, 1 reserved; gen's memory is free", False),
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


def device_tree(qemu_args, header, root, tmp):
    """QEMU's device tree for these arguments, with text added."""
    base = os.path.join(tmp, "base.dtb")
    subprocess.run(["qemu-system-aarch64", "-machine", "virt,dumpdtb=" + base, "-cpu", "cortex-a72",
                    "-nographic", *qemu_args], check=True, capture_output=True)
    dts = subprocess.run(["dtc", "-q", "-I", "dtb", "-O", "dts", base],
                         check=True, capture_output=True, text=True).stdout
    end = dts.rindex("};")  # the root node's end: subnodes go after properties
    dts = dts[:end] + root + dts[end:]
    dts = dts.replace("/dts-v1/;", "/dts-v1/;\n" + header, 1)
    out = os.path.join(tmp, "edited.dtb")
    subprocess.run(["dtc", "-q", "-I", "dts", "-O", "dtb", "-o", out, "-"],
                   input=dts, check=True, capture_output=True, text=True)
    return out


def boot_with_tree(name, qemu_args, edits, expect, must_stop):
    with tempfile.TemporaryDirectory() as tmp:
        extra = ["-dtb", device_tree(qemu_args, *edits, tmp)] if edits else []
        try:
            out = subprocess.run(
                ["qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72", "-nographic",
                 "-semihosting", "-kernel", IMAGE, *qemu_args, *extra],
                cwd=ROOT, capture_output=True, text=True, timeout=8,
            ).stdout
        except subprocess.TimeoutExpired as e:
            out = (e.stdout or b"").decode(errors="replace") + "\n(still running)"
    ok = expect in out and ("gen: panic" in out) == must_stop
    print(f"{name}: {'ok' if ok else 'FAILED'}")
    if not ok:
        print(f"  missing: {expect}")
        print("  serial log:\n    " + "\n    ".join(out.splitlines()))
    return ok


def read_framebuffer(qemu_args, seconds, tmp, kernel=FB_KERNEL):
    """Boot the simple-framebuffer kernel and read the framebuffer back."""
    from PIL import Image  # noqa: PLC0415
    sock, dump = os.path.join(tmp, "qmp.sock"), os.path.join(tmp, "fb.raw")
    proc = subprocess.Popen(
        ["qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72", "-m", "384M",
         "-display", "none", "-serial", "file:" + os.path.join(tmp, "serial"), "-monitor", "none",
         "-semihosting", "-qmp", f"unix:{sock},server=on,wait=off", "-kernel", kernel, *qemu_args],
        cwd=ROOT)
    try:
        time.sleep(seconds)
        s = socket.socket(socket.AF_UNIX)
        s.connect(sock)
        f = s.makefile("rw")
        f.readline()
        for cmd in ({"execute": "qmp_capabilities"},
                    {"execute": "pmemsave", "arguments": {"val": FB_BASE, "size": FB_WIDTH * FB_HEIGHT * 4,
                                                          "filename": dump}}):
            f.write(json.dumps(cmd) + "\n")
            f.flush()
            f.readline()
    finally:
        proc.kill()
        proc.wait()
    with open(os.path.join(tmp, "serial"), errors="replace") as log:
        serial = log.read()
    # 0x00RRGGBB little-endian: bytes B, G, R, X.
    return Image.frombytes("RGB", (FB_WIDTH, FB_HEIGHT), open(dump, "rb").read(), "raw", "BGRX"), serial


def check_framebuffer():
    """The phone display path: the shell scaled into a bootloader-style
    framebuffer must match what virtio-gpu shows, and a boot that stops
    must leave its reason on screen in red."""
    from PIL import Image, ImageChops  # noqa: PLC0415
    ok = True
    with tempfile.TemporaryDirectory() as tmp:
        ref = os.path.join(tmp, "ref.png")
        subprocess.run([sys.executable, "tools/qemu.py", "--seconds", "6", "--screenshot", ref],
                       cwd=ROOT, capture_output=True, check=True)
        reference = Image.open(ref).convert("RGB")
        fb, serial = read_framebuffer([], 8, tmp)
        w, h = reference.size
        scale = min(FB_WIDTH // w, FB_HEIGHT // h)
        x0, y0 = (FB_WIDTH - w * scale) // 2, (FB_HEIGHT - h * scale) // 2
        shown = fb.crop((x0, y0, x0 + w * scale, y0 + h * scale)).resize((w, h), Image.NEAREST)
        diff = ImageChops.difference(shown, reference).convert("L").point(lambda v: 255 if v else 0)
        changed = sum(diff.histogram()[255:]) / (w * h)
        # The home surface shows the time, so allow a few changed pixels.
        good = scale == 3 and changed < 0.01 and "display ready" in serial
        print(f"framebuffer-shell: {'ok' if good else 'FAILED'} (scale {scale}, {changed:.2%} pixels differ)")
        if not good:
            fb.save(os.path.join(ROOT, "kernel/target/framebuffer-shell.png"))
            print("  saved kernel/target/framebuffer-shell.png; serial log:\n    " + "\n    ".join(serial.splitlines()))
        ok &= good

        dtb = device_tree(["-m", "384M"], "", RESERVED % (0x47000000, 0x47000000), tmp)
        fb, serial = read_framebuffer(["-dtb", dtb], 4, tmp, kernel=FB_IMAGE)
        title = fb.crop((0, 0, FB_WIDTH, 30)).getcolors(FB_WIDTH * 30) or []
        red = any(c == (0xff, 0x60, 0x60) for _, c in title)
        good = red and "overlaps reserved" in serial and "gen: panic" in serial
        print(f"framebuffer-panic: {'ok' if good else 'FAILED'}")
        if not good:
            fb.save(os.path.join(ROOT, "kernel/target/framebuffer-panic.png"))
            print("  saved kernel/target/framebuffer-panic.png; serial log:\n    " + "\n    ".join(serial.splitlines()))
        ok &= good
    return ok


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
        subprocess.run(["cargo", "build", "--manifest-path", "kernel/Cargo.toml", "--features",
                        "simple-framebuffer", "--target-dir", FB_DIR], cwd=ROOT, check=True)
        subprocess.run([sys.executable, "tools/image.py", FB_KERNEL, FB_IMAGE], cwd=ROOT, check=True)
    results = [check(n, *c) for n, c in CONFIGS.items() if not args.only or n == args.only]
    results += [boot_with_tree(n, *c) for n, c in DEVICE_TREES.items() if not args.only or n == args.only]
    if not args.only or args.only == "framebuffer":
        results.append(check_framebuffer())
    sys.exit(0 if all(results) else 1)


if __name__ == "__main__":
    main()
