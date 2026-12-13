# gen

A mobile operating system that ships almost nothing and generates what the
user needs at the moment they need it.

- Screens are [A2UI](https://github.com/google/A2UI) surfaces.
- Capabilities are [AppFunctions](https://developer.android.com/ai/appfunctions)-shaped Functions.
- When a needed Function does not exist, the call faults and the system
  generates an isolated program, a Cell, to implement it.

Read [docs/concepts.md](docs/concepts.md) for the design,
[docs/roadmap.md](docs/roadmap.md) for the plan, and
[docs/compatibility.md](docs/compatibility.md) for what compatibility with
A2UI and Android AppFunctions means and how it is checked
(`tools/conformance.py`).

## Status

Roadmap steps 0 to 7 are done. On QEMU `virt` (AArch64) the kernel draws A2UI
surfaces on virtio-gpu and sends every tap or typed line to the Generator,
which asks a model for the next screen through a swappable model backend.
When the model calls a Function that does not exist, the call faults: the
Generator has a Cell written, assembled, test-run at EL0 and registered, then
retries the call. Generated Cells and the last screen are kept on a
virtio-blk disk, so they survive a reboot; Cells nobody uses are evicted.

![The home surface](docs/images/home-surface.png)

```sh
cargo build --manifest-path kernel/Cargo.toml
tools/qemu.py --model fake --tap 180,264 --screenshot screen.png
```

See [docs/roadmap.md](docs/roadmap.md#running-the-kernel) for more ways to run it.

## License

Apache License 2.0. See [LICENSE](LICENSE).
