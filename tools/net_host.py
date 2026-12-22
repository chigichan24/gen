#!/usr/bin/env python3
"""Pass gen's network traffic on through this computer.

A phone whose own radio gen cannot drive yet still has a cable. gen sends
its Ethernet frames over the debug bridge, and this program is the router
at the other end: it hands out an address and connects gen's TCP
connections to where they want to go.

  adb forward tcp:7003 localabstract:gen-net
  tools/net_host.py tcp:127.0.0.1:7003

It is a wire, not a party: what passes through is the TLS that gen and the
server speak (docs/network.md), so this program learns addresses and
amounts, never contents, and could not change them unnoticed.

  tools/net_host.py --listen unix:PATH   # for QEMU's `-netdev stream`

Each frame on the link follows its length (4 bytes, big endian). Only
DHCP, ARP and TCP exist here. Addresses on this computer and its local
network are out of reach unless --allow-local.
"""

import argparse
import asyncio
import ipaddress
import random
import struct
import sys

MAC = bytes.fromhex("020000000002")
ROUTER, DEVICE = bytes([10, 0, 2, 2]), bytes([10, 0, 2, 15])
MSS = 1460
FIN, SYN, RST, PSH, ACK = 1, 2, 4, 8, 16
RESEND_AFTER = 1.0
LIMIT = 256 * 1024  # bytes held for gen before the server has to wait


def checksum(data):
    if len(data) % 2:
        data += b"\0"
    total = sum(struct.unpack(f">{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def ipv4(source, destination, protocol, payload):
    head = struct.pack(">BBHHHBBH4s4s", 0x45, 0, 20 + len(payload), 0, 0x4000, 64, protocol, 0, source, destination)
    return head[:10] + struct.pack(">H", checksum(head)) + head[12:] + payload


class Connection:
    """One TCP connection of gen's, ended here and continued by a socket."""

    def __init__(self, router, key, seq, window):
        self.router, self.key = router, key  # key: gen's port, server address, server port
        self.next_in = seq + 1 & 0xFFFFFFFF   # what gen will send next
        self.base = random.getrandbits(32)    # first byte gen has not confirmed
        self.sent = 0                         # bytes after `base` on their way
        self.window = window
        self.out = bytearray()                # after `base`: sent, then waiting
        self.ending = self.ended = False      # the server closed; gen was told
        self.room, self.moved = asyncio.Event(), 0.0
        self.writer = None
        self.task = asyncio.create_task(self.run())

    def segment(self, flags, data=b"", at=0, options=b""):
        port, server, server_port = self.key
        head = struct.pack(">HHIIBBHHH", server_port, port, self.base + at & 0xFFFFFFFF, self.next_in,
                           (20 + len(options)) << 2, flags, 0xFFFF, 0, 0) + options
        pseudo = server + DEVICE + struct.pack(">BBH", 0, 6, len(head) + len(data))
        head = head[:16] + struct.pack(">H", checksum(pseudo + head + data)) + head[18:]
        self.router.send_ip(server, 6, head + data)

    async def run(self):
        _, server, port = self.key
        try:
            if not self.router.may_reach(server):
                raise OSError("out of reach")
            host = "127.0.0.1" if self.router.local and server == ROUTER else str(ipaddress.ip_address(server))
            reader, self.writer = await asyncio.wait_for(asyncio.open_connection(host, port), 10)
            self.segment(SYN | ACK, options=struct.pack(">BBH", 2, 4, MSS))
            self.base = self.base + 1 & 0xFFFFFFFF
            while data := await reader.read(65536):
                self.out += data
                self.flush()
                while len(self.out) > LIMIT:
                    self.room.clear()
                    await self.room.wait()
            self.ending = True
            self.flush()
        except (OSError, asyncio.TimeoutError) as e:
            print(f"net_host: {ipaddress.ip_address(server)}:{port}: {e or 'no answer'}", file=sys.stderr)
            self.segment(RST | ACK)
            self.drop()

    def flush(self):
        """Send what the window lets through."""
        while self.sent < len(self.out) and self.sent < self.window:
            n = min(MSS, len(self.out) - self.sent, self.window - self.sent)
            self.segment(ACK | PSH, bytes(self.out[self.sent:self.sent + n]), self.sent)
            self.sent += n
            self.moved = asyncio.get_running_loop().time()
        if self.ending and not self.ended and self.sent == len(self.out):
            self.segment(FIN | ACK, at=self.sent)
            self.ended = True

    def received(self, seq, ack, flags, window, data):
        if flags & RST:
            return self.drop()
        self.window = window
        confirmed = ack - self.base & 0xFFFFFFFF
        if flags & ACK and 0 < confirmed <= self.sent + self.ended:
            confirmed_data = min(confirmed, len(self.out))
            del self.out[:confirmed_data]
            self.base = self.base + confirmed & 0xFFFFFFFF
            self.sent = max(0, self.sent - confirmed_data)
            self.moved = asyncio.get_running_loop().time()
            if len(self.out) <= LIMIT:
                self.room.set()
        if data and self.writer:
            fresh = self.next_in - seq & 0xFFFFFFFF
            if fresh < len(data):  # else all of it is old
                self.writer.write(data[fresh:])
                self.next_in = self.next_in + len(data) - fresh & 0xFFFFFFFF
            self.segment(ACK, at=self.sent + self.ended)
        if flags & FIN and self.writer and seq + len(data) & 0xFFFFFFFF == self.next_in:
            self.next_in = self.next_in + 1 & 0xFFFFFFFF
            self.segment(ACK, at=self.sent + self.ended)
            if self.writer.can_write_eof():
                self.writer.write_eof()
        self.flush()

    def tick(self, now):
        if self.sent and now - self.moved > RESEND_AFTER:
            self.sent = 0
            self.flush()

    def drop(self):
        self.router.connections.pop(self.key, None)
        if self.writer:
            self.writer.close()
        self.task.cancel()


class Router:
    def __init__(self, reader, writer, local):
        self.reader, self.writer, self.local = reader, writer, local
        self.connections, self.device_mac = {}, b"\xff" * 6

    def may_reach(self, address):
        a = ipaddress.ip_address(address)
        return self.local or a.is_global

    def send(self, kind, payload):
        frame = self.device_mac + MAC + struct.pack(">H", kind) + payload
        self.writer.write(struct.pack(">I", len(frame)) + frame)

    def send_ip(self, source, protocol, payload):
        self.send(0x0800, ipv4(source, DEVICE, protocol, payload))

    async def run(self):
        ticker = asyncio.create_task(self.tick())
        try:
            while True:
                size = struct.unpack(">I", await self.reader.readexactly(4))[0]
                if size > 65535:
                    raise ValueError("the link is out of step")
                self.frame(await self.reader.readexactly(size))
                await self.writer.drain()
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            ticker.cancel()
            for c in list(self.connections.values()):
                c.drop()

    async def tick(self):
        while True:
            await asyncio.sleep(RESEND_AFTER / 2)
            for c in list(self.connections.values()):
                c.tick(asyncio.get_running_loop().time())

    def frame(self, f):
        if len(f) < 34:
            return
        self.device_mac, kind, p = f[6:12], struct.unpack(">H", f[12:14])[0], f[14:]
        if kind == 0x0806 and p[6:8] == b"\0\1" and p[24:28] != DEVICE:
            # "Who has this address?" Everything is behind this router.
            self.send(0x0806, p[:6] + b"\0\2" + MAC + p[24:28] + p[8:18])
        elif kind == 0x0800:
            p = p[:struct.unpack(">H", p[2:4])[0]]
            rest = p[(p[0] & 15) * 4:]
            if p[9] == 17 and rest[:4] == b"\0\x44\0\x43":
                self.dhcp(rest[8:])
            elif p[9] == 6 and len(rest) >= 20:
                self.tcp(p[16:20], rest)

    def dhcp(self, m):
        options, at = {}, 240
        while at < len(m) and m[at] != 255:
            if m[at] == 0:
                at += 1
                continue
            options[m[at]] = m[at + 2:at + 2 + m[at + 1]]
            at += 2 + m[at + 1]
        answer = {1: 2, 3: 5}.get(options.get(53, b"\0")[0])  # discover: offer; request: ack
        if answer is None:
            return
        reply = bytes([2, 1, 6, 0]) + m[4:8] + b"\0" * 8 + DEVICE + ROUTER + b"\0" * 4 + m[28:44] + b"\0" * 192
        reply += b"\x63\x82\x53\x63" + bytes([53, 1, answer, 54, 4]) + ROUTER + bytes([51, 4, 0, 1, 0x51, 0x80])
        reply += bytes([1, 4, 255, 255, 255, 0, 3, 4]) + ROUTER + b"\xff"
        udp = struct.pack(">HHHH", 67, 68, 8 + len(reply), 0) + reply
        self.send(0x0800, ipv4(ROUTER, b"\xff" * 4, 17, udp))

    def tcp(self, server, s):
        port, server_port, seq, ack, offset, flags, window = struct.unpack(">HHIIBBH", s[:16])
        key, data = (port, server, server_port), s[(offset >> 4) * 4:]
        connection = self.connections.get(key)
        if flags & SYN:
            if connection is None:  # else gen is asking again; the answer is on its way
                self.connections[key] = Connection(self, key, seq, window)
        elif connection:
            connection.received(seq, ack, flags, window, data)


def address(text):
    kind, _, rest = text.partition(":")
    if kind == "unix":
        return kind, rest
    if kind == "tcp":
        host, _, port = rest.rpartition(":")
        return kind, (host or "127.0.0.1", int(port))
    raise argparse.ArgumentTypeError("tcp:HOST:PORT or unix:PATH")


async def serve(link, listen, local):
    async def one(reader, writer):
        print("net_host: gen is connected", file=sys.stderr)
        await Router(reader, writer, local).run()
        writer.close()
        print("net_host: gen is gone", file=sys.stderr)

    kind, where = link
    if listen:
        server = await (asyncio.start_unix_server(one, where) if kind == "unix" else asyncio.start_server(one, *where))
        async with server:
            await server.serve_forever()
    while True:  # gen may restart; the forwarded port stays
        try:
            await one(*await (asyncio.open_unix_connection(where) if kind == "unix" else asyncio.open_connection(*where)))
        except OSError:
            pass
        await asyncio.sleep(1)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("link", type=address, help="tcp:HOST:PORT or unix:PATH")
    ap.add_argument("--listen", action="store_true", help="wait for gen (QEMU) to connect instead")
    ap.add_argument("--allow-local", action="store_true",
                    help="let gen reach this computer (as 10.0.2.2) and its local network; for tests")
    args = ap.parse_args()
    try:
        asyncio.run(serve(args.link, args.listen, args.allow_local))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
