# gen

gen is an experimental operating system for phones that ships almost
nothing. It has no apps and no app store. When you ask for something, it
generates the screen and the code that moment needs, keeps what proved
useful, and lets the rest go.

It is a new kernel written from scratch in Rust for AArch64. It runs on
QEMU and on a real Google Pixel 8, and its core also runs in your browser.

**[Try it in your browser](https://gen-mobile.github.io/gen/)** ·
**[Learn how it works](https://gen-mobile.github.io/gen/learn/)**

| On a Pixel 8 | Generated on demand | Japanese and Chinese glyphs, side by side |
| --- | --- | --- |
| ![gen's home screen on a Pixel 8](docs/images/pixel8-home.jpg) | ![A tap counter the model generated](docs/images/counter.png) | ![The same characters in ja, zh-Hans, zh-Hant and ko](docs/images/han-unification.png) |

## The idea

If everything beyond a small core is built only when it is needed, the
system stays minimal by construction, and over time it holds exactly what
its user needed.

gen does not invent its own formats. Two existing, declarative standards
are its native interfaces:

- **Screens are [A2UI](https://github.com/google/A2UI) surfaces.** A model
  describes UI as JSON built from a known catalog of components, and gen's
  own renderer draws it. Generated code never draws pixels.
- **Capabilities are [Android AppFunctions](https://developer.android.com/ai/appfunctions).**
  Everything the system can do is a typed, described Function with an id
  such as `clock#now`.

When the model calls a Function that does not exist, the call
**faults**, the way a missing page faults in a classic kernel. gen then has
the model write a **Cell**, a small native AArch64 program, test-runs it
unprivileged, registers it and retries the call. That is how a system that
starts empty still does what you ask.

## What gen does today

- **Generates apps as you use it.** A tap or a typed line goes to the
  Generator, which asks a model for the next screen. Missing Functions are
  generated as Cells, checked in a test run, repaired by the model when
  they fail, and kept on disk across reboots. Unused Cells are evicted.
- **Runs on a real phone.** On a Pixel 8, gen boots with `fastboot boot`
  (nothing is written to the phone), draws on the panel, reads the touch
  screen and the keys, and talks to a Mac over USB. A tap on the phone has
  generated a working app there.
- **Lets an agent test it alone.** gen speaks the adb protocol, so a host
  (or Claude) can take screenshots, tap, type, read memory and reboot the
  phone into the bootloader, then boot a new build, with nobody touching
  the phone.
- **Keeps generated code in a box.** A Cell runs at EL0 in its own memory
  window and reaches the kernel only through three system calls. The
  isolation rules are proved for every input with Kani.
- **Can prove what a Cell does.** For a Function with a specification, the
  model must hand in a Lean proof with its code, and you can confirm what
  "correct" means on a screen before the Cell is accepted.
- **Leaves permissions to you.** Apps run only after you allow them, on a
  screen that gen draws itself and the model cannot imitate.
- **Calls real Android apps.** gen's hypervisor runs Android as an isolated
  guest VM, and gen calls the AppFunctions of the apps inside it, so a
  Function an installed app already offers is called instead of generated.
  This works on QEMU today.
- **Speaks HTTPS and nothing else.** gen can reach the web, but only over
  TLS 1.3 with a verified certificate, only to servers you allowed one by
  one, and there is no plaintext HTTP to fall back to. This works on QEMU,
  and on a Pixel 8 over its own Wi-Fi.
- **Gets Chinese, Japanese and Korean right.** Each language is drawn with
  its own glyphs for unified Han characters.
- **Stays compatible.** The A2UI project's conformance suites and
  Android's AppFunctions golden files are run against the kernel on every
  push.

## Where it is going

- **Android on the phone.** The Android guest boots under gen on QEMU; the
  next step is the same on the Pixel 8 ([plan](docs/hypervisor.md#real-hardware)).
- **A model on the device.** gen can run a small model on its own cores
  ([llm.md](docs/llm.md)); it works on the Pixel 8, alone and offline. It
  writes screens and calls Functions. New Cells still come from a larger
  model on a computer.
- **Voice first.** gen is meant to be talked to: its own model hears the
  user on the device ([voice.md](docs/voice.md)). This works on QEMU; on the
  phone it still needs trying, and a driver for the microphones.
- **Standing on its own.** Typing on the phone and the rest
  of what a phone needs, each built when something needs it.

## Running it

In a browser: open the [demo](https://gen-mobile.github.io/gen/). The
kernel's Generator, Store and renderer run there as WebAssembly, and Cells
run as AArch64 machine code under the same isolation rules.

On QEMU (needs Rust with the `aarch64-unknown-none` target and
`qemu-system-aarch64`):

```sh
cargo build --manifest-path kernel/Cargo.toml
tools/qemu.py --model fake --tap 180,204 --screenshot screen.png
```

On a Pixel 8: see [docs/hardware.md](docs/hardware.md).

## Documentation

| Read | For |
| --- | --- |
| [docs/concepts.md](docs/concepts.md) | The design: Intent, Surface, Function, Catalog, Cell, Generator, Store |
| [docs/running.md](docs/running.md) | Every way to run gen on QEMU, with what to expect |
| [docs/status.md](docs/status.md) | What works where, and what is next |
| [docs/hardware.md](docs/hardware.md) | Running gen on a Pixel 8 |
| [docs/debug-bridge.md](docs/debug-bridge.md) | Driving gen from a host with `adb` |
| [docs/verification.md](docs/verification.md) | Kani isolation proofs, proof-carrying Cells, contracts |
| [docs/compatibility.md](docs/compatibility.md) | What compatibility with A2UI and AppFunctions means, and the conformance harness |
| [docs/providers.md](docs/providers.md) | Calling the AppFunctions of existing apps |
| [docs/camera.md](docs/camera.md) | The camera Functions, photos on screen, and frame sources ([gen-camera](https://github.com/gen-mobile/gen-camera)) |
| [docs/voice.md](docs/voice.md) | Talking to gen: the button, the model's ears, and sound sources ([gen-mic](https://github.com/gen-mobile/gen-mic)) |
| [docs/anticipation.md](docs/anticipation.md) | Intents gen proposes before the user asks: from notifications now, the user's own state later |
| [docs/registry.md](docs/registry.md) | Function registries: publish what a device generated, pull it elsewhere, Lean-checked |
| [docs/network.md](docs/network.md) | HTTPS only: how that is enforced, asked about and checked |
| [docs/wifi.md](docs/wifi.md) | The Pixel 8's Wi-Fi chip: how gen starts it, joins a network and confines it |
| [docs/hypervisor.md](docs/hypervisor.md) | gen's EL2 hypervisor and the Android guest |
| [docs/text.md](docs/text.md) | Text, fonts and per-language glyphs |
| [docs/prior-art.md](docs/prior-art.md) | The research behind the design, and what was adopted or rejected |

The Android guest images and the bridge that calls AppFunctions inside
Android live in [gen-AppFunctions](https://github.com/gen-mobile/gen-AppFunctions).
The network's parts that need no hardware are crates of their own:
[gen-https](https://github.com/gen-mobile/gen-https) and
[gen-wifi](https://github.com/gen-mobile/gen-wifi).
The demo site is built from [site/](site/) by `site/build.sh`.

## License

Apache License 2.0. See [LICENSE](LICENSE).
