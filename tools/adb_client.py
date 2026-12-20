#!/usr/bin/env python3
"""A minimal adb client for gen's debug bridge over TCP, for machines
without Android's platform tools (CI). With `adb` installed, use it
instead: `adb connect HOST:PORT`, then `adb shell ...` (docs/debug-bridge.md).

Examples:
  tools/adb_client.py 127.0.0.1:5555 shell help
  tools/adb_client.py 127.0.0.1:5555 shell input tap 180 104
  tools/adb_client.py 127.0.0.1:5555 exec-out screencap -p > screen.png
"""

import shlex
import socket
import struct
import sys

CNXN, OPEN, OKAY, WRTE, CLSE = (struct.unpack("<I", c)[0] for c in (b"CNXN", b"OPEN", b"OKAY", b"WRTE", b"CLSE"))
VERSION = 0x01000001
MAX_DATA = 256 * 1024


class Device:
    def __init__(self, address, timeout=30):
        host, _, port = address.rpartition(":")
        self.sock = socket.create_connection((host, int(port)), timeout=timeout)
        self.send(CNXN, VERSION, MAX_DATA, b"host::\0")
        while True:
            cmd, _, _, data = self.recv()
            if cmd == CNXN:
                self.banner = data.decode(errors="replace").rstrip("\0")
                return

    def send(self, cmd, arg0, arg1, data=b""):
        header = struct.pack("<6I", cmd, arg0, arg1, len(data), sum(data) & 0xFFFFFFFF, cmd ^ 0xFFFFFFFF)
        self.sock.sendall(header + data)

    def _read(self, n):
        buf = bytearray()
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            if not chunk:
                raise ConnectionError("the device closed the connection")
            buf += chunk
        return bytes(buf)

    def recv(self):
        cmd, arg0, arg1, length, _, magic = struct.unpack("<6I", self._read(24))
        if magic != cmd ^ 0xFFFFFFFF:
            raise ConnectionError("bad packet from the device")
        return cmd, arg0, arg1, self._read(length)

    def run(self, service, first_only=False):
        """Open `service` (such as "shell:dmesg") and return all its output,
        or only its first piece."""
        local = 1
        self.send(OPEN, local, 0, service.encode() + b"\0")
        out = bytearray()
        while True:
            cmd, arg0, arg1, data = self.recv()
            if cmd == CNXN:
                # The device restarted (after `reboot`, say): the stream is gone.
                return bytes(out)
            if arg1 != local:
                continue
            if cmd == WRTE:
                out += data
                self.send(OKAY, local, arg0)
                if first_only:
                    return bytes(out)
            elif cmd == CLSE:
                if arg0:
                    self.send(CLSE, local, arg0)
                return bytes(out)

    def shell(self, *args):
        return self.run("shell:" + " ".join(shlex.quote(a) for a in args))

    def exec_out(self, *args):
        return self.run("exec:" + " ".join(shlex.quote(a) for a in args))

    def reboot(self, mode=""):
        """Restart the device; it answers once, then goes away."""
        return self.run("reboot:" + mode, first_only=True)

    def close(self):
        self.sock.close()


def main():
    if len(sys.argv) < 3 or sys.argv[2] not in ("shell", "exec-out"):
        sys.exit(__doc__)
    device = Device(sys.argv[1])
    run = device.shell if sys.argv[2] == "shell" else device.exec_out
    sys.stdout.buffer.write(run(*sys.argv[3:]))
    device.close()


if __name__ == "__main__":
    main()
