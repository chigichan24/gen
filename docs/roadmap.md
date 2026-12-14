# Roadmap

Each step runs on QEMU's AArch64 `virt` machine and ends with something you
can see. Real hardware comes after the concepts hold up (step 10).

| Step | Goal | Done when |
| --- | --- | --- |
| 0 | Boot | The kernel prints over the UART and exits. **Done.** |
| 1 | Kernel basics | Exception vectors, timer interrupt, heap, MMU with separate kernel and user mappings. **Done.** |
| 2 | First Cell | A hand-written program runs at EL0 and reaches the kernel only through the Cell system calls. **Done.** |
| 3 | Functions | A registry of AppFunctions-shaped descriptors; a Cell calls a device Function (`clock#now`). **Done.** |
| 4 | Surfaces | An A2UI 1.0 subset (`createSurface`, `updateComponents`, `updateDataModel`) drawn on virtio-gpu; virtio-input sends back `action`. **Done.** |
| 5 | Generator | Intents go through the model backend; it returns A2UI and Function calls. **Done** with a host bridge over virtio-console (fake and Claude backends). |
| 6 | Function fault | A call to a missing Function makes the Generator write a Cell, which is checked, registered and retried. **Done:** a failed test run goes back to the model for repair. |
| 7 | Store | Cells and data models survive a reboot on virtio-blk; unused Cells are evicted. **Done:** the Store keeps Cells with their usage and the last screen; provenance (which Intent made a Cell) is not stored yet. |
| 8 | Verification | The isolation rules are model-checked, and a Function with a spec is generated only with a Lean proof. **Done:** 11 Kani harnesses over `kernel/src/isolation.rs`; proof-carrying Cells for `money#split` (see [verification.md](verification.md)). |
| 9 | Existing apps | gen calls the real AppFunctions of installed APKs through an optional external provider, and works alone without one ([providers.md](providers.md)). **In progress:** the `gen-provider/1` protocol, the kernel side and a stub provider are done and checked by `tools/conformance.py`; the Android bridge is being built in [gen-AppFunctions](https://github.com/chigichan24/gen-AppFunctions). An Android guest under gen's own hypervisor is a later stage. |
| 10 | Real hardware | gen boots on a phone and can be operated there ([hardware.md](hardware.md)). **In progress:** boards for the Pixel 8 (main target: enters at EL2, so gen's hypervisor runs) and the Pixel 4 (GICv3, board timer, bootloader framebuffer, on-screen log, device-tree memory check, boot as a raw Image from any address, `fastboot boot` images for boot header v4 and v2) are built and checked on QEMU and in emulators. gen boots to its home surface on a real Pixel 8 (2026-12-14); the Pixel 4 is not yet tried. Touch and buttons are next. |

## Running the kernel

Requirements: Rust (stable) with the `aarch64-unknown-none` target, and
`qemu-system-aarch64`.

```sh
cd kernel
cargo run
```

`cargo run` boots without a model; quit QEMU with `Ctrl-A X`. To use the
Generator, run through `tools/qemu.py`, which also starts the host side of
the model backend (`tools/model_bridge.py`):

```sh
cargo build --manifest-path kernel/Cargo.toml

# A deterministic fake model, no network: tap "Count my taps", then "Tap" twice.
tools/qemu.py --model fake --tap 180,204 --tap 180,136 --tap 180,136 --screenshot s.png

# Claude (needs `pip install anthropic` and `ant auth login` or ANTHROPIC_API_KEY).
# Type intents on the serial console and press Enter.
tools/qemu.py --model anthropic --interactive

# Be the model yourself: each request lands in tmp/manual/request-NNN.json and
# waits for tmp/manual/response-NNN.txt. Drive the device by appending
# commands (type, tap X,Y, screenshot PATH, sleep S, quit) to tmp/ctl.
tools/qemu.py --model manual --control tmp/ctl --disk tmp/gen.img
```

| Home (static) | After "Count my taps" and two taps | After typing "roll a die" |
| --- | --- | --- |
| ![Home](images/home-surface.png) | ![Counter](images/counter.png) | ![Dice](images/dice.png) |
| **After tapping "買い物リストを作って"** | **After typing "漢字"** | |
| ![Shopping list](images/shopping.png) | ![Han unification](images/han-unification.png) | |

Text is UTF-8 throughout, and CJK text is drawn with the glyphs of its
language (Japanese, Simplified or Traditional Chinese, Korean); see
[text.md](text.md).

Typing "roll a die" shows a function fault. `dice#roll` does not exist, so
the Generator asks the model for a Cell, assembles it on the host, and test
runs it. The fake model's first Cell reads kernel memory on purpose; the
fault goes back to the model, and the second Cell passes and is registered:

```
gen: model calls dice#roll {}
gen: function fault: dice#roll does not exist, generating a Cell
gen: Cell attempt 1 for dice#roll failed: test run faulted: exception class 0x24 at 0x47e00040 (offset 0x40 into the Cell), address 0x40080000
gen: Cell for dice#roll passed its test run: {"value":1} (150 bytes of code)
```

With `--disk`, what was generated survives a reboot. Run "roll a die" once,
then boot again with the same disk: the dice screen comes back, and "Roll
again" uses the stored Cell with no function fault:

```sh
tools/qemu.py --model fake --disk tmp/gen.img --type "roll a die"
tools/qemu.py --model fake --disk tmp/gen.img --tap 180,173
```

```
gen: store: loaded 1 generated Cells
gen: store: restored the last screen
gen: model calls dice#roll {}
```

The Store keeps at most 32 generated Cells. On each save the least recently
used ones beyond that are evicted; a later call brings them back through a
function fault.

Assembling needs `clang` (or `aarch64-linux-gnu-as`) on the host. The
assembler sits behind its own kernel interface (`Toolchain`) so it can move
on-device later.

Expected serial output:

```
gen: hello from the kernel
gen: running at EL1
gen: MMU on, user window 0x47e00000 (2048 KiB)
gen:   0x009000000 -> 0x009000000
gen:   0x040080000 -> 0x040080000
gen:   0x047e00000 -> 0x047e00000
gen:   0x080000000 -> unmapped
gen: breakpoint #42 at 0x..., resuming
gen: timer ticked 3 times at 10 Hz
gen: heap works: ["clock#now"] (112 bytes used)
gen: running Cell 'hello'
cell: hello from EL0
gen: -> exited with 7
gen: running Cell 'snoop'
cell: the kernel refused a buffer outside this Cell
gen: -> faulted: exception class 0x24 at 0x47e00028, address 0x40080000
gen: function clock#now (0 params, returns Object): Returns the time since boot. ...
gen: running Cell 'clock' with grants [clock#now, weather#today]
cell: {"uptimeMs":300}
cell: contacts#list: not granted to this Cell
cell: weather#today: granted but does not exist yet
gen: -> exited with 0
gen: display ready, touch ready
gen: nothing is installed; everything will be generated on demand
gen: model backend: host bridge
action: {"action":{"context":{"text":"Count my taps"},"name":"suggestion",...},"version":"1.0"}
action: {"action":{"context":{"count":0},"name":"increment",...},"version":"1.0"}
```
