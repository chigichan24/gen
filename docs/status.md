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
| The model on the device ([llm.md](llm.md)) | yes, slowly (emulated) | yes, about 5 s for a screen (2026-12-23) | no |
| Talking to gen ([voice.md](voice.md)) | yes, with a gen-mic sound source | yes, with a sound source; the phone's own microphone listens, not yet tried with speech | no |
| Generated screens (a tap counter generated from a tap) | yes | yes | yes |
| Function fault: Cells generated, test-run, repaired, registered | yes | same code, not yet tried on the phone | yes (Cells interpreted) |
| Store: Cells and the last screen survive a reboot | virtio-blk | not yet (UFS works; no Store partition yet) | localStorage |
| Per-language CJK glyphs | yes | yes | yes |
| Permissions held by the user, gen's own prompt screens | yes | yes (an Android app's Function) | no |
| Proof-carrying Cells (Lean) and contracts | yes | not tried | no |
| Debug bridge (adb: screenshots, taps, memory, reboot) | TCP | USB | no |
| EL2 hypervisor and guest VMs | Linux and Android guests | Linux and Android guests (3 GiB; Android's disk on the phone's userdata) | no |
| Function registries: pull signed, Lean-checked Functions ([registry.md](registry.md)) | over gen's own network, or the host bridge | over its own Wi-Fi; Lean on the host re-checks the proof | no |
| Anticipation: Intents proposed from notifications ([anticipation.md](anticipation.md)) | yes (debug bridge, stub provider's apps) | yes (Android guest apps' notifications, 2026-12-22) | no |
| Network: HTTPS and nothing else ([network.md](network.md), [wifi.md](wifi.md)) | yes | over its own Wi-Fi (WPA2), or a USB cable | no |
| AppFunctions of real apps (external provider) | host process or Android guest | Android guest (sample notes app) | no |

Every part above is checked without a phone: `tools/conformance.py`
(A2UI and AppFunctions conformance, providers), `tools/kani_check.py`
(isolation proofs for every board's memory layout), `tools/boot_check.py`
(boots in many QEMU configurations, including the phone's display and
boot paths) and the `verify/` tests. See [verification.md](verification.md)
and [compatibility.md](compatibility.md).

## Not done yet

- **More from the on-device model** ([llm.md](llm.md)): writing Cells, running
  beside an Android guest, and watching the temperature while it computes.
- **Voice without a computer** ([voice.md](voice.md)): the audio processor's
  firmware from the phone's own storage, and measuring real voices.
- **The rest of a phone**, each built when something needs it: storage on
  the Pixel 8 (so its Cells persist), typing on the phone.
- **Provenance in the Store**: which Intent and which model made each Cell.
- **Wider compatibility**: client-side validation functions of A2UI
  (the `validation_result` suite), and discovery across gen's and apps'
  Functions together (level F3 in [compatibility.md](compatibility.md)).

## How gen got here

gen was built in small steps, each ending with something visible on QEMU:
boot; exception vectors, timer and MMU; a first Cell at EL0; Functions;
A2UI surfaces; the Generator; the function fault; the Store; proofs; calls
to existing apps; then real hardware. The commit history has the details.
