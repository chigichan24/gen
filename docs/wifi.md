# Wi-Fi on the Pixel 8: how the chip starts

The Pixel 8's Wi-Fi chip is a BCM4398 (PCI 14e4:4444, revision 3). gen
brings its PCIe link up and reads its ID
([hardware.md](hardware.md#board-notes)), then starts its firmware. This
page has where that stands, and how a driver that works starts the same chip
on a Pixel 8 Pro, step by step, with where to look.

The driver is Linux's brcmfmac with the changes of
[omamobile/linux-omamobile#187](https://github.com/omamobile/linux-omamobile/pull/187).
Line numbers are for its head, `83c80f8870fe`, in
`drivers/net/wireless/broadcom/brcm80211/brcmfmac/`. It is GPL: gen uses the
facts (addresses, layouts, order) and writes its own code. What is said here
is read from that source; gen has measured only what hardware.md and "Where
it stands" below say.

**Where it stands.** The driver
([kernel/src/zuma_wifi.rs](../kernel/src/zuma_wifi.rs); what the chip sends
is parsed in [kernel/src/wifi_proto.rs](../kernel/src/wifi_proto.rs), which
has no hardware access and is tested in `verify/`) starts the firmware,
scans, and serves gen's Wi-Fi screen and network. **It joins
a home network (WPA2) and fetches pages over HTTPS** with nothing but a
debug cable attached; the first page took 7.6 s, DHCP included, later ones
1.6 to 3.5 s. Only the user joins a network, on gen's own screen. After a
restart the computer hands over the firmware again and the user types the
password again. Networks that offer only WPA3 are not supported yet. On the
phone:

- The chip has 4 MiB of RAM. Firmware and settings, loaded and read back,
  are up after 465 ms, with 43 rings to the chip and 4 from it, and answer
  `ver` with 24.100.671.55.
- With the chip confined to gen's pool, the S2MPU recorded no denied access.
- Country JP is accepted. `scan_ver` is 3.
- Three passive scans ended with status 0 and every result understood: 19,
  10 and 17 access points, one or two of them on 5 GHz, none on 6 GHz. One
  passive pass (5 s) therefore misses networks, and gen's screen merges two.
- gen's Wi-Fi screen lists the networks, in pages. The debug bridge takes no
  screen capture while a password is typed. The home screen gets its Wi-Fi
  button once the firmware runs.
- The join went through the four messages of the handshake, and later
  through a renewal of the group key while connected. DHCP gave an address.
  The first `https://example.com` took 7.6 s, address and name included;
  five more took 1.6 to 3.5 s each, and two after ten idle minutes 1.6 s.
  64 KiB, the most gen returns from one request, took 1.9 to 3.0 s in all
  from another server. Still no denied access.
- `adb shell net speed` read 2 MB three times over a 5 GHz network (by its
  name) at 2.7 to 3.5 MB/s, once the body had begun. The first byte came
  after 1.9 s each time, for two TLS connections (name server and server).
  That was the firmware's slow randomness ([network.md](network.md#speed)).
  With it fixed, and the name known, the first byte came after 56 to 80 ms,
  2 MB at 3.7 to 4.0 MB/s, and `https://example.com` in less than 0.1 s; the
  very first page after joining took 3.6 s, DHCP and name included.
- After the keys the firmware takes `wsec_restrict` 1 and reads it back, and
  pages load as before, also after the router renewed the group key. That it really drops a frame sent unencrypted has
  not been tried: that needs a transmitter.

How a join goes: gen's handshake (gen-wifi) makes the keys and the chip gets
only those, never the password; the chip's own supplicant is off
(`sup_wpa` 0). Frames for the access point travel on the first ring after
the common ones, whole, with the inner header the host adds (the firmware
lists `host_sfhllc` in `cap`). The chip puts a received frame anywhere in its
buffer, and the pool is device memory, where a read across a word's boundary
is an exception: the first real frame stopped gen that way, so frames are
copied by whole words (`wifi_proto::copy`). A ring for frames that the
firmware refuses must not be deleted, or the firmware stops answering. The
last frame of the handshake must have
left before its keys are installed. The request to join is `SET_SSID` (26):
this firmware (WLC 18.2) refuses the variable `join` with -14, in the
versioned layout from 78 to 256 bytes, though the Linux driver sends it
first. For a network that is not there `SET_SSID` ends with status 3 after
10 s, as it should. WPA2 with a password only for now. For WPA3 the
firmware's own names suggest that it leaves SAE to the host (`extsae`,
`wlc_assoc_start_extauth`): gen would have to compute it. That is read from
the file, not tried. Once the keys are in place gen has the firmware drop
frames that come unencrypted (`wsec_restrict`). gen itself cannot tell: the
chip gives received frames the flags 0x1 or 0x801 and an empty status, and
0x1 is on frames from before the keys and after (`adb shell wifi marks`).

To repeat it, with the files from the phone's own stock image on the host:
`tools/wifi_files.py`, then `adb shell wifi start` and `adb shell wifi scan`,
which prints counts only.

## What the user sees

![Networks, and gen's keyboard](images/wifi-password.png)

Home has a Wi-Fi button where there is a radio. It opens gen's own screen
([kernel/src/wifi.rs](../kernel/src/wifi.rs)), which needs no model: a phone
without a network may not have one. The model and Cells learn neither the
networks in reach nor the password. The password is typed on a keyboard gen
draws ([kernel/src/keyboard.rs](../kernel/src/keyboard.rs)), is wiped from
memory after joining, and is not stored, so gen asks again after a restart.
Where the user taps stays out of the log meanwhile. The debug bridge takes
no picture of the screen while a password is typed.

[gen-wifi](https://github.com/gen-mobile/gen-wifi) decides how to join: WPA3 if the network and the radio
can, else WPA2, always with AES. Open networks, WEP and TKIP are listed but
cannot be joined. The crate also holds gen's half of the 4-way handshake,
checked against recorded ones.

`tools/wifi_check.py` runs the screen on QEMU with a radio that pretends:
it types a wrong and the right password, then searches the log, what the
model was sent and all of the machine's memory for it.

## Before anything: memory

Every step from "rings" on needs the chip to write to gen's memory. The
SysMMU (0x131C_0000) and the S2MPU (0x131F_0000) in front of it are off when
gen starts, and then nothing limits where. The driver above keeps
its buffers in one 16 MiB pool, which catches driver bugs but does not hold
back the chip's firmware, which parses frames from strangers.

So gen programs the S2MPU first ([kernel/src/zuma_s2mpu.rs](../kernel/src/zuma_s2mpu.rs)):
the chip reaches one 8 MiB pool and nothing else, and bus mastering is
refused unless the hardware, read back, says so. Google's register layout is
in `pkvm-s2mpu/common/kvm_s2mpu.h`. The rule itself is proved
([verification.md](verification.md)) and was tried on the phone
([hardware.md](hardware.md#board-notes)).

The storage controller is behind the same S2MPU. gen shuts it out along with
everything else, so **Wi-Fi and an Android guest exclude each other for
now**: the guest's disk is on the storage. gen refuses to start the chip
while a guest runs, and the storage is out of reach from then until a
restart.

## 1. Windows

The chip has three 64-bit BARs. The driver uses two (`pcie.c:2531`):

- **BAR 0, registers.** Its first 4 KiB show the piece of the chip's
  internal bus (the backplane) named in configuration register 0x80
  (`pcie.c:132`, `2603`). The PCIe core's own registers are always at
  +0x2000 (`pcie.c:141`).
- **BAR 2, memory** (the driver calls it BAR 1). It shows the backplane from
  the address in configuration register 0x84. If the chip's RAM ends beyond
  the BAR, the window has to move (`pcie.c:582-634`, `3227`).

Their sizes have to be measured first: the PCIe memory window is only
0x6000_0000 to 0x60FE_FFFF.

## 2. Power domains, before the first backplane access

Parts of the chip are off until the host asks, and reading one that is off
gives 0xffffffff (`pcie.c:862-924`):

1. In the PCIe core's register 0x1E8, set the request bits (domain << 8) for
   domains 0, 1, 2, 3, 4 and 6; wait up to 15 ms for the status bits
   (domain << 16).
2. Request domain 1 again through its second copy, 0xA0C. Without it the
   ARM does not start from cold.
3. Set bits 0x300 of configuration register 0x88, so that accesses through
   the BARs are coherent with the ARM's cache (`pcie.c:927`).

A reset of the chip drops all three, so they are done again after it.

## 3. The cores (NCI)

Older Broadcom chips list their cores in a format called AI. This one uses
NCI ("Booker"), which upstream brcmfmac cannot read. Chip ID register:
backplane 0x1800_0000, where bits 31:28 say 6 for NCI (`chip.c:24`, `1298`).

The scan (`chip.c:1194-1290`; bit fields `chip.c:234-270`):

1. Chipcommon's `eromptr` gives EROM2, a list of interfaces grouped by
   core. EROM1 is at EROM2 & ~0xfff, and the OOB router at EROM2 & ~0x1fff.
2. The second word of a core's first interface points into one of those two,
   at a word with the core's ID (bits 11:0; add 0x800 below 0xff) and
   revision (19:12), then one with its number of interfaces (15:12).
3. Each interface is 8 bytes, and a slave interface is followed by its
   address ranges. The core's registers are at the first range of its APB
   interface (bus IDs 2 to 8).
4. The first interface on bus ID 0 is the core's wrapper.
5. Cores listed in the OOB router have a control word at +8, which holds the
   clock, reset and CPU-halt bits that AI chips keep in the wrapper.
6. Interfaces several cores share must never be reset (`chip.c:1173`).

Resetting a core is setting and clearing bit 0 of +0x140 in each of its own
interfaces, with the clock bits of the control word set around it
(`chip.c:559-647`).

## 4. Reset and halt

1. Halt the ARM (a Cortex-A7): put it through a reset with the CPU-halt bit
   set (`chip.c:1405`, `1695`).
2. Reset the chip with a function level reset, not the watchdog: set it in
   the PCIe device control register, wait 70 ms, clear it, then wait for bit
   13 of configuration register 0x88 to clear (`pcie.c:943-996`).
   Configuration space has to be saved and restored around it.
3. Power domains again (step 2 above), then halt again (`chip.c:1392-1399`).

## 5. Firmware

RAM starts at 0x2a_0000 (`chip.c:933`). Its size is the sum of the SYSMEM
core's RAM banks, which come after the ROM banks (`chip.c:810-855`), unless
the firmware file says otherwise: "SMAR" at offset 0x6c, then the size
(`pcie.c:2209`).

What is written, all through BAR 2 (`pcie.c:2406-2464`):

| Where | What |
|---|---|
| start of RAM | the firmware file |
| last 4 bytes of RAM | 0 |
| ending at the end of RAM | the NVRAM settings, packed, ending in a length word (`firmware.c:395-446`) |
| just below | 8 bytes: length 0x100 and the magic 0xfeedc0de |
| just below | 256 random bytes |

The length word covers the last 4 bytes, so it is also what the driver
compares with later. gen has a good source for the random bytes, the secure
monitor's.

The files are the phone owner's own, from the stock image, and never go into
this repository: `fw_bcmdhd.bin_4398_d0`, `bcmdhd.cal_*` (which one depends on
the phone's SKU), and for later `bcmdhd_clm.blob_4398_d0` and
`bcmdhd_txcap.blob_4398_d0`. The host would hand them over the debug bridge,
as it does the camera tables.

## 6. Start

1. Write the firmware's first word (its reset vector) to backplane address 0
   (`pcie.c:2674`).
2. Clear the ARM's CPU-halt bit. Do not reset the ARM again: a second
   download would then not start (`chip.c:1708-1727`).
3. Poll the PCIe core's mailbox interrupt register (0xC30) until it is
   neither 0 nor 0xffffffff, up to 5 s, and write the value back
   (`pcie.c:2484-2503`). The firmware puts an interim address in the last
   word of RAM before this, so reading it earlier gives a wrong one.
4. The last word of RAM is now the address of the shared area. Check that it
   changed and lies in RAM (`pcie.c:2504-2524`).

Reaching this point proves the firmware runs, and needs no bus mastering in
the driver's own steps. Whether this firmware reaches it with bus mastering
off is not known.

## 7. Shared area

Offsets from that address (`pcie.c:249-287`, `2255-2349`):

| Offset | What |
|---|---|
| 0 | flags; the low byte is the version (9 here) |
| 20 | the firmware's console, its log: worth reading first |
| 34, 36 | receive buffers to post, data offset |
| 40, 44 | mailbox words, to and from the chip |
| 48 | ring information |
| 52, 56 | scratch buffer: length, address |
| 80 | second flags |
| 84 | what the host can do, written by the host |
| 128 | address of a status block; its bytes must be 1, then 2 (`pcie.c:2232`) |
| 133 | one byte the host sets to 0 |

Flags that change what the driver does: 0x10000 indices in host memory,
0x100000 two bytes each, 0x20000 and 0x40000 completion checks (step 8),
0x2000000 mailbox words instead of messages, 0x10000000 "tell me when the
host is ready", 0x80000000 second set of doorbell registers.

## 8. Rings

From here the chip reads and writes gen's memory.

Five common rings, then up to 512 for sending (`msgbuf.h:10-24`):

| Ring | Items | Bytes each |
|---|---|---|
| control, to the chip | 64 | 40 |
| receive buffers, to the chip | 1024 | 32 |
| control done | 64 | 24 |
| sent | 1024 | 24 |
| received | 1024 | 40 |

1. The ring information (`pcie.c:459`) has the address of the ring table in
   the chip's RAM and the numbers of rings. For each common ring write its
   address (+8), number of items (+4) and item size (+6) into a 16-byte
   entry (`pcie.c:1626`).
2. The read and write indices go in host memory when the flags allow it;
   write the four addresses back into the ring information
   (`pcie.c:1831-1873`).
3. Give the chip an 8-byte scratch buffer and the host's abilities: the
   version, 0x400, 0x1000 and 0x800000 (`pcie.c:1968`, `1984`).
4. Write 0x12345678 to the second doorbell, "host ready", before the first
   message (`pcie.c:1333`, `2973`).
5. Post receive, event and reply buffers (`msgbuf.c:1914-1927`), then send
   commands: a 40-byte message on the control ring, the command itself in a
   buffer, and a ring of the first doorbell (0x140, or 0xA20 when the flags
   have 0x80000000) (`msgbuf.c:489`).

Three rules the firmware enforces:

- Messages to the chip carry a sequence number modulo 253, starting at 1
  (`msgbuf.c:83-88`).
- Buffer numbers for events and replies must be the lowest ones; a large one
  stops the firmware (`msgbuf.c:384-392`).
- A completion can be announced before it has arrived. Wait until its
  sequence number is the expected one and, with flag 0x40000, the XOR of its
  words is 0 (`msgbuf.c:1527-1571`).

After that: load the CLM (regulatory) file in pieces, read `ver` and
`cur_etheraddr`, set the event mask with `event_msgs_ext`, and scan
(`common.c:177`, `279`, `364`; `fweh.c:433-506`). The handshake with the
access point (WPA) stays with the host, as this firmware's own refuses the
key (`feature.c`, the pull request's change to `brcmf_feat_attach`).

## Stopping

The chip's always-on part remembers a running firmware across WL_REG_ON and
a function level reset, and a new download then does not start. Before
letting go, if bit 0x40000 of the second flags is set, write 0xdead0002 to
the PCIe core's register 0x174 and wait 100 ms (`pcie.c:2369-2404`). A
restart of the phone also clears it.

## What upstream lacks

Compared with Linux's master at `c912c0c963de`, which stops at version 7 of
the shared area. "PR" is new in #187; "fork" was already in omamobile's tree
for the Pixel 7 Pro's BCM4389.

| What | From |
|---|---|
| NCI core scan and reset, RAM base, chip ID | PR |
| waiting for the boot interrupt | PR |
| shared area version 9 and its status block | PR |
| completion checks, low buffer numbers | PR |
| the trap before letting go | PR |
| `event_msgs_ext`, newer scan and BSS layouts | PR |
| power domains, coherent BARs, function level reset | fork; PR adds this chip's domains |
| moving memory window, 64-bit addresses | fork |
| early "host ready", before the first message | PR |
| host abilities | fork |
| mailbox data as messages, doorbells without the second set | fork |
| polling the rings after an interrupt | fork |

## The order for gen

1. Size the BARs and place them. Read the chip ID through BAR 0.
   One access at a time: on the Pixel 8 Pro, a read of BAR 0 while the chip
   was in a bad state hung the phone.
2. Power domains, core scan, RAM size: reads only, apart from the requests.
3. S2MPU: a pool for the chip, the flash's buffers if they pass through it,
   nothing else.
4. Reset, firmware, start; read the firmware's console.
5. Rings, `ver` and the MAC address.
6. CLM, a scan, then joining a network and the link to `nic.rs`.
