#!/usr/bin/env python3
"""Check gen's Wi-Fi screen (docs/wifi.md) on QEMU, as a user would use it.

Builds a kernel with a radio that only pretends (the `test-wifi` feature),
opens the screen from home, types a wrong and then the right password on
gen's keyboard, and checks that gen joins. Then it looks for the password:
in the log, in what the model was sent, and in all of the machine's memory.

  tools/wifi_check.py                      # build, then check
  tools/wifi_check.py --screenshots DIR    # also save the screens

Needs QEMU.
"""

import argparse
import contextlib
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time

import model_bridge
import qemu

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.path.join(ROOT, "kernel", "target", "test-wifi")
KERNEL = os.path.join(TARGET, "aarch64-unknown-none", "debug", "gen-kernel")
WIDTH, HEIGHT = qemu.WIDTH, qemu.HEIGHT
PASSWORD = "Pass-word 9~"
NETWORK_ROW = (120, 76 + 26)  # the strongest network is the first
BACK = (90, HEIGHT - 42)

# The keys (kernel/src/keyboard.rs, which verify/ tests on its own).
LAYERS = {
    "letters": ("qwertyuiop", "asdfghjkl", "zxcvbnm"),
    "capitals": ("QWERTYUIOP", "ASDFGHJKL", "ZXCVBNM"),
    "digits": ("1234567890", "-/:;()$&@\"", ".,?!'"),
    "signs": ("[]{}#%^*+=", "_\\|~<>`", ".,?!'"),
}
TOP = HEIGHT - 5 * 48


def row(n):
    return TOP + 48 * n + 24


SHIFT, OTHER, JOIN, SHOW = (20, row(3)), (40, row(4)), (WIDTH - 40, row(4)), (WIDTH * 3 // 4, row(0))
SPACE, DELETE = (WIDTH // 2, row(4)), (WIDTH - 20, row(3))


def taps(text):
    """Where to tap to type `text`, starting from the letters."""
    layer = "letters"
    for c in text:
        if c == " ":
            yield SPACE
            continue
        want = next(name for name, rows in LAYERS.items() if any(c in r for r in rows))
        letters = {"letters", "capitals"}
        if (layer in letters) != (want in letters):
            yield OTHER
            layer = "letters" if want in letters else "digits"
        if layer != want:
            yield SHIFT
            layer = want
        i = next(i for i, r in enumerate(LAYERS[layer]) if c in r)
        keys, side = LAYERS[layer][i], WIDTH * 3 // 20 if i == 2 else 0
        width = (WIDTH - 2 * side) / len(keys)
        yield int(side + width * (keys.index(c) + 0.5)), row(1 + i)
        if layer == "capitals":
            layer = "letters"
    if layer not in ("letters", "capitals"):
        yield OTHER  # back to the letters, for the next text


class Machine:
    def __init__(self, kernel=KERNEL, devices=()):
        self.tmp = tempfile.mkdtemp()
        path = lambda name: os.path.join(self.tmp, name)  # noqa: E731
        self.model_heard = []
        fake = model_bridge.backend("fake")

        def listen(*request):
            self.model_heard.append(json.dumps(request, ensure_ascii=False))
            return fake(*request)

        server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        server.bind(path("model.sock"))
        server.listen(1)
        threading.Thread(target=lambda: model_bridge.serve(server.accept()[0], listen), daemon=True).start()
        self.log_path = path("serial.log")
        self.process = subprocess.Popen([
            "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72", "-m", "128M", "-semihosting",
            "-display", "none", "-monitor", "none", "-serial", "chardev:serial",
            "-chardev", f"socket,id=serial,path={path('serial.sock')},server=on,wait=off,logfile={self.log_path}",
            "-global", "virtio-mmio.force-legacy=false",
            "-device", f"virtio-gpu-device,xres={WIDTH},yres={HEIGHT}", "-device", "virtio-tablet-device",
            "-device", "virtio-serial-device", "-chardev", f"socket,id=model,path={path('model.sock')}",
            "-device", "virtconsole,chardev=model",
            "-qmp", f"unix:{path('qmp.sock')},server=on,wait=off", "-kernel", kernel, *devices,
        ])
        self.keep, self.qmp = qemu.qmp_connect(path("qmp.sock"), time.time() + 10)

        self.serial = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.serial.connect(path("serial.sock"))
        threading.Thread(target=self.drain, daemon=True).start()

    def drain(self):
        with contextlib.suppress(OSError):
            while self.serial.recv(65536):
                pass

    def type(self, text):
        self.serial.sendall(text.encode())

    def log(self):
        with open(self.log_path, errors="replace") as f:
            return f.read()

    def wait(self, text, times=1, seconds=60):
        end = time.time() + seconds
        while self.log().count(text) < times:
            if time.time() > end:
                sys.exit(f"wifi check: {text!r} did not come up\n{self.log()[-3000:]}")
            time.sleep(0.1)

    def tap(self, at):
        qemu.tap(self.qmp, *at)
        time.sleep(0.35)  # gen looks for taps at 10 Hz

    def memory(self):
        file = os.path.join(self.tmp, "memory")
        qemu.qmp(self.qmp, "pmemsave", val=0x4000_0000, size=128 << 20, filename=file)
        with open(file, "rb") as f:
            return f.read()

    def stop(self):
        with contextlib.suppress(OSError, ValueError):
            qemu.qmp(self.qmp, "quit")
        self.process.wait(timeout=10)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--no-build", action="store_true")
    ap.add_argument("--screenshots", metavar="DIR")
    ap.add_argument("--home", metavar="X,Y", default="180,254", help="where home's Wi-Fi button is")
    args = ap.parse_args()
    if not args.no_build:
        subprocess.run(["cargo", "build", "--features", "test-wifi", "--target-dir", TARGET],
                       cwd=os.path.join(ROOT, "kernel"), check=True)
    failures = []

    def check(what, ok):
        print(f"  {'ok  ' if ok else 'FAIL'} {what}")
        if not ok:
            failures.append(what)

    m = Machine()

    def picture(name):
        if args.screenshots:
            os.makedirs(args.screenshots, exist_ok=True)
            qemu.screenshot(m.qmp, os.path.join(args.screenshots, f"wifi-{name}.png"))

    try:
        m.wait("touch ready")
        time.sleep(2)
        picture("home")
        m.tap(tuple(int(v) for v in args.home.split(",")))
        m.wait("networks in reach")
        time.sleep(0.5)
        picture("networks")
        m.tap(NETWORK_ROW)
        for at in taps("wrong-word"):
            m.tap(at)
        m.tap(JOIN)
        m.wait("could not join")
        time.sleep(0.5)
        picture("refused")
        check("a wrong password is refused", "joined a network" not in m.log())
        m.tap(BACK)
        m.wait("networks in reach", times=2)
        time.sleep(0.5)
        m.tap(NETWORK_ROW)
        for at in taps(PASSWORD):
            m.tap(at)
        picture("password")
        m.tap(SHOW)
        picture("password-shown")
        # While it is on screen it must be in memory: this shows that the
        # search below would find it.
        check("the search finds a password that is there", PASSWORD.encode() in m.memory())
        m.tap(JOIN)
        m.wait("joined a network")
        time.sleep(0.5)
        picture("joined")
        check("the right password joins", True)
        m.tap(BACK)
        check("the password is nowhere in memory afterwards", PASSWORD.encode() not in m.memory())
        m.tap((180, 104))  # home: the first suggestion, so that the model hears something
        end = time.time() + 20
        while not m.model_heard and time.time() < end:
            time.sleep(0.1)
        time.sleep(1)
        heard = "\n".join(m.model_heard)
        check("the model was asked something afterwards", bool(heard))
        check("the model heard neither password nor network", PASSWORD not in heard and '"home"' not in heard and "wrong-word" not in heard)
        log = m.log()
        check("the log has neither password nor network", PASSWORD not in log and "evil" not in log and "wrong-word" not in log)
    finally:
        m.stop()
    if failures:
        sys.exit(f"wifi check: {len(failures)} failed\n{m.log()[-3000:]}")
    print("wifi check: all passed")


if __name__ == "__main__":
    main()
