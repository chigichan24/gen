# Roadmap

Each step runs on QEMU's AArch64 `virt` machine and ends with something you
can see. Real hardware comes after the concepts hold up.

| Step | Goal | Done when |
| --- | --- | --- |
| 0 | Boot | The kernel prints over the UART and exits. **Done.** |
| 1 | Kernel basics | Exception vectors, timer interrupt, heap, MMU with separate kernel and user mappings. **Done.** |
| 2 | First Cell | A hand-written program runs at EL0 and reaches the kernel only through the Cell system calls. **Done.** |
| 3 | Functions | A registry of AppFunctions-shaped descriptors; a Cell calls a device Function (`clock#now`). **Done.** |
| 4 | Surfaces | An A2UI 1.0 subset (`createSurface`, `updateComponents`, `updateDataModel`) drawn on virtio-gpu; virtio-input sends back `action`. **Done.** |
| 5 | Generator | Intents go through the model backend (remote first, over virtio-net); it returns A2UI and Function calls |
| 6 | Function fault | A call to a missing Function makes the Generator write a Cell, which is checked, registered and retried |
| 7 | Store | Cells and data models survive a reboot on virtio-blk; unused Cells are evicted |

## Running the kernel

Requirements: Rust (stable) with the `aarch64-unknown-none` target, and
`qemu-system-aarch64`.

```sh
cd kernel
cargo run
```

`cargo run` keeps running (the kernel is an OS now); quit QEMU with
`Ctrl-A X`. To see the screen and tap it from a script:

```sh
cargo build --manifest-path kernel/Cargo.toml
tools/qemu.py --tap 180,220 --screenshot screen.png
```

![The home surface after two taps](images/home-surface.png)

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
action: {"action":{"context":{"count":0},"name":"increment",...},"version":"1.0"}
```
