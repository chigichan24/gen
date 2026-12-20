# gen

A mobile operating system that ships almost nothing and generates what the
user needs at the moment they need it.

- Screens are [A2UI](https://github.com/google/A2UI) surfaces.
- Capabilities are [AppFunctions](https://developer.android.com/ai/appfunctions)-shaped Functions.
- When a needed Function does not exist, the call faults and the system
  generates an isolated program, a Cell, to implement it.
- Existing Android apps can be used too: an optional external provider runs
  them in an isolated guest, and gen calls their AppFunctions where they
  exist ([docs/providers.md](docs/providers.md),
  [gen-AppFunctions](https://github.com/chigichan24/gen-AppFunctions)).

**[Try it in your browser](https://chigichan24.github.io/gen/):** the
kernel's Generator, Store and A2UI renderer compiled to WebAssembly, with
generated Cells run as AArch64 machine code under the kernel's isolation
rules. The site is built from [site/](site/) by `site/build.sh`.

Read [docs/concepts.md](docs/concepts.md) for the design,
[docs/roadmap.md](docs/roadmap.md) for the plan,
[docs/verification.md](docs/verification.md) for what is proved (Kani for
isolation, Lean proofs for generated Cells),
[docs/prior-art.md](docs/prior-art.md) for the research behind it, and
[docs/compatibility.md](docs/compatibility.md) for what compatibility with
A2UI and Android AppFunctions means and how it is checked
(`tools/conformance.py`), [docs/providers.md](docs/providers.md) for
how gen calls the AppFunctions of existing apps, and
[docs/hardware.md](docs/hardware.md) for running it on a phone (Pixel 8, Pixel 4), and
[docs/debug-bridge.md](docs/debug-bridge.md) for driving it from a host with
`adb` (screenshots, taps, memory) so an agent can test it unattended.

## Status

Roadmap steps 0 to 8 are done, and step 9 (existing apps) is in progress. On QEMU `virt` (AArch64) the kernel draws A2UI
surfaces on virtio-gpu and sends every tap or typed line to the Generator,
which asks a model for the next screen through a swappable model backend.
When the model calls a Function that does not exist, the call faults: the
Generator has a Cell written, assembled, test-run at EL0 and registered, then
retries the call. Generated Cells and the last screen are kept on a
virtio-blk disk, so they survive a reboot; Cells nobody uses are evicted.

| Home | Same characters in ja, zh-Hans, zh-Hant, ko |
| --- | --- |
| ![The home surface](docs/images/home-surface.png) | ![Han unification](docs/images/han-unification.png) |

Text is UTF-8 end to end, and Chinese, Japanese and Korean are first-class:
each locale is drawn with its own glyphs for unified Han characters. See
[docs/text.md](docs/text.md).

```sh
cargo build --manifest-path kernel/Cargo.toml
tools/qemu.py --model fake --tap 180,204 --screenshot screen.png
```

See [docs/roadmap.md](docs/roadmap.md#running-the-kernel) for more ways to run it.

## License

Apache License 2.0. See [LICENSE](LICENSE).
