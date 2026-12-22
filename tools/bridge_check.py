#!/usr/bin/env python3
"""Check gen's debug bridge (docs/debug-bridge.md) end to end on QEMU.

Boots gen with the bridge on a TCP port and drives it as an agent would:
screenshots, taps, typed lines, the kernel log, memory reads, a restart.
Uses tools/adb_client.py, and the real `adb` too where it is installed.

  cargo build --manifest-path kernel/Cargo.toml
  tools/bridge_check.py
"""

import io
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

from PIL import Image

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import adb_client  # noqa: E402

FB_DIR = "kernel/target/simple-framebuffer"
FB_KERNEL = FB_DIR + "/aarch64-unknown-none/debug/gen-kernel"
KERNEL_BASE = 0x40080000
FAILED = []


def check(name, ok, detail=""):
    print(f"{name}: {'ok' if ok else 'FAILED'}" + (f" ({detail})" if detail else ""))
    if not ok:
        FAILED.append(name)


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def connect(port, deadline=30):
    end = time.time() + deadline
    while True:
        try:
            return adb_client.Device(f"127.0.0.1:{port}", timeout=20)
        except OSError:
            if time.time() > end:
                raise
            time.sleep(0.5)


def png(data):
    return Image.open(io.BytesIO(data)).convert("RGB")


def raw(data):
    w, h, fmt, _ = struct.unpack("<4I", data[:16])
    assert fmt == 1, fmt
    return Image.frombytes("RGBA", (w, h), data[16:]).convert("RGB")


def wait_for(device, text, seconds=20):
    end = time.time() + seconds
    while time.time() < end:
        if text in device.shell("dmesg").decode(errors="replace"):
            return True
        time.sleep(0.5)
    return False


def virtio_gpu():
    """QEMU with virtio-gpu and the fake model: the full loop."""
    port = free_port()
    proc = subprocess.Popen([sys.executable, "tools/qemu.py", "--model", "fake", "--bridge", str(port),
                             "--seconds", "600"], cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        d = connect(port)
        check("banner", "ro.product.name=gen" in d.banner, d.banner)
        check("wm size", d.shell("wm", "size").strip() == b"Physical size: 360x720")
        wait_for(d, "gen: nothing is installed")
        home_png, home_raw = png(d.exec_out("screencap", "-p")), raw(d.exec_out("screencap"))
        check("screencap -p", home_png.size == (360, 720) and len(home_png.getcolors(1 << 16) or []) > 2)
        check("screencap raw = png", home_png.tobytes() == home_raw.tobytes())
        if shutil.which("adb"):
            # QEMU's TCP port takes one host at a time.
            d.close()
            serial = f"127.0.0.1:{port}"
            subprocess.run(["adb", "connect", serial], capture_output=True, check=True)
            real = subprocess.run(["adb", "-s", serial, "exec-out", "screencap", "-p"],
                                  capture_output=True, check=True).stdout
            subprocess.run(["adb", "disconnect", serial], capture_output=True)
            check("real adb screencap", png(real).tobytes() == home_png.tobytes())
            d = connect(port)
        else:
            print("real adb screencap: skipped (adb not installed)")

        out = d.shell("input", "tap", "180", "104").decode()
        check("input tap", "gen surface 180,104" in out, out.strip())
        check("tap reaches the model", wait_for(d, "model calls clock#now"))
        time.sleep(1)
        check("screen changed", png(d.exec_out("screencap", "-p")).tobytes() != home_png.tobytes())
        d.shell("input", "text", "買い物リストを作って")
        check("input text", wait_for(d, "買い物リストを作って"))

        words = d.shell("peek", hex(KERNEL_BASE), "4").decode().split()
        dump = d.exec_out("memdump", hex(KERNEL_BASE), "16")
        check("peek = memdump", len(dump) == 16 and words[1:] == [f"{v:08x}" for v in struct.unpack("<4I", dump)],
              " ".join(words))
        big = d.exec_out("memdump", hex(KERNEL_BASE), str(1 << 20))
        check("memdump 1 MiB", len(big) == 1 << 20 and big[:16] == dump)
        check("unmapped refused", b"not all mapped" in d.shell("memdump", "0x7fff0000", "16"))
        check("net speed takes https only", b"measuring" not in d.shell("net", "speed", "http://example.com/"))
        d.shell("net", "speed", "https://example.com/")
        check("net speed needs the user's permission", wait_for(d, "speed: the user has not allowed https://example.com"))
        check("unknown command", b"not a gen command" in d.shell("frobnicate"))

        check("reboot answers", d.reboot() == b"restarting\n")
        d.close()
        time.sleep(2)
        d = connect(port)
        check("reboot", wait_for(d, "gen: nothing is installed") and
              "model calls clock#now" not in d.shell("dmesg").decode(errors="replace"))
        d.close()
    finally:
        proc.kill()
        proc.wait()


def model_over_bridge():
    """No model console: the Generator reaches the model through the
    bridge's model stream, as on the phone. Needs the real adb (forward)."""
    if not shutil.which("adb"):
        print("model over bridge: skipped (adb not installed)")
        return
    port, fwd = free_port(), free_port()
    serial = f"127.0.0.1:{port}"
    qemu = subprocess.Popen([sys.executable, "tools/qemu.py", "--bridge", str(port), "--seconds", "600"],
                            cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    bridge = None
    try:
        d = connect(port)
        wait_for(d, "gen: nothing is installed")
        home = png(d.exec_out("screencap", "-p"))
        d.shell("input", "tap", "180", "104")
        check("no model yet", wait_for(d, "no model connected"))
        time.sleep(0.5)
        home_banner = png(d.exec_out("screencap", "-p"))
        check("no model banner", home_banner.getpixel((5, 715)) != home.getpixel((5, 715)))
        d.close()
        adb = lambda *a: subprocess.run(["adb", "-s", serial, *a], capture_output=True, check=True).stdout  # noqa: E731
        subprocess.run(["adb", "connect", serial], capture_output=True, check=True)
        adb("forward", f"tcp:{fwd}", "localabstract:gen-model")
        bridge = subprocess.Popen([sys.executable, "tools/model_bridge.py", f"tcp:127.0.0.1:{fwd}", "fake"],
                                  cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(2)
        adb("shell", "input", "tap", "180", "104")  # What time is it?
        end, log = time.time() + 30, ""
        while time.time() < end and "model calls clock#now" not in log:
            time.sleep(1)
            log = adb("shell", "dmesg").decode(errors="replace")
        time.sleep(1)
        shot = png(adb("exec-out", "screencap", "-p"))
        check("model over bridge", "model calls clock#now" in log and shot.tobytes() not in (home.tobytes(), home_banner.tobytes()))
        adb("forward", "--remove-all")
        subprocess.run(["adb", "disconnect", serial], capture_output=True)
    finally:
        if bridge:
            bridge.kill()
        qemu.kill()
        qemu.wait()


def framebuffer():
    """The phone's display path: no virtio-gpu, gen scales its surface
    into a 1080 x 2280 panel. Screenshots are the panel; taps are panel
    pixels."""
    subprocess.run(["cargo", "build", "--manifest-path", "kernel/Cargo.toml", "--features", "simple-framebuffer",
                    "--target-dir", FB_DIR], cwd=ROOT, check=True, capture_output=True)
    port = free_port()
    with tempfile.TemporaryDirectory() as tmp:
        proc = subprocess.Popen(
            ["qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72", "-m", "384M", "-display", "none",
             "-serial", "file:" + os.path.join(tmp, "serial"), "-monitor", "none", "-semihosting",
             "-global", "virtio-mmio.force-legacy=false", "-kernel", FB_KERNEL,
             "-device", "virtio-serial-device,id=bridgebus,max_ports=1",
             "-chardev", f"socket,id=bridge,host=127.0.0.1,port={port},server=on,wait=off",
             "-device", "virtconsole,chardev=bridge,bus=bridgebus.0"], cwd=ROOT)
        try:
            d = connect(port)
            check("panel wm size", d.shell("wm", "size").strip() == b"Physical size: 1080x2280")
            wait_for(d, "gen: nothing is installed")
            shot = png(d.exec_out("screencap", "-p"))
            # The surface is drawn 3x, 60 rows down: its background is light.
            check("panel screencap", shot.size == (1080, 2280) and shot.getpixel((540, 1000)) != (0, 0, 0)
                  and shot.getpixel((540, 10)) == (0, 0, 0))
            out = d.shell("input", "tap", str(180 * 3 + 1), str(104 * 3 + 60 + 1)).decode()
            check("panel tap", "gen surface 180,104" in out, out.strip())
            check("panel tap acted", wait_for(d, "no model connected"))
            check("panel tap outside", b"outside" in d.shell("input", "tap", "540", "5"))
            d.close()
        finally:
            proc.kill()
            proc.wait()


def main():
    subprocess.run(["cargo", "build", "--manifest-path", "kernel/Cargo.toml"], cwd=ROOT, check=True, capture_output=True)
    virtio_gpu()
    model_over_bridge()
    framebuffer()
    if FAILED:
        sys.exit(f"{len(FAILED)} failed: {', '.join(FAILED)}")
    print("all ok")


if __name__ == "__main__":
    main()
