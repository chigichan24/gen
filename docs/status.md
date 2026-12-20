# Status

What gen can do, where it runs, and what comes next. The design is in
[concepts.md](concepts.md); how to run it is in [running.md](running.md).

## What works where

| | QEMU `virt` | Pixel 8 | Browser demo |
| --- | --- | --- | --- |
| Boot, MMU, timer, interrupts (GICv2 and GICv3) | yes | yes | not needed |
| A2UI screens drawn by gen's renderer | virtio-gpu | the panel the bootloader leaves lit | canvas |
| Input | virtio-input, serial console | touch screen, volume and power keys | mouse, keyboard |
| Generator and model backend | host bridge over virtio-console | host bridge over USB (adb) | in the page |
| Generated screens (a tap counter generated from a tap) | yes | yes | yes |
| Function fault: Cells generated, test-run, repaired, registered | yes | same code, not yet tried on the phone | yes (Cells interpreted) |
| Store: Cells and the last screen survive a reboot | virtio-blk | not yet (no storage driver) | localStorage |
| Per-language CJK glyphs | yes | yes | yes |
| Permissions held by the user, gen's own prompt screens | yes | same code, not yet tried | no |
| Proof-carrying Cells (Lean) and contracts | yes | not tried | no |
| Debug bridge (adb: screenshots, taps, memory, reboot) | TCP | USB | no |
| EL2 hypervisor and guest VMs | Linux and Android guests | Linux guest (busybox, 3 GiB) with its provider | no |
| AppFunctions of real apps (external provider) | host process or Android guest | not yet | no |

Every part above is checked without a phone: `tools/conformance.py`
(A2UI and AppFunctions conformance, providers), `tools/kani_check.py`
(isolation proofs for every board's memory layout), `tools/boot_check.py`
(boots in many QEMU configurations, including the phone's display and
boot paths) and the `verify/` tests. See [verification.md](verification.md)
and [compatibility.md](compatibility.md).

## Not done yet

- **Android on the Pixel 8.** The Android guest boots to completion under
  gen on QEMU and answers AppFunctions calls, but QEMU emulates every
  instruction, so a boot takes about half an hour. The phone does this in
  hardware. A small Linux guest already runs there, with the Armv9 CPU
  features handled and 3 GiB of guest RAM, and reads a partition of the
  phone's UFS storage as its disk (read-only, about 0.5 MB/s so far). Left:
  a faster storage link, the Android images on the phone, and booting
  them ([hypervisor.md](hypervisor.md#real-hardware)).
- **A model on the device.** Today the model runs on a computer: Claude,
  a deterministic fake for tests, or a person or isolated agent writing
  each answer by hand. The model backend is one small interface so an
  on-device model can replace it.
- **The rest of a phone**, each built when something needs it: storage on
  the Pixel 8 (so its Cells persist), typing on the phone, a clock, the
  network, more than one CPU core.
- **Provenance in the Store**: which Intent and which model made each Cell.
- **Wider compatibility**: client-side validation functions of A2UI
  (the `validation_result` suite), and discovery across gen's and apps'
  Functions together (level F3 in [compatibility.md](compatibility.md)).

## How gen got here

gen was built in small steps, each ending with something visible on QEMU:
boot; exception vectors, timer and MMU; a first Cell at EL0; Functions;
A2UI surfaces; the Generator; the function fault; the Store; proofs; calls
to existing apps; then real hardware. The commit history has the details.
