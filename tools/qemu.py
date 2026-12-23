#!/usr/bin/env python3
"""Run the gen kernel in QEMU and drive it from the host.

Examples:
  tools/qemu.py                                  # run, serial on stdout
  tools/qemu.py --seconds 4 --screenshot out.png # run 4 s, save the screen
  tools/qemu.py --tap 180,400 --screenshot a.png # tap at (x, y) in pixels
  tools/qemu.py --model fake --type "買い物リストを作って" --screenshot s.png
  tools/qemu.py --model anthropic --interactive   # type intents yourself
  tools/qemu.py --model fake --disk tmp/gen.img   # keep the Store across runs
  tools/qemu.py --model manual --control tmp/ctl  # you are the model; drive
                                                  # QEMU by appending to tmp/ctl
  tools/qemu.py --gic 3                          # with a GICv3, like a phone SoC
  tools/qemu.py --guest guest.bundle --seconds 30 # boot a guest under gen's
                                                  # hypervisor (docs/hypervisor.md)
  tools/qemu.py --model fake --provider stub      # with the stub external
                                                  # provider (docs/providers.md)
  tools/qemu.py --model fake --provider /tmp/p.sock  # with a provider that
                                                  # listens on that socket
  tools/qemu.py --model fake --registry ../gen-registry  # offer Functions
                                                  # from a registry (docs/registry.md)
  tools/qemu.py --model fake --network user       # with a network card
                                                  # (docs/network.md)
  tools/qemu.py --bridge 5555 --interactive       # with the debug bridge:
                                                  # adb connect 127.0.0.1:5555
                                                  # (docs/debug-bridge.md)

Control file commands, one per line, run as they are appended:
  type TEXT | tap X,Y | screenshot PATH | sleep SECONDS | quit

The kernel never exits on its own; this script stops QEMU when done.
"""

import argparse
import atexit
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

import model_bridge  # noqa: E402
import camera_stub  # noqa: E402
import provider_stub  # noqa: E402

WIDTH, HEIGHT = 360, 720
DISK_SIZE = 4 * 1024 * 1024
KERNEL = "kernel/target/aarch64-unknown-none/debug/gen-kernel"


def qmp_connect(path, deadline):
    while True:
        try:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.connect(path)
            break
        except OSError:
            if time.time() > deadline:
                raise
            time.sleep(0.05)
    f = s.makefile("rw")
    json.loads(f.readline())  # greeting
    qmp(f, "qmp_capabilities")
    return s, f


def qmp(f, command, **arguments):
    msg = {"execute": command}
    if arguments:
        msg["arguments"] = arguments
    f.write(json.dumps(msg) + "\n")
    f.flush()
    while True:
        reply = json.loads(f.readline())
        if "return" in reply or "error" in reply:
            return reply


def tap(f, x, y):
    # virtio-tablet takes absolute positions scaled to 0..0x7fff.
    ax, ay = round(x * 0x7FFF / (WIDTH - 1)), round(y * 0x7FFF / (HEIGHT - 1))
    move = [
        {"type": "abs", "data": {"axis": "x", "value": ax}},
        {"type": "abs", "data": {"axis": "y", "value": ay}},
    ]
    qmp(f, "input-send-event", events=move)
    for down in (True, False):
        qmp(f, "input-send-event",
            events=[{"type": "btn", "data": {"down": down, "button": "left"}}])
        time.sleep(0.1)


def screenshot(f, path):
    fmt = "ppm" if path.endswith(".ppm") else "png"
    reply = qmp(f, "screendump", filename=os.path.abspath(path), format=fmt)
    if "error" in reply:
        print(reply["error"], file=sys.stderr)


def model_loaders(path, tmp, at=0x80000000, piece=1 << 30):
    """QEMU arguments that put a file into RAM at `at`. QEMU's loader reads
    a file in one go, which stops at 2 GiB, so a larger one goes in pieces."""
    if os.path.getsize(path) < 2 << 30:
        return ["-device", f"loader,file={path},addr={at:#x},force-raw=on"]
    args = []
    with open(path, "rb") as f:
        while chunk := f.read(piece):
            name = os.path.join(tmp, f"model{len(args)}")
            with open(name, "wb") as out:
                out.write(chunk)
            args += ["-device", f"loader,file={name},addr={at + len(args) // 2 * piece:#x},force-raw=on"]
    atexit.register(shutil.rmtree, tmp, ignore_errors=True)
    return args


def follow(f, serial_in, path):
    """Run commands appended to `path` until one says quit."""
    open(path, "a").close()
    with open(path, encoding="utf-8") as commands:
        while True:
            start = commands.tell()
            line = commands.readline()
            if not line.endswith("\n"):
                time.sleep(0.2)
                commands.seek(start)  # wait for the rest of the line
                continue
            verb, _, rest = line.strip().partition(" ")
            print(f"\n[control] {line.strip()}", file=sys.stderr, flush=True)
            if verb == "quit":
                return
            if verb == "type":
                serial_in.write(rest + "\r")
                serial_in.flush()
            elif verb == "tap":
                tap(f, *(int(v) for v in rest.split(",")))
            elif verb == "screenshot":
                screenshot(f, rest)
            elif verb == "sleep":
                time.sleep(float(rest))
            elif verb:
                print(f"[control] unknown command {verb}", file=sys.stderr)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seconds", type=float, default=3.0)
    ap.add_argument("--wait", type=float, default=1.5,
                    help="seconds to wait after each typed line or tap")
    ap.add_argument("--screenshot")
    ap.add_argument("--tap", action="append", default=[],
                    help="x,y in screen pixels; repeatable")
    ap.add_argument("--type", action="append", default=[],
                    help="a line to type on the serial console; repeatable")
    ap.add_argument("--model", choices=["fake", "anthropic", "manual"],
                    help="model backend behind the host bridge")
    ap.add_argument("--local-model", metavar="FILE",
                    help="a GGUF file for gen to run itself (docs/llm.md); implies --el2, 3 GiB more RAM and 5 cores")
    ap.add_argument("--model-disk", metavar="FILE",
                    help="the same model on a disk (tools/model_image.py), read and checked as on the phone")
    ap.add_argument("--interactive", action="store_true",
                    help="keep running until QEMU exits; type on stdin")
    ap.add_argument("--kernel", default=KERNEL)
    ap.add_argument("--manual-dir", default="tmp/manual",
                    help="where --model manual writes requests and reads responses")
    ap.add_argument("--control",
                    help="file of commands to follow until 'quit' (see above)")
    ap.add_argument("--disk",
                    help="raw disk image for the Store (created if missing)")
    ap.add_argument("--gic", choices=["2", "3"], default="2",
                    help="interrupt controller version (QEMU virt gic-version)")
    ap.add_argument("--el2", action="store_true",
                    help="start the kernel at EL2, as a phone's bootloader does on pKVM devices")
    ap.add_argument("--guest",
                    help="a guest bundle for gen's hypervisor (implies --el2; built in gen-AppFunctions)")
    ap.add_argument("--guest-initrd", metavar="BUNDLE",
                    help="pass a guest bundle as the initial RAM disk, as a phone's bootloader does (implies --el2)")
    ap.add_argument("--args", metavar="WORDS",
                    help="gen's boot arguments (/chosen bootargs), e.g. 'gen.guest_disk=super'; boots as an Image")
    ap.add_argument("--smp", type=int, default=1, metavar="N",
                    help="cores (more than one boots gen as an Image, for the device tree's /cpus)")
    ap.add_argument("--guest-gib", type=int, default=0, metavar="N",
                    help="give the guest N GiB more RAM (1-4; QEMU gets 1 GiB + N GiB)")
    ap.add_argument("--guest-disk", metavar="FILE",
                    help="a raw disk for the guest (gen passes it through as virtio-blk)")
    ap.add_argument("--provider",
                    help="external provider: 'stub', or the Unix socket a provider listens on")
    ap.add_argument("--camera", metavar="SOCKET",
                    help="a frame source for camera#capture (docs/camera.md): 'stub' for "
                         "tools/camera_stub.py's test card, or the Unix socket a gen-camera "
                         "source listens on")
    ap.add_argument("--mic", metavar="SOCKET",
                    help="a sound source for talking to gen (docs/voice.md): the Unix socket a "
                         "gen-mic source listens on")
    ap.add_argument("--registry", metavar="DIR|URL",
                    help="offer Functions from this registry on a function fault (docs/registry.md)")
    ap.add_argument("--network", choices=["user"],
                    help="give gen a network card, through this computer's connection (docs/network.md)")
    ap.add_argument("--bridge", type=int, metavar="PORT",
                    help="serve gen's debug bridge (adb) on 127.0.0.1:PORT")
    args = ap.parse_args()
    if args.guest or args.guest_initrd:
        args.el2 = True
    if args.local_model or args.model_disk:
        if args.guest:
            ap.error("--local-model uses the RAM a guest would have")
        args.guest_gib = args.guest_gib or 3
        args.smp = max(args.smp, 5)
    if args.registry:
        if not args.model:
            ap.error("--registry needs --model: registries are reached through the model bridge")
        model_bridge.REGISTRY = args.registry
    if args.provider and not args.model:
        ap.error("--provider needs --model: the provider link is the second console")

    # gen's GiB (kernel and the first 256 MiB of guest RAM), then whole GiBs
    # for the guest (kernel/src/isolation.rs: GUEST_HIGH_START).
    if args.guest_gib:
        args.el2 = True
        memory = f"{1 + args.guest_gib}G"
    else:
        memory = "384M" if args.el2 else "128M"
    if args.guest_gib or args.guest_initrd or args.args or args.smp > 1:
        # gen learns how much RAM there is, and where the initrd is, from
        # the device tree, which QEMU passes to an Image, not to an ELF.
        with open(args.kernel, "rb") as f:
            kernel = f.read()
        if kernel[:4] == b"\x7fELF":
            from image import raw_image  # noqa: PLC0415
            args.kernel = os.path.join(tempfile.mkdtemp(), "Image")
            with open(args.kernel, "wb") as f:
                f.write(raw_image(kernel))
    bundle_at = 0x80000000 if args.guest_gib else 0x54000000
    tmp = tempfile.mkdtemp()
    sock = os.path.join(tmp, "qmp.sock")
    model_sock = os.path.join(tmp, "model.sock")
    if args.model:
        complete = model_bridge.backend(args.model, directory=args.manual_dir)
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(model_sock)
        srv.listen(1)

        def accept():
            conn, _ = srv.accept()
            model_bridge.serve(conn, complete)

        threading.Thread(target=accept, daemon=True).start()
    cmd = [
        "qemu-system-aarch64",
        "-machine", f"virt,gic-version={args.gic}" + (",virtualization=on" if args.el2 else ""),
        # At EL2 gen also keeps guest RAM past its own (docs/hypervisor.md).
        "-cpu", "cortex-a710" if args.local_model or args.model_disk else "cortex-a72", "-m", memory, "-smp", str(args.smp), "-semihosting", "-display", "none",
        "-serial", "stdio" if args.interactive else "pipe:" + os.path.join(tmp, "serial"),
        "-monitor", "none",
        "-global", "virtio-mmio.force-legacy=false",
        "-device", f"virtio-gpu-device,xres={WIDTH},yres={HEIGHT}",
        "-device", "virtio-tablet-device",
        # gen looks for a guest bundle 192 MiB into guest RAM, or at the
        # start of high guest RAM (kernel/src/guest.rs: BUNDLE_IPA at
        # physical 0x5400_0000, BUNDLE_HIGH_IPA at 0x8000_0000).
        *(["-device", f"loader,file={args.guest},addr={bundle_at:#x},force-raw=on"] if args.guest else []),
        # gen's own model, where high guest RAM starts (local_model.rs).
        *(model_loaders(args.local_model, tmp) if args.local_model else []),
        *(["-drive", f"if=none,id=modeldisk,format=raw,readonly=on,file={args.model_disk}",
           "-device", "virtio-blk-device,drive=modeldisk,serial=gen-model"] if args.model_disk else []),
        # The guest's disk: gen tells it from the Store's by this id
        # (kernel/src/blk.rs: GUEST_DISK_ID).
        *(["-drive", f"if=none,id=guestdisk,format=raw,file={args.guest_disk}",
           "-device", "virtio-blk-device,drive=guestdisk,serial=gen-guest"] if args.guest_disk else []),
        "-qmp", f"unix:{sock},server=on,wait=off",
        "-kernel", args.kernel,
        *(["-initrd", args.guest_initrd] if args.guest_initrd else []),
        *(["-append", args.args] if args.args else []),
    ]
    if args.model:
        cmd += [
            "-device", "virtio-serial-device,id=modelbus",
            "-chardev", f"socket,id=model,path={model_sock}",
            "-device", "virtconsole,chardev=model,bus=modelbus.0",
        ]
    if args.provider:
        provider_sock = args.provider
        if args.provider == "stub":
            provider_sock = os.path.join(tmp, "provider.sock")
            provider_stub.listen(provider_sock)
        # The second console; bus= keeps it off the model's device.
        cmd += [
            "-device", "virtio-serial-device,id=providerbus",
            "-chardev", f"socket,id=provider,path={provider_sock}",
            "-device", "virtconsole,chardev=provider,bus=providerbus.0",
        ]
    if args.camera:
        camera_sock = args.camera
        if args.camera == "stub":
            camera_sock = os.path.join(tmp, "camera.sock")
            camera_stub.listen(camera_sock)
        # A bus with exactly two ports marks the camera's console
        # (kernel/src/console.rs).
        cmd += [
            "-device", "virtio-serial-device,id=camerabus,max_ports=2",
            "-chardev", f"socket,id=camera,path={camera_sock}",
            "-device", "virtconsole,chardev=camera,bus=camerabus.0",
        ]
    if args.mic:
        # A bus with exactly three ports marks the microphone's console.
        cmd += [
            "-device", "virtio-serial-device,id=micbus,max_ports=3",
            "-chardev", f"socket,id=mic,path={args.mic}",
            "-device", "virtconsole,chardev=mic,bus=micbus.0",
        ]
    if args.network:
        cmd += [
            "-netdev", "user,id=net", "-device", "virtio-net-device,netdev=net",
        ]
    if args.network or args.bridge:  # the bridge carries a network too
        cmd += ["-device", "virtio-rng-device"]  # keys need randomness
    if args.bridge:
        # A bus with exactly one port marks the debug bridge's console
        # (kernel/src/console.rs). adb connects to the TCP port.
        cmd += [
            "-device", "virtio-serial-device,id=bridgebus,max_ports=1",
            "-chardev", f"socket,id=bridge,host=127.0.0.1,port={args.bridge},server=on,wait=off",
            "-device", "virtconsole,chardev=bridge,bus=bridgebus.0",
        ]
    if args.disk:
        if not os.path.exists(args.disk):
            os.makedirs(os.path.dirname(args.disk) or ".", exist_ok=True)
            with open(args.disk, "wb") as d:
                d.truncate(DISK_SIZE)
        cmd += [
            "-drive", f"file={args.disk},if=none,format=raw,id=store",
            "-device", "virtio-blk-device,drive=store",
        ]
    serial_in = None
    if not args.interactive:
        # A pipe pair for the serial port: we write typed lines, print output.
        base = os.path.join(tmp, "serial")
        os.mkfifo(base + ".in")
        os.mkfifo(base + ".out")
    proc = subprocess.Popen(cmd)
    if args.interactive:
        proc.wait()
        return
    serial_in = open(base + ".in", "w", encoding="utf-8")
    serial_out = open(base + ".out", "rb", buffering=0)

    def pump():
        while chunk := serial_out.read(1):
            sys.stdout.buffer.write(chunk)
            sys.stdout.flush()

    threading.Thread(target=pump, daemon=True).start()
    _, f = qmp_connect(sock, time.time() + 10)
    time.sleep(args.seconds)
    for line in args.type:
        serial_in.write(line + "\r")
        serial_in.flush()
        time.sleep(args.wait)
    for t in args.tap:
        x, y = (int(v) for v in t.split(","))
        tap(f, x, y)
        time.sleep(args.wait)
    if args.screenshot:
        screenshot(f, args.screenshot)
    if args.control:
        follow(f, serial_in, args.control)
    qmp(f, "quit")
    proc.wait(timeout=10)


if __name__ == "__main__":
    main()
