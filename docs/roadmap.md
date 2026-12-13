# Roadmap

Each step runs on QEMU's AArch64 `virt` machine and ends with something you
can see. Real hardware comes after the concepts hold up.

| Step | Goal | Done when |
| --- | --- | --- |
| 0 | Boot | The kernel prints over the UART and exits. **Done.** |
| 1 | Kernel basics | Exception vectors, timer interrupt, heap, MMU with separate kernel and user mappings |
| 2 | First Cell | A hand-written program runs at EL0 and reaches the kernel only through the Cell system calls |
| 3 | Functions | A registry of AppFunctions-shaped descriptors; a Cell calls a device Function (`clock#now`) |
| 4 | Surfaces | An A2UI 1.0 subset (`createSurface`, `updateComponents`, `updateDataModel`) drawn on virtio-gpu; virtio-input sends back `action` |
| 5 | Generator | Intents go to a model over virtio-net; it returns A2UI and Function calls |
| 6 | Function fault | A call to a missing Function makes the Generator write a Cell, which is checked, registered and retried |
| 7 | Store | Cells and data models survive a reboot on virtio-blk; unused Cells are evicted |

## Running step 0

Requirements: Rust (stable) with the `aarch64-unknown-none` target, and
`qemu-system-aarch64`.

```sh
cd kernel
cargo run
```

Expected output:

```
gen: hello from the kernel
gen: running at EL1
gen: nothing is installed; everything will be generated on demand
```
