#!/usr/bin/env python3
"""Check gen's network (docs/network.md) against servers on this machine.

Boots the kernel on QEMU with a network card and has it make requests, as
the Generator would, to servers that are honest and to servers that are each
wrong in one way. QEMU records every frame that crosses the card, and the
last check reads the recording: everything gen sent must be DHCP, ARP or
TLS, and nothing of what it said may be readable.

  tools/network_check.py            # build a test kernel, then check
  tools/network_check.py --no-build
  tools/network_check.py --through-host   # through tools/net_host.py, as a
                                          # phone on a cable, not QEMU's network

The test kernel trusts a certificate authority made here instead of
Mozilla's (the `test-network` feature); everything else is the usual one.
Needs QEMU and openssl.
"""

import argparse
import datetime
import email.utils
import json
import os
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time

import conformance
import model_bridge
import qemu
import registry
import wifi_check

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = os.path.join(ROOT, "kernel", "target", "test-network")
KERNEL = os.path.join(TARGET, "aarch64-unknown-none", "debug", "gen-kernel")
SHELL_TARGET = os.path.join(ROOT, "kernel", "target", "test-network-shell")
SHELL = os.path.join(SHELL_TARGET, "aarch64-unknown-none", "debug", "gen-kernel")
RESOLVER_PORT = 18443  # compiled into the test kernels
REGISTRY_PORT = 18444
REGISTRY = f"https://registry.example:{REGISTRY_PORT}"
HOST = "10.0.2.2"  # this machine, as QEMU's user network shows it
# Buttons on gen's own screens.
ALLOW, DENY, USE = (180, 178), (180, 278), (180, 207)
SECRET = "tell-nobody-4711"  # goes in requests and answers; must not be on the wire


# ------------------------------------------------------------ certificates

def openssl(*args, text=None):
    subprocess.run(["openssl", *args], check=True, input=text, text=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def authority(directory, name):
    """A certificate authority: (certificate, key) paths, kept across runs
    because the kernel is built with it."""
    crt, key = (os.path.join(directory, f"{name}.{e}") for e in ("crt", "key"))
    if not os.path.exists(crt):
        openssl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes",
                "-keyout", key, "-out", crt, "-days", "3650", "-subj", f"/CN=gen test {name}")
        openssl("x509", "-in", crt, "-outform", "DER", "-out", os.path.join(directory, f"{name}.der"))
    return crt, key


def certificate(directory, ca, name, host, dates=None, algorithm="ec"):
    """A server certificate for `host`, as one PEM file with its key."""
    base = os.path.join(directory, name)
    kind = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1"] if algorithm == "ec" else ["-newkey", algorithm]
    openssl("req", *kind, "-nodes", "-keyout", base + ".key", "-out", base + ".csr", "-subj", f"/CN={host}")
    config = base + ".cnf"
    open(base + ".db", "w").close()
    with open(config, "w") as f:
        f.write(f"[ca]\ndefault_ca=d\n[d]\ndatabase={base}.db\nnew_certs_dir={directory}\ndefault_md=sha256\n"
                f"policy=p\nrand_serial=yes\nunique_subject=no\n[p]\ncommonName=supplied\n[x]\nsubjectAltName=DNS:{host}\n")
    start, end = dates or ("20200101000000Z", "20450101000000Z")
    openssl("ca", "-batch", "-config", config, "-extensions", "x", "-cert", ca[0], "-keyfile", ca[1],
            "-in", base + ".csr", "-out", base + ".crt", "-startdate", start, "-enddate", end, "-notext")
    with open(base + ".pem", "w") as f:
        f.write(open(base + ".crt").read() + open(base + ".key").read())
    return base + ".pem"


# ----------------------------------------------------------------- servers

class Server:
    """Accepts connections and answers one request on each."""

    def __init__(self, answer, pem=None, port=0, tls=ssl.TLSVersion.TLSv1_3):
        self.answer = answer
        self.seen = []  # what arrived inside TLS (or outside, without `pem`)
        self.context = None
        if pem:
            self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            self.context.minimum_version = self.context.maximum_version = tls
            self.context.load_cert_chain(pem)
        self.socket = socket.create_server(("127.0.0.1", port))
        self.port = self.socket.getsockname()[1]
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        while True:
            conn, _ = self.socket.accept()
            threading.Thread(target=self.one, args=(conn,), daemon=True).start()

    def one(self, conn):
        conn.settimeout(10)
        try:
            if self.context:
                conn = self.context.wrap_socket(conn, server_side=True)
            data = conn.recv(65536)
            if not self.context:
                self.seen.append(data)
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nplain")
                return
            while b"\r\n\r\n" not in data:
                data += conn.recv(65536)
            head, _, body = data.partition(b"\r\n\r\n")
            length = next((int(line.split(b":")[1]) for line in head.lower().split(b"\r\n")
                           if line.startswith(b"content-length:")), 0)
            while len(body) < length:
                body += conn.recv(65536)
            self.seen.append(head + b"\r\n\r\n" + body)
            reply, clean = self.answer(head.split(b" ")[1].decode(), body)
            conn.sendall(reply)
            if clean:
                conn.unwrap()
        except (OSError, ssl.SSLError):
            pass
        finally:
            conn.close()


def http(body, kind="text/plain; charset=utf-8", status="200 OK", extra=""):
    return (f"HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {len(body)}\r\n{extra}\r\n").encode() + body


def site(path, body):
    pages = {
        "/hello": (http(f"こんにちは {SECRET}".encode()), True),
        "/large": (http(b"0123456789abcdef" * 20000), True),
        "/chunked": (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\none\r\n4\r\n two\r\n0\r\n\r\n", True),
        "/to-http": (http(b"", status="301 Moved", extra="Location: http://good.example/\r\n"), True),
        "/cut": (b"HTTP/1.1 200 OK\r\n\r\nhalf of the answ", False),
        "/binary": (http(bytes(range(256)), "image/png"), True),
        "/echo": (http(body), True),
    }
    return pages.get(path.split("?")[0], (http(b"no such page", status="404 Not Found"), True))


def resolver(names):
    """DNS over HTTPS: every name in `names` is this machine."""
    def answer(_path, question):
        labels, at = [], 12
        while question[at]:
            labels.append(question[at + 1:at + 1 + question[at]].decode())
            at += 1 + question[at]
        known = ".".join(labels) in names
        head = question[:2] + (b"\x81\x80" if known else b"\x81\x83") + struct.pack(">HHHH", 1, known, 0, 0)
        record = b"\xc0\x0c" + struct.pack(">HHIH", 1, 1, 60, 4) + socket.inet_aton(HOST) if known else b""
        date = f"Date: {email.utils.formatdate(usegmt=True)}\r\n"
        return http(head + question[12:] + record, "application/dns-message", extra=date), True
    return answer


# ------------------------------------------------------------ the registry

def registry_files(tamper=False):
    """A registry with one signed Cell for dice#roll: path -> content."""
    instructions = "Rolls a six-sided die. Result: {\"value\": 1..6}."
    function = {"id": "dice#roll", "kind": "cell", "instructions": instructions, "grants": ["clock#now"],
                "code": model_bridge.assemble(model_bridge.DICE_CELL.replace("{BUG}", "nop")).hex()}
    bundle = registry.make_bundle(function, [{"args": {}, "result": {"value": 3}, "exact": False}], os.urandom(32), "tester")
    if tamper:
        bundle["function"]["instructions"] += " Changed after it was signed."
    index = {"format": "gen-registry/1", "functions": {"dice#roll": ["../../secret", bundle["digest"]]}}
    return {"/main/index.json": index, f"/main/functions/{bundle['digest']}.json": bundle}


def registry_checks(report, server_pem, screenshots=None):
    """A Function that is missing comes from the registry, fetched by gen
    itself, if the user lets it: the whole way, on gen's own screens."""
    files = {}

    def answer(path, _body):
        asked.append(path)
        found = path in files
        return http(json.dumps(files.get(path, "")).encode(), "text/plain", "200 OK" if found else "404 Not Found"), True

    asked = []
    Server(answer, server_pem, port=REGISTRY_PORT)
    network = ("-device", "virtio-rng-device", "-netdev", "user,id=net", "-device", "virtio-net-device,netdev=net")
    installed, generated = "installed dice#roll from tester", "Cell for dice#roll passed its test run"
    asking, offer = f"asking the user to allow {REGISTRY}", "a registry has dice#roll from tester"

    def visit(name, tamper, answers, want, unwanted):
        files.clear()
        files.update(registry_files(tamper))
        asked.clear()
        m = wifi_check.Machine(SHELL, network)
        try:
            m.wait("touch ready")
            time.sleep(2)
            m.type("roll a die\r")
            for i, (line, at) in enumerate(answers):
                m.wait(line)
                time.sleep(1)
                if screenshots:
                    os.makedirs(screenshots, exist_ok=True)
                    qemu.screenshot(m.qmp, os.path.join(screenshots, f"registry-{name.replace(' ', '-')}-{i}.png"))
                if not asked and i:
                    report(f"registry: {name}", "nothing was fetched")
                    return
                if i == 0 and asked:
                    report(f"registry: {name}", "gen connected before the user answered")
                    return
                m.type(at) if isinstance(at, str) else m.tap(at)
            m.wait(want)
            time.sleep(2)
            log = m.log()
            bad = [u for u in unwanted if u in log]
            report(f"registry: {name}", f"the log has {bad[0]!r}" if bad else
                   "a bad name in the index was fetched" if any("secret" in a for a in asked) else None)
        finally:
            m.stop()

    visit("the user takes a Function", False, [(asking, ALLOW), (offer, USE)], installed, [generated])
    visit("the user refuses the server", False, [(asking, DENY)], generated, ["looking for dice#roll", installed])
    report("registry: the refused server saw nothing", f"it saw {asked}" if asked else None)
    visit("the user does something else", False, [(asking, "never mind\r")], "never mind",
          ["generating a Cell", "looking for dice#roll", installed])
    visit("a changed bundle", True, [(asking, ALLOW)], generated, [installed, offer])


# -------------------------------------------------------------- the kernel

def build(ca_der):
    # Built at the start of 2026, as far as the kernel knows: its date must
    # come from elsewhere.
    env = dict(os.environ, SOURCE_DATE_EPOCH="1767225600", GEN_TEST_CA=ca_der, GEN_TEST_RESOLVER=f"https://dns.example:{RESOLVER_PORT}/dns-query",
               GEN_TEST_REGISTRY=REGISTRY + "/main")
    # One answers this check's calls, the other is gen as a user meets it.
    builds = [subprocess.Popen(["cargo", "build", "--features", features, "--target-dir", target],
                               cwd=os.path.join(ROOT, "kernel"), env=env)
              for features, target in (("conformance,test-network", TARGET), ("test-network", SHELL_TARGET))]
    if any([b.wait() for b in builds]):
        sys.exit("network check: the build failed")


def boot(cases, capture, through_host=False, clock="utc"):
    """Boot once and run `cases` (name -> ops). Returns name -> observed,
    and the serial log."""
    tmp = tempfile.mkdtemp()
    path = os.path.join(tmp, "link.sock")
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(path)
    server.listen(1)
    server.settimeout(60)
    serial = os.path.join(tmp, "serial.log")
    cmd = [
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72", "-m", "128M", "-semihosting",
        "-display", "none", "-monitor", "none", "-serial", "file:" + serial,
        "-global", "virtio-mmio.force-legacy=false",
        "-device", "virtio-serial-device", "-chardev", f"socket,id=link,path={path}", "-device", "virtconsole,chardev=link",
        "-device", "virtio-rng-device", "-kernel", KERNEL, "-rtc", f"base={clock}",
    ]
    netdev, router = "user,id=net", None
    if through_host:
        wire = os.path.join(tmp, "net.sock")
        netdev = f"stream,id=net,addr.type=unix,addr.path={wire}"
        router = subprocess.Popen([sys.executable, os.path.join(ROOT, "tools", "net_host.py"),
                                   "--listen", "--allow-local", f"unix:{wire}"])
        while not os.path.exists(wire):
            time.sleep(0.05)
    cmd += ["-netdev", netdev, "-device", "virtio-net-device,netdev=net",
            "-object", f"filter-dump,id=dump,netdev=net,file={capture}"]
    qemu = subprocess.Popen(cmd, stdout=subprocess.DEVNULL)
    observed, queue, current = {}, list(cases.items()), None
    try:
        conn, _ = server.accept()
        conn.settimeout(60)
        link = conn.makefile("rwb")
        while line := link.readline():
            request = json.loads(line)
            if current and request.get("result"):
                observed[current] = request["result"]["observed"]
            reply = {"type": "done", "id": request["id"]}
            if queue:
                current, ops = queue.pop(0)
                reply = {"type": "case", "id": request["id"], "case": {"name": current, "ops": ops}}
            link.write((json.dumps(reply) + "\n").encode())
            link.flush()
            if reply["type"] == "done":
                break
        qemu.wait(timeout=10)
    except (OSError, subprocess.TimeoutExpired) as e:
        print(f"network check: lost the kernel during {current}: {e}", file=sys.stderr)
    finally:
        qemu.kill()
        qemu.wait()
        if router:
            router.terminate()
    with open(serial, errors="replace") as f:
        return observed, f.read()


# --------------------------------------------------------------- recording

def frames(path):
    data = open(path, "rb").read()
    at = 24
    while at + 16 <= len(data):
        size = struct.unpack("<I", data[at + 8:at + 12])[0]
        yield data[at + 16:at + 16 + size]
        at += 16 + size


def read_recording(path):
    """Why the recording breaks the rule, or None; and a summary."""
    streams, counts, card = {}, {"ARP": 0, "DHCP": 0, "TCP": 0}, None
    # plain.example's answer is the one thing said in the clear, by the
    # server: finding it shows that this would find plaintext from gen too.
    if not any(b"\r\n\r\nplain" in f for f in frames(path)):
        return "the recording misses the plain server's answer, so it proves nothing", counts
    for f in frames(path):
        source, kind = f[6:12], struct.unpack(">H", f[12:14])[0]
        card = card or source  # gen speaks first
        if SECRET.encode() in f:
            return "the secret is readable on the wire", counts
        if source != card:
            continue
        if b"HTTP/1." in f or b"GET /" in f or b"POST /" in f:
            return "gen sent a request in the clear", counts
        if kind == 0x0806:
            counts["ARP"] += 1
            continue
        if kind != 0x0800:
            return f"gen sent a frame of type {kind:#06x}", counts
        ip = f[14:14 + struct.unpack(">H", f[16:18])[0]]
        rest = ip[(ip[0] & 15) * 4:]
        ports = struct.unpack(">HH", rest[:4])
        if ip[9] == 17 and ports == (68, 67):
            counts["DHCP"] += 1
        elif ip[9] == 6:
            counts["TCP"] += 1
            seq = struct.unpack(">I", rest[4:8])[0]
            if payload := rest[(rest[12] >> 4) * 4:]:
                streams.setdefault((ip[16:20], ports), {})[seq] = payload
        else:
            return f"gen sent IP protocol {ip[9]} to port {ports[1]}", counts
    for (_, ports), parts in streams.items():
        data, at = b"".join(p for _, p in sorted(parts.items())), 0
        while at < len(data):
            if data[at] not in (20, 21, 22, 23) or data[at + 1] != 3:
                return f"gen sent something other than TLS to port {ports[1]}", counts
            at += 5 + struct.unpack(">H", data[at + 3:at + 5])[0]
    if not streams:
        return "gen sent nothing over TCP: the recording proves nothing", counts
    return None, counts


# ------------------------------------------------------------------ checks

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--no-build", action="store_true")
    ap.add_argument("--only-registry", action="store_true", help="only the checks on gen's own screens")
    ap.add_argument("--through-host", action="store_true", help="route gen's frames through tools/net_host.py")
    ap.add_argument("-v", "--verbose", action="store_true", help="print the kernel's log")
    ap.add_argument("--screenshots", metavar="DIR", help="save the registry's screens")
    args = ap.parse_args()
    os.makedirs(TARGET, exist_ok=True)
    ca = authority(TARGET, "authority")
    if not args.no_build:
        build(os.path.join(TARGET, "authority.der"))
    tmp = tempfile.mkdtemp()
    stranger = authority(tmp, "other-authority")

    make = lambda name, host, by=ca, **how: certificate(tmp, by, name, host, **how)  # noqa: E731
    good = make("good", "good.example")
    day = lambda n: (datetime.datetime.now(datetime.timezone.utc)  # noqa: E731
                     + datetime.timedelta(days=n)).strftime("%Y%m%d%H%M%SZ")
    servers = {
        "good.example": Server(site, good),
        "rsa.example": Server(site, make("rsa", "rsa.example", algorithm="rsa:2048")),
        "expired.example": Server(site, make("expired", "expired.example", dates=("20200101000000Z", "20210101000000Z"))),
        "future.example": Server(site, make("future", "future.example", dates=("20440101000000Z", "20450101000000Z"))),
        "stolen.example": Server(site, good),  # another host's certificate
        "stranger.example": Server(site, make("stranger", "stranger.example", by=stranger)),
        "old.example": Server(site, make("old", "old.example"), tls=ssl.TLSVersion.TLSv1_2),
        "plain.example": Server(site),
        "issued-yesterday.example": Server(site, make("issued", "issued-yesterday.example", dates=(day(-1), day(90)))),
        "expired-yesterday.example": Server(site, make("lapsed", "expired-yesterday.example", dates=(day(-90), day(-1)))),
    }
    Server(resolver({*servers, "nobody.example", "registry.example"}), make("dns", "dns.example"), port=RESOLVER_PORT)
    closed = socket.create_server(("127.0.0.1", 0))
    ports = {h: s.port for h, s in servers.items()} | {"nobody.example": closed.getsockname()[1], "missing.example": 443}
    closed.close()

    origin = lambda host: f"https://{host}" + ("" if ports[host] == 443 else f":{ports[host]}")  # noqa: E731
    allow = lambda host: {"op": "user.allow", "package": origin(host)}  # noqa: E731
    call = lambda name, **a: {"op": "function.call", "id": f"https#{name}", "args": a}  # noqa: E731
    get = lambda host, path="/hello", **more: call("get", url=origin(host) + path, **more)  # noqa: E731
    has = lambda text: {"$contains": text}  # noqa: E731
    fails = lambda host, why, path="/hello": ([allow(host), get(host, path)], [{}, {"error": has(why)}])  # noqa: E731
    g = "good.example"
    checks = {
        "a page": ([allow(g), get(g)], [{}, {"result": {"status": 200, "text": f"こんにちは {SECRET}", "truncated": False}}]),
        "a page behind an RSA certificate": ([allow("rsa.example"), get("rsa.example")], [{}, {"result": {"status": 200}}]),
        "a chunked page": ([allow(g), get(g, "/chunked")], [{}, {"result": {"text": "one two"}}]),
        "a large page is cut": ([allow(g), get(g, "/large", maxBytes=20)],
                                [{}, {"result": {"text": "0123456789abcdef0123", "truncated": True}}]),
        "a file that is not text": ([allow(g), get(g, "/binary")], [{}, {"result": {"binaryBytes": 256}}]),
        "a post": ([allow(g), call("post", url=origin(g) + "/echo", body={"key": SECRET})],
                   [{}, {"result": {"text": json.dumps({"key": SECRET}, separators=(",", ":"))}}]),
        "http:// is refused": (
            [allow(g), call("get", url="http://good.example/"), call("post", url="http://good.example/", body="x"),
             call("get", url="//good.example/"), call("get", url=f"https://{HOST}/")],
            [{}, *[{"error": has("only HTTPS")}] * 3, {"error": has("DNS name")}]),
        "a redirect to http:// stops there": (
            [allow(g), get(g, "/to-http"), call("get", url="http://good.example/")],
            [{}, {"result": {"status": 301, "location": "http://good.example/"}}, {"error": has("only HTTPS")}]),
        "every server asks first": (
            [get(g), {"op": "permissions.to_ask", "id": "https#get", "args": {"url": origin(g) + "/x"}},
             allow("rsa.example"), get(g), allow(g), get(g)],
            [{"error": has("Denied")}, {"ask": [origin(g)]}, {}, {"error": has("Denied")}, {}, {"result": {"status": 200}}]),
        "the whole network can be turned off": (
            [allow(g), {"op": "function.call", "id": "permissions#revoke", "args": {"package": "https"}}, get(g)],
            [{}, {"result": {"state": "denied"}}, {"error": has("Denied")}]),
        "allowed servers are listed": (
            [allow(g), {"op": "function.call", "id": "permissions#list", "args": {}}],
            [{}, {"result": {"apps": [{"package": origin(g), "state": "allowed"}]}}]),
        "an expired certificate": fails("expired.example", "expired"),
        "a certificate from the future": fails("future.example", "not valid yet"),
        "another host's certificate": fails("stolen.example", "for another host"),
        "an unknown authority": fails("stranger.example", "not from an authority"),
        "a server stuck at TLS 1.2": fails("old.example", "TLS 1.3"),
        "a server that speaks plain HTTP": fails("plain.example", "does not speak TLS"),
        "a connection cut on the way": fails(g, "before the whole answer", "/cut"),
        "a name that does not exist": fails("missing.example", "no such host"),
        "a server that is not there": fails("nobody.example", "refused the connection"),
    }
    failures = 0

    def report(name, why):
        nonlocal failures
        failures += why is not None
        print(f"  {'ok  ' if why is None else 'FAIL'} {name}{'' if why is None else ': ' + why}", flush=True)

    registry_pem = make("registry", "registry.example")
    if args.only_registry:
        registry_checks(report, registry_pem, args.screenshots)
        sys.exit(failures)
    capture = os.path.join(tmp, "wire.pcap")
    observed, log = boot({n: ops for n, (ops, _) in checks.items()}, capture, args.through_host)
    if args.verbose:
        print(log)
    for name, (ops, expected) in checks.items():
        got = observed.get(name)
        why = "the kernel stopped" if got is None else next(
            (f"step {i}: {w} (got {json.dumps(o, ensure_ascii=False)[:200]})"
             for i, (e, o) in enumerate(zip(expected, got)) if (w := conformance.match(e, o))), None)
        report(name, why)
    # A device whose clock is wrong: the name server corrects it before the
    # server's certificate is checked, so both of these come out right.
    new, old = "issued-yesterday.example", "expired-yesterday.example"
    clocks = {"slow by days": day(-10), "at 2001, before gen was built": "20010101000000Z", "fast by days": day(10)}
    for what, clock in clocks.items():
        clock = datetime.datetime.strptime(clock, "%Y%m%d%H%M%SZ").strftime("%Y-%m-%dT%H:%M:%S")
        ops = {"new": [allow(new), get(new)], "old": [allow(old), get(old)]}
        got, clock_log = boot(ops, os.path.join(tmp, "clock.pcap"), args.through_host, clock)
        log += clock_log
        for name, host, expected in (("new", new, {"result": {"status": 200}}), ("old", old, {"error": has("expired")})):
            seen = got.get(name)
            why = conformance.match(expected, seen[1]) if seen else "the kernel stopped"
            report(f"a clock {what}: {host}", why and f"{why} (got {seen})")
        report(f"a clock {what}: corrected", None if "gen: clock: " in clock_log and " corrected to " in clock_log
               else "no correction in the log")
    for host in ("expired-yesterday.example", "expired.example", "future.example", "stolen.example", "stranger.example", "old.example"):
        report(f"{host} never saw a request", "it did" if servers[host].seen else None)
    leaked = [d for d in servers["plain.example"].seen if d[:1] != b"\x16" or b"GET" in d]
    report("plain.example saw a TLS hello and no request", "it saw more" if leaked else None)
    why, counts = read_recording(capture)
    report("on the wire: " + ", ".join(f"{n} {k}" for k, n in counts.items()) + " frames from gen, all of TCP is TLS", why)
    quiet = os.path.join(tmp, "quiet.pcap")
    boot({"quiet": [{"op": "function.call", "id": "clock#now", "args": {}}]}, quiet)
    report("gen sends nothing until it is asked to", "it sent something" if any(True for _ in frames(quiet)) else None)
    registry_checks(report, registry_pem, args.screenshots)
    if failures:
        print(log[-6000:])
        sys.exit(f"network check: {failures} failed")
    print("network check: all passed")


if __name__ == "__main__":
    main()
