# The network

gen speaks one protocol to the outside: HTTPS. There is no plaintext HTTP,
not as a fallback, not for a redirect, not for a name lookup, and no switch
to turn it on.

| Layer | What gen has |
| --- | --- |
| Function | `https#get`, `https#post` ([kernel/src/https.rs](../kernel/src/https.rs)) |
| HTTP/1.1, TLS 1.3, name lookup | the [gen-https](https://github.com/gen-mobile/gen-https) crate, on [rustls](https://github.com/rustls/rustls) with the [RustCrypto](https://github.com/RustCrypto) algorithms |
| TCP, IPv4, DHCP | [smoltcp](https://github.com/smoltcp-rs/smoltcp) ([kernel/src/net.rs](../kernel/src/net.rs)) |
| Network card | virtio-net on QEMU, frames through a host on a phone ([kernel/src/nic.rs](../kernel/src/nic.rs)) |

## HTTPS only, by construction

- A `Url` has no scheme field: it is https, or it does not parse. So
  `http://` fails before anyone is asked and before anything is sent. (Kani:
  `url::proofs::only_https`.)
- TCP connections never leave `net.rs`. The only thing it offers is
  `fetch`, whose stream the TLS client alone writes to. No Cell and no
  other part of the kernel can open a connection.
- The request is sent only after the handshake, when the server's
  certificate was checked for the URL's host, the current date, and
  Mozilla's root certificates (built in, no exceptions, no way to add one).
- TLS 1.3 only. An older server is refused, like one with a bad certificate.
- A redirect is handed back to the caller, never followed. If it points to
  `http://`, that is where it ends.
- Names are looked up over HTTPS too (RFC 8484), at Cloudflare (1.1.1.1),
  then Google (8.8.8.8). **They learn which host names gen looks up**, in
  exchange for the local network and everyone on the way not learning them
  from DNS. (The host name is still visible in the TLS handshake.)
- An answer that was cut off on the way is an error, not a short answer.

What gen puts on the wire is DHCP, ARP and TLS. It does so only while a
request runs: in between it sends nothing and answers nothing, and its
hardware address is random at every boot.

Keys need randomness, and gen takes it only from hardware: the CPU's
generator, virtio-rng, or the phone's firmware. Without it, requests fail;
they do not run with less. The Pixel 8's firmware needs 62 ms for each
number, so there it seeds a generator
([kernel/src/drbg.rs](../kernel/src/drbg.rs): ChaCha20 whose key is replaced
at every request), again after an hour or a mebibyte. If the firmware then
gives no seed, requests fail as well.

## The date

Certificates need the date, and a phone's clock chip can be wrong (the
Pixel 8 tried was 21 hours slow). gen works it out in three steps, with
nothing but HTTPS ([kernel/src/rtc.rs](../kernel/src/rtc.rs)):

1. It starts from the clock chip.
2. If the chip says a time before gen was built, or there is no chip, gen
   starts from its build time, which has certainly passed.
3. The first name server that answers corrects it. Its certificate was
   verified, and its answer carries the date. Only then is the certificate
   of the server the user asked for checked.

What this leaves open: the name server's own certificate is checked with
the uncorrected date. Whoever holds the key of a certificate for that name
server that expired after that date, and sits on the network, could keep
gen's date in the past. A gen built long ago on a device without a clock
fails instead: today's certificates are "not valid yet" to it.

## The user decides per server

![gen's prompt for a new server](images/network-permission.png)

What is in a request leaves the device, so every server is asked about by
itself, on gen's own screen, the first time something connects to it. The
permission ([prior-art.md](prior-art.md), A6) belongs to the server's origin,
`https://host`, for this time or for good.

- `permissions#list` shows the servers the user answered for, and
  `permissions#revoke` takes one back.
- Revoking `https` turns the network off for every server.
- A Cell granted `https#get` reaches only servers the user already allowed:
  which server it wants shows only when it runs. The model is told to call
  the Function itself first.

## Trying it

```sh
tools/qemu.py --model fake --network user --type "https://example.com/ を読んで" \
    --tap 180,193 --wait 5 --screenshot page.png
```

`--network user` gives gen a network card behind this computer's own
connection, and a source of randomness.

## A phone, before its own radio works

gen sends its frames over the debug bridge, and a program on the computer
at the other end of the cable is the router:

```sh
adb forward tcp:7003 localabstract:gen-net
tools/net_host.py tcp:127.0.0.1:7003
```

The computer is a wire. What passes through is the TLS that gen and the
server speak, so it learns addresses and amounts, never contents. On the
Pixel 8 the phone's own Wi-Fi now takes this place ([wifi.md](wifi.md)),
with little change above `nic.rs`.

## Checks

`tools/network_check.py` boots a test kernel against servers on the same
machine: honest ones, and one each with an expired certificate, one from
the future, another host's, an unknown authority's, only TLS 1.2, plain
HTTP, and a connection cut halfway. Each bad server must be refused before
it sees a request. QEMU records every frame meanwhile, and the check reads
the recording: all gen sent is DHCP, ARP or TLS records. The test kernel
differs only in trusting a test authority instead of Mozilla's (and in
asking a name server on this machine). `--through-host` runs the same checks
with `tools/net_host.py` as the router.

It then boots with the clock ten days slow, ten days fast, and at 2001, and
connects to a certificate issued yesterday (accepted) and one that expired
yesterday (refused). Without the correction this check fails.

[gen-https](https://github.com/gen-mobile/gen-https) has its own checks: the
client alone against a server built on another implementation of the
algorithms (ring), and Kani proofs that no other scheme parses.

gen builds with one commit of it, named in kernel/Cargo.toml. To try a
change in both at once:

```sh
cargo build --config 'patch."https://github.com/gen-mobile/gen-https".gen-https.path="../../gen-https"'
```

## Speed

Names are remembered for as long as their answer allows, at most five
minutes, which saves a whole connection. `adb shell net speed URL` reads a
large file from an allowed server and logs when each piece was sent and
received.

On the Pixel 8 that showed where the time went: 200 random bytes, what two
connections take, took 1.55 s straight from the firmware. With the generator
they take microseconds, and over a USB cable the first byte of a page came
after 63 to 71 ms instead of 940 to 974 (one connection, the name known).
Over the phone's own Wi-Fi it is 56 to 80 ms.

## Not yet

- IPv6.
- Post-quantum key exchange.
- Certificate revocation: a certificate withdrawn before it expires is
  still accepted.
- Text in encodings other than UTF-8 (it comes back as `binaryBytes`).
