# Debug bridge

The debug bridge lets a host see and drive gen with nobody at the device:
take screenshots, tap, type, read the kernel log, read and write memory,
restart. It exists so that an agent (Claude) can run the verification loop
on a real phone by itself: build, boot, look, tap, look again.

gen speaks the [Android Debug Bridge](https://android.googlesource.com/platform/packages/modules/adb/+/refs/heads/main/protocol.txt)
wire protocol, so the stock `adb` client is the host tool. Nothing new has
to be installed on the Mac, and the commands are the ones Android
developers already know.

## Using it

On QEMU, start gen with the bridge on a TCP port and connect adb to it:

```sh
cargo build --manifest-path kernel/Cargo.toml
tools/qemu.py --model fake --bridge 5555 --interactive &
adb connect 127.0.0.1:5555
```

Then:

```sh
adb exec-out screencap -p > screen.png   # what the screen shows, as PNG
adb shell input tap 180 104              # tap at a screenshot pixel
adb shell input text '買い物リストを作って'  # type a line, as on the serial console
adb shell net speed https://example.com/large 10  # read up to 10 MB and time it (dmesg)
adb shell notify 冷蔵庫 牛乳が残りわずかです  # a notification comes in (anticipation.md)
adb shell dmesg                          # the kernel log (last 16 KiB)
adb shell peek 0x40080000 8              # read 32-bit words
adb exec-out memdump 0x40080000 4096 > mem.bin
adb shell poke ADDR VALUE                # write one 32-bit word
adb shell wm size                        # screenshot size
adb reboot                               # restart gen
adb shell help                           # everything else
```

### The model over the bridge

When gen has no model console of its own (the phone), the Generator
reaches the model through the bridge. The host opens gen's model stream
with adb and runs the model bridge against it:

```sh
adb forward tcp:7001 localabstract:gen-model
tools/model_bridge.py tcp:127.0.0.1:7001 anthropic   # or fake, manual
```

The lines are the same JSON as on QEMU's model console. Until a host holds
the stream, a tap that needs the model shows "Could not generate: no model
connected" at the bottom of the screen. The model bridge reconnects by
itself when gen restarts.

A camera's frame source rides the same way, on `localabstract:gen-camera`
(`adb forward tcp:7002 localabstract:gen-camera`, then a gen-camera source
connects to `tcp:127.0.0.1:7002`); see [camera.md](camera.md).

So does a microphone's sound source, on `localabstract:gen-mic`
(`adb forward tcp:7003 localabstract:gen-mic`); see [voice.md](voice.md).

So does gen's network traffic, on `localabstract:gen-net`, with
`tools/net_host.py` as the router: [network.md](network.md).

`tools/gen_screenshot.py OUT.png` saves a screenshot in one step. Where adb
is not installed (CI), `tools/adb_client.py HOST:PORT shell ...` is a
small client in Python, and `tools/gen_screenshot.py --tcp HOST:PORT` uses
it. QEMU's TCP port takes one host at a time: disconnect adb
(`adb disconnect`) before using the Python client, and the other way round.

`tools/bridge_check.py` checks all of this end to end on QEMU, both with
virtio-gpu and with the phone's display path (no virtio-gpu, gen scaled
into a 1080 x 2280 panel).

### Coordinates

A screenshot is the full panel: on a phone, every pixel of the
1080 x 2400 framebuffer, boot log included; on QEMU, the virtio-gpu
screen. `input tap X Y` takes the same pixels and maps them onto gen's
surface the way the touch screen does (`input.rs`), so an agent can read a
position off a screenshot and tap it. A tap outside gen's surface is
refused with a message.

### Safety

`peek`, `poke` and `memdump` read and write any mapped address. They ask
the MMU first (the AT instruction), so an unmapped address is refused
instead of crashing gen; device registers are read as aligned 32-bit
words. A read of a powered-down block can still hang a real phone. This
breaks every isolation guarantee gen makes, so the bridge is a
development tool: on QEMU it is off unless `--bridge` is given; on the
phone it will be off unless gen is built with it.

## How it works

| Piece | Where |
| --- | --- |
| Protocol: packets, the session, flow control, word splitting | `kernel/src/adb_proto.rs` (host-tested in `verify`) |
| Screenshots as PNG, streamed with stored deflate blocks | `kernel/src/png.rs` (host-tested in `verify`) |
| Commands, transports, screen access, restart | `kernel/src/debug_bridge.rs` |
| QEMU transport: a virtio-console on its own bus | `kernel/src/console.rs`, `tools/qemu.py --bridge` |

The host sends CNXN; gen answers with its banner and no AUTH (like a
phone with `ro.adb.secure=0`). Each command is an adb stream: `shell:CMD`
or `exec:CMD` (and `reboot:` for `adb reboot`). Output is sent one WRTE at
a time, each acknowledged by the host's OKAY, so a 10 MB screenshot is
produced row by row and never held twice in memory. If gen restarted while
the host still thought it was connected, gen answers the host's next
packet with a fresh CNXN, and adb carries on.

gen services the bridge from the shell's loop, every timer tick (10 Hz),
and stays with it while a reply is being sent. Taps and typed lines from
the bridge go through the same path as the user's own. While the
Generator waits for the model, the bridge is not serviced: the host's
request waits until the screen is drawn.

On QEMU the bridge's console is the one on a `virtio-serial-device` with
`max_ports=1`; every other bus keeps QEMU's default of 31 ports, so the
model and provider links keep their order with or without the bridge.

## Pixel 8: the USB transport

On the phone the bridge uses the USB port, which is the only cable to the
Mac. One USB function carries both the bridge and the model link
(`kernel/src/dwc3.rs`):

- gen acts as a USB device with one adb interface: vendor class 0xff,
  subclass 0x42, protocol 0x01, a bulk IN and a bulk OUT endpoint. The
  Mac's adb finds it like a phone; `adb devices` lists `gen-pixel8`.
- The USB device driver (DWC3 at 0x1121_0000, the eUSB2 PHY at
  0x1111_0000) gives the bridge a byte pipe (`Link::Usb`). The adb host
  reads each packet's 24-byte header and its data as separate bulk
  transfers, so the driver sends them as two.
- The model link rides on the same adb connection (see above).
- `adb reboot bootloader` writes the reboot reason the bootloader reads
  (PMU SYSIP_DAT0 = 0xfc, as on gs101) through the secure monitor
  (TENSOR_SMC_PMU_SEC_REG, since plain stores to the PMU are ignored), then
  warm-resets with PSCI SYSTEM_RESET2. A cold reset (PSCI SYSTEM_RESET)
  clears the reason and the phone boots Android, and the monitor refuses
  the PMU's own SWRESET_SYSTEM. Fallbacks: SYSTEM_RESET, then the
  watchdogs. gen's SMCs go through its hypervisor at EL2
  (`adb shell smc [--el2] FID ...` tries one by hand).

With this, the whole loop runs without anyone holding a button: `adb
reboot bootloader` (about 15 s), `fastboot boot gen-boot.img`, `adb
wait-for-device` (about 35 s), screenshot, tap. A round takes about 66 s.

`debug_bridge::smc_probe` asks the monitor for its version after each
stage of gen's start. It found the one thing that made every SMC hang:
turning off HSI0's automatic clock gating (see [hardware.md](hardware.md#board-notes)).
