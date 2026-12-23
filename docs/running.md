# Running gen

gen runs on QEMU's AArch64 `virt` machine, on a Pixel 8
([hardware.md](hardware.md)) and, in part, in a browser (the
[demo](https://gen-mobile.github.io/gen/), built from `site/`). This page
is about QEMU.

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

# The model that runs inside gen itself (docs/llm.md; very slow in QEMU).
tools/fetch_model.py model.gguf
tools/qemu.py --local-model model.gguf --control tmp/ctl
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

## More

- Drive gen from the host with `adb` (screenshots, taps, typing, memory):
  add `--bridge 5555`; see [debug-bridge.md](debug-bridge.md).
- Call the AppFunctions of a fake notes app: `--provider stub`; of real
  apps in an Android guest: [providers.md](providers.md) and
  [hypervisor.md](hypervisor.md).
- Open a web page: `--network user`, then type
  "https://example.com/ を読んで" (fake model) and allow the server:
  [network.md](network.md).
- Take a photo: `--camera stub` gives gen a test-card camera; type
  "写真を撮って" (fake model), allow the camera, and the photo is on screen.
  Real pictures come from a gen-camera frame source: [camera.md](camera.md).
- Talk to it: `--mic SOCKET` with a gen-mic sound source puts a button to
  talk at the bottom of the screen: [voice.md](voice.md).
- Let gen propose an Intent from a notification: with `--bridge 5555`,
  `adb shell notify 冷蔵庫 牛乳が残りわずかです`, allow, and tap the proposal;
  see [anticipation.md](anticipation.md).
- Check compatibility: `tools/conformance.py`
  ([compatibility.md](compatibility.md)).
- Run the proofs: `tools/kani_check.py` and the Lean checks
  ([verification.md](verification.md)).

## Assembling Cells

Assembling needs `clang` (or `aarch64-linux-gnu-as`) on the host. The
assembler sits behind its own kernel interface (`Toolchain`) so it can move
on-device later.

## Boot log

Expected serial output at the start of a boot:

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
