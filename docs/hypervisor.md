# The hypervisor: running a guest under gen

Stage 3 of [providers.md](providers.md) puts the Android guest that holds
existing apps under gen itself: gen's kernel gains an EL2 hypervisor, the
way Android has AVF and pKVM, and runs the guest as an isolated virtual
machine. gen then needs nothing from a host, and the guest can reach
nothing in gen except the link gen gives it.

gen still works alone. Started at EL1 (QEMU without `virtualization=on`),
there is no hypervisor and nothing here runs.

## Shape

```
 EL0   Cells                          guest user space (Android apps)
 EL1   gen's kernel  <-- vm.rs -->    guest kernel (Linux)
         |   hvc #0      ^ exit             |  stage 2 (stage2.rs)
 EL2   hyp.rs: world switch only  <---------+
```

- **`hyp.rs` (EL2)** is assembly only and interprets nothing. On `hvc #0`
  from gen it saves all of gen's EL1 state (general, FP/SIMD and system
  registers), loads a guest's, and enters it with stage-2 translation on.
  When the guest traps, it saves the guest, restores gen exactly, and
  returns from gen's `hvc` with the reason. This is pKVM's split: the code
  at the highest privilege is small and does not parse guest input.
- **`vm.rs` (EL1)** is ordinary gen code. It decides what an exit means:
  emulates the guest's devices, answers PSCI, and stops a guest that does
  anything else. A guest never keeps the CPU: every physical interrupt,
  gen's timer tick included, exits to gen, and `Vm::run` takes a time
  budget.
- **`stage2.rs`** builds the guest's stage-2 tables. It is pure code with
  Kani harnesses, like `isolation.rs`.
- **`guest.rs`** boots a Linux guest from a guest bundle, writing a device
  tree (`fdt.rs`) that describes exactly the machine `vm.rs` emulates.

## The guest's machine

| Device | Guest address | How |
| --- | --- | --- |
| RAM, 256 MiB | `0x4000_0000` | stage 2 onto guest RAM |
| More RAM, 0 to 4 GiB | `0x8000_0000` | stage 2 onto high guest RAM, 1 GiB blocks: as many whole free GiBs as the board has after gen's (see Memory) |
| CPUs | one, or with GICv3 one more per worker core (`gen.vcpus=N` caps it), PSCI 1.0 over HVC | `vm.rs` answers PSCI: `CPU_ON` starts vCPU n on worker n-1, `SYSTEM_OFF` and vCPU 0's `CPU_OFF` stop the guest (see More than one core) |
| Timer | the virtual timer, PPI 11 (INTID 27) | the guest programs it directly; gen raises its interrupt once it expires, and waits for it when the guest idles (WFI) |
| GIC distributor | `0x0800_0000` | emulated in `vgic.rs` from trapped accesses |
| GIC redistributors (GICv3) | `0x080a_0000`, one per vCPU, `0x2_0000` apart | emulated in `vgic.rs` |
| GIC CPU interface | GICv2: `0x0801_0000`; GICv3: ICC system registers | the hardware's virtual CPU interface: GICv2's GICV frame mapped by stage 2, or GICv3's ICV registers. gen injects through list registers: GICv2's GICH frame directly, GICv3's ICH_LR registers through the guest's `Context`, which EL2 switches |
| UART (PL011) | `0x0900_0000`, SPI 1 | emulated; each line goes to gen's console as `guest: ...` |
| PCI host bridge | ECAM `0x3f00_0000` (bus 0), memory window `0x1000_0000..0x3eff_0000` | emulated in `vpci.rs` (`pci-host-ecam-generic`): config space and every BAR trap to gen. Slot n interrupts with INTA on SPI 3 + n (INTID 35 + n) |
| virtio console | PCI slot 0 | `vconsole.rs` behind virtio-pci (modern, one 16 KiB BAR, INTx): the provider link. Linux shows it as `/dev/hvc0` |
| virtio consoles | PCI slots 1 and 2 | two more `vconsole.rs` consoles whose lines gen reads as logs (`Vm::add_log_console`): `hvc1`, dropped, and `hvc2`, where Cuttlefish's init writes logcat; gen prints its warnings and errors and the system server's progress as `logcat: ...` |
| virtio block | PCI slot 3, if the host gave the guest a disk | `vblk.rs`: the host disk with id `gen-guest` (QEMU `serial=`), passed through request by request with gen's own driver. The Store never touches that disk |
| virtio GPU | PCI slot 4, with the disk (an Android guest) | `vgpu.rs`: 2D, one 720x1280 scanout, no 3D. gen answers every 2D command and shows nothing; Android needs `/dev/dri/card0` or its compositor aborts |

The guest's GIC is the same version as the host's, so the same guest
kernel runs on QEMU's GICv2 and on a GICv3 like a phone's (Tensor). A guest
SGI to itself (GICv2's GICD_SGIR, GICv3's trapped ICC_SGI1R_EL1) is raised
by gen. With GICv3, EL2 switches ICH_HCR, ICH_VMCR, ICH_AP0R0/AP1R0 and
four list registers, and turns the virtual interface off while gen runs;
`hyp_boot` checks there are at least four.

## More than one core

gen runs on one core: the boot core, or on the Pixel 8 the fastest one
(`bigcore.rs` moves it to the Cortex-X3 at boot). The other cores of the
largest capacity left (the Pixel 8's four Cortex-A715) become *workers*
(`smp.rs`): gen starts each with PSCI `CPU_ON` from EL2, and it sets up its
own EL2 (`hyp_boot`, its own EL2 stack), turns on its MMU with gen's tables
and waits in a mailbox for a job. `getprop gen.workers` lists them;
`gen.workers=N` limits them.

A guest's vCPU 0 runs on gen's core. When the guest starts another vCPU
(PSCI `CPU_ON`), its worker runs it (`vm::vcpu_main`) and handles there
what needs no device: WFI (sleeping on its own core), the virtual timer,
SGIs between vCPUs and ID registers. Every other exit (MMIO, PSCI) is
posted to gen's core, which is kicked with SGI 8 and handles it with that
vCPU's context swapped in (`Vm::serve`), so devices stay single-threaded
in gen. Device interrupts all go to vCPU 0. Each context has its own
`VMPIDR_EL2` (vCPU n has Aff0 n), and gen's own context gets the core's
real MPIDR, which gen's GIC code needs. EL2 keeps gen's context on the
core's EL2 stack while a guest runs, so every core can run one.

On the Pixel 8, Android with five vCPUs (X3 + four A715) is ready to be
called 69 s after `fastboot boot`, against 86 s with one (the same build;
later boot fixes brought it to 45 s, see Real hardware).
`tools/qemu.py --smp N --gic 3` and `tools/conformance.py --smp N` try it
on QEMU.

## Guest bundles

A guest is one file: an arm64 Linux `Image`, an optional initrd and a
command line, with a small header (format in `kernel/src/guest.rs`). QEMU
loads it into guest RAM (`tools/qemu.py --guest FILE`); gen checks the
header, lays the kernel, initrd and device tree out as Linux's arm64 boot
protocol asks, and starts it. Bundles are built in
[gen-AppFunctions](https://github.com/chigichan24/gen-AppFunctions)
(`guest/build.sh`), which also checks one boots under gen
(`tests/guest_boot.py`):

```sh
# in gen-AppFunctions (Ubuntu 24.04; see guest/build.sh for packages)
guest/build.sh
tests/guest_boot.py --gen ../gen --bundle guest/out/guest.bundle

# or by hand, in gen
tools/qemu.py --guest ../gen-AppFunctions/guest/out/guest.bundle --seconds 30
```

```
gen: booting the guest bundle: console=ttyAMA0 earlycon=pl011,0x9000000
guest: [    0.000000] Booting Linux on physical CPU 0x0000000000 [0x410fd083]
guest: [    0.000000] Machine model: gen guest
...
guest: gen-guest: kernel 6.8.12 on aarch64, 1 CPU
guest: gen-guest: uptime after sleep 1: 1.51 s
guest: [    1.680621] reboot: Power down
gen: guest stopped: PowerOff
```

## Running the guest

The guest runs on gen's one core when gen has nothing else to do: the
shell's idle loop calls `guest::idle`, which runs it until gen's next
timer tick, and so does gen waiting for a provider reply (where the guest
also returns as soon as it has written a line). gen's interrupts all exit
the guest, so gen stays responsive. A guest that has stopped is not run
again.

## Android (M4)

gen-AppFunctions' `guest/android/` turns an AOSP Cuttlefish build
(`aosp_cf_arm64_only_phone-userdebug`, arm64) into what gen boots:
`cf_bundle.py` makes a bundle as Cuttlefish's bootloader would (kernel
from `boot.img`; vendor ramdisk, generic ramdisk and a bootconfig as the
initrd), and `cf_disk.py` a GPT disk with the partitions Android finds by
name. The bootconfig names gen's PCI host bridge as the boot device and
picks the HALs that run inside the guest alone (non-secure KeyMint and
Gatekeeper), since gen has none of Cuttlefish's host services.

```sh
cargo build --release --manifest-path kernel/Cargo.toml   # the debug build is slower still
tools/qemu.py --kernel kernel/target/aarch64-unknown-none/release/gen-kernel \
    --guest cf.bundle --guest-gib 2 --guest-disk cf.disk --gic 3 --seconds 3000
```

With that, on QEMU (TCG, no KVM), Android's kernel boots, first-stage init
finds its partitions on the virtio-blk disk, mounts `system`, `vendor` and
the rest from `super`, second-stage init formats and encrypts `userdata`
on first boot, zygote starts after about two minutes of guest time, and
Android finishes booting (`sys.boot_completed`, the launcher running)
after about 33 minutes, with gen's release build. On hardware with
virtualization it would be a fraction of that; TCG emulates every
instruction.

What it took beyond the boot images, all in gen-AppFunctions'
`cf_bundle.py` and `cf_disk.py`, because gen has none of Cuttlefish's
host services:

- `androidboot.hw_timeout_multiplier=20`: Android scales its timeouts by
  it; with the default, the system server's watchdog killed it mid-boot.
- The lights HAL gets a vsock port to listen on (it panics without one),
  the sensors multi-HAL runs with no sub-HALs (Cuttlefish's asks a host
  service and aborts), and the OEM lock HAL's host service is played by
  the bridge binary inside the guest, on a pseudo-terminal linked at
  `/dev/hvc10`. The system server waits for each of these HALs.
- An `frp` partition, which the system server's
  PersistentDataBlockService needs.
- HALs that only crash without their host service (Bluetooth, NFC, UWB,
  radio, Thread) are stopped rather than restarted, which costs an
  emulated guest dearly.

Graphics are set up as Cuttlefish's `--gpu_mode=guest_swiftshader` does:
gen's virtio GPU is 2D only, the guest renders on its CPU (SwiftShader
behind ANGLE, gralloc `minigbm`) and the ranchu composer drives the
display over DRM. Without a GPU, SurfaceFlinger aborted on start and
took zygote down with it, over and over.

`cf_disk.py --bridge` also installs the AppFunctions bridge
(gen-AppFunctions' `guest/android/bridge`, stage 2 of providers.md): a
`gen` partition holds the binary, and `odm` is rebuilt with an init script
that mounts it and starts the bridge on `/dev/hvc0` once Android has
booted (`sys.boot_completed`). dm-verity is switched off in `vbmeta`, as
`adb disable-verity` does, so the changed `odm` is accepted; the
bootconfig says the device is unlocked. Apps given with `--apk` are put
on that partition, installed and compiled ahead of time
(`cmd package compile -m speed`) before the bridge starts. Checked: gen
attaches to the bridge in the booted guest; with gen-AppFunctions'
`sample/notes` given as `--apk` (`gen: provider android-guest: 2
AppFunctions from 1 packages`), a request typed into gen's shell made the
model call `createNote`, gen asked the user on its permission screen, and
after Allow the app in the guest added the note and gen showed its title.

What a real call needed:

- `--user` for `cmd app_function execute-app-function`: run from init
  rather than adb, it otherwise fails with "User is not unlocked" while
  user 0 is unlocked. The bridge passes `am get-current-user`.
- Time. A debug APK left to verify and interpret its code at run time took
  minutes for its first call on QEMU; compiled ahead of time, about a
  minute. A guest provider gets 120 s per call (30 s elsewhere).

The bundle (66 MiB) does not fit in the first part of guest RAM, so QEMU
loads it at the start of the high part (`BUNDLE_HIGH_IPA`), which gen also
searches. gen's heap frees memory now (a first-fit free list instead of
a bump allocator), as a guest allocates on every disk request for as long
as it runs.

## The guest as the provider (M3)

With a guest, gen's external provider (docs/providers.md) is inside it:
`provider::attach` speaks `gen-provider/1` over the guest's virtio console
instead of a second console to the host. While gen waits on that link
the guest runs (see Running the guest) and returns early once it has
written a whole line.

Nothing tells gen when the provider inside the guest has opened the link,
so gen repeats `hello` (each with the usual 2 s deadline) until one is
answered or the guest's 60 s boot deadline passes. An Android guest takes
many minutes to boot, so after the deadline gen keeps the link and says
hello again every 10 s while it is idle (`provider::poll`, without
waiting); the provider's Functions are registered when it answers. A terminal in the guest
may echo what gen sent before the provider makes it raw; gen skips a line
identical to its request, and drops a CR before the LF.

Guest devices are virtio over PCI, not virtio-mmio, because that is what
Android's kernels have a driver for (Cuttlefish's GKI kernel builds
`virtio_pci` as a module and has no `virtio_mmio`). The transport
(`vpci.rs`), the device state shared by every virtio device (`vdev.rs`) and
the split virtqueues (`vqueue.rs`) are separate from what each device does
(`vdev::Backend`), so a block device is one more backend.

Every address the guest gives the device (queues, descriptors, buffers)
goes through `stage2::translate`, which answers only for guest RAM
(Kani: `translate_matches_walk`); a descriptor chain is followed at most
as many steps as the queue is long; anything malformed marks the device
as needing reset instead of reaching gen.

gen-AppFunctions' guest runs `gen-guest-provider`, which plays the same
notes app as `tools/provider_stub.py`. That lets gen's own suite check the
whole path, guest included:

```sh
tools/conformance.py -k providers --guest ../gen-AppFunctions/guest/out/guest.bundle
```

```
gen: provider guest: 5 AppFunctions from 1 packages
conformance: 14 cases in 11 s
  providers                  14 / 14   pass   (0 not run)
```

gen enters at EL2 when the hardware does (most phones; QEMU with
`virtualization=on`). `hyp_boot` installs the EL2 vectors, turns on an
identity-mapped MMU for EL2, configures what EL1 may do (nothing trapped for
gen, a GICv3 CPU interface reachable when there is one), and drops to EL1.

## Memory

| Physical range | What | gen (stage 1) | Cells | Guest (stage 2) |
| --- | --- | --- | --- | --- |
| `0x4000_0000..0x4800_0000` | gen's RAM (kernel, heap, user window) | yes | user window only | no |
| `0x4800_0000..0x5800_0000` | guest RAM, 256 MiB | data only, never executable | no | at IPA `0x4000_0000`, as on QEMU `virt` |
| `RAM_START + 1 GiB`, N whole GiBs (`0x8000_0000..` on QEMU) | high guest RAM, N = 0..4 | data only, never executable; only the N GiBs found | no | at IPA `0x8000_0000` |
| everything else | devices, unbacked | devices only | no | no: every guest device is emulated |

N is counted at boot from the device tree the bootloader passed
(`check_memory` in main.rs): whole GiBs of RAM, from the first one after
gen's, with nothing reserved in them, up to four. Without a device tree
(QEMU booting gen's ELF) N is 0. `tools/qemu.py --guest-gib N` runs QEMU
with `-m` 1 GiB + N GiB and boots gen as an Image so that it gets one.

QEMU needs `-m 384M` or more for a guest. The guest's addresses are those
Linux expects on QEMU `virt`, so the same guest kernel boots there and under
gen.

## What is proved and checked

| Claim | How |
| --- | --- |
| A guest reaches only guest RAM (both parts, and only the high GiBs gen found), whatever address it uses, and with GICv2 the two pages of the virtual CPU interface as non-executable device memory: never gen's kernel, a Cell's window, or another device | Kani: `stage2::proofs::guest_reaches_only_its_ram` |
| All of guest RAM is mapped, and outside it only those two pages | Kani: `guest_ram_is_exactly_mapped` (for every N, including more than four, which `build` caps) |
| `stage2::translate`, which gen uses to read what a guest hands it, accepts exactly ranges inside guest RAM and agrees with the MMU | Kani: `translate_matches_walk` |
| gen never executes guest RAM, and Cells cannot touch it; no GiB past the N found is mapped | Kani: `isolation::proofs::guest_ram_is_kernel_data`, `cell_reaches_only_the_user_window`, `nothing_else_is_mapped`, on both boards |
| gen counts the high GiBs right: all free GiBs, fewer when one is reserved | `tools/boot_check.py` cases `image-guest-gibs`, `image-guest-gibs-reserved` |
| The hardware, as configured, does this: a guest runs and powers off through PSCI; reading past its RAM or touching gen's interrupt controller stops it; reading the GIC's hypervisor control interface stops it; a guest that never stops is preempted | Boot self-test `vm::self_test`, which panics on any surprise. `tools/conformance.py` boots at EL2, and `tools/boot_check.py` at EL2 with GICv2 and GICv3 |
| A real Linux kernel boots on the machine gen describes, with a GICv2 and with a GICv3 host, takes timer interrupts and sleeps for the right time, sees the memory gen gives it; the provider inside it passes gen's `providers` suite | `tests/guest_boot.py` in gen-AppFunctions |

The EL2 assembly itself is not proved. It is kept small and data-free for
that reason: it copies registers and nothing else.

## Milestones

| | Goal | Status |
| --- | --- | --- |
| M1 | EL2 entry, world switch, stage 2, tiny guests | **Done** |
| M2 | A minimal Linux guest boots: virtual GIC, virtual timer, emulated PL011, device tree generated by gen | **Done** (GICv2 and GICv3) |
| M3 | The provider link becomes a virtio console between gen and the guest; `gen-provider/1` answered from inside the guest | **Done** |
| M4 | An Android guest (AOSP Cuttlefish, `aosp_cf_arm64_only_phone`) with the bridge service of stage 2 inside it | **Done** on QEMU |
| M4a | Guest RAM of several GiB | **Done** (up to 256 MiB + 4 GiB) |
| M4b | PCI host bridge and virtio-pci, which Cuttlefish's kernel needs | **Done** (the Linux guest uses it) |
| M4c | virtio-blk with Cuttlefish's disks; gen boots its boot, init_boot and vendor_boot images | **Done** (Android's init reaches zygote) |
| M4d | Android boots (headless) and the AppFunctions bridge answers from inside | **Done** (boot completes; gen attaches to the bridge and calls `sample/notes`' `createNote` in the guest) |
| M5 | The same on the Pixel 8 | Done (see Real hardware) |

The guest images and their build live in
[gen-AppFunctions](https://github.com/chigichan24/gen-AppFunctions), not
here.

## Real hardware

The hypervisor uses only what the Arm architecture defines for EL2
(Armv8.0, no VHE), and a GICv3 for interrupts, which phones have. What is
specific to QEMU `virt` is the memory map above; EL2's own identity map is
built from the board's memory layout (`isolation::hyp_l1_table`).

On the Pixel 8 gen enters at EL2, and its SMCs already pass through
`hyp.rs`. Running the Android guest there (M5) goes in steps:

1. **A look at the CPU.** Done: on the phone gen runs at EL2, passes
   `vm::self_test` (escapes stopped, timer injection with busy list
   registers) and finds 3 GiB of high guest RAM at `0x9_4000_0000`.
2. **CPU features for the guest.** Done. The Tensor G3 is Armv9 (pointer
   authentication, SVE2, MTE), while QEMU runs an Armv8.0 CPU. A guest
   traps every ID register read (HCR_EL2.TID3) and sees the CPU's values
   without SVE, SME, MTE, the PMU, statistical profiling, trace, AMU, MPAM
   and RME (`vm::id_register`); pointer authentication is its own
   (HCR_EL2.API, APK).
3. **A small guest first.** Done: the busybox Linux guest boots on the
   phone with 3 GiB of RAM, and its provider answers gen. The bundle rides
   in the boot image after gen's own image
   (`tools/pixel8_bootimg.py --guest`, `guest::appended_bundle`): under
   `fastboot boot` the bootloader passes only the board's own ramdisks, not
   the boot image's. gen copies it into guest RAM right after the MMU is
   on, through a temporary read-only mapping; reading it with the MMU off
   is uncached and took long enough (about a minute for the board's 50 MiB
   of ramdisks) that the board's power firmware stopped answering and the
   phone reset.
4. **A disk.** Done, read-only. The Android guest's images are larger
   than what Fastboot can send to RAM, so gen reads them from the phone's
   UFS storage (`ufs.rs`). The boot argument `gen.guest_disk=NAME`
   (`tools/pixel8_bootimg.py --args`) gives the guest that partition of
   LUN 0 as its virtio disk; its writes stay in gen's RAM (`overlay.rs`),
   so the phone is never changed. The busybox guest reads the phone's
   `super` partition this way, with the link at HS-G4. gen copies each
   transfer out of its DMA buffer through a cached view
   (`mmu::with_cached_view`): read as device memory the same copy cost
   about 1 ms per 8 KiB and capped the guest at 4.5 MB/s.
5. **Android, then a real app's AppFunction.** Done. The Cuttlefish disk
   (`cf_disk.py`, as an Android sparse image) is flashed to the phone's
   `userdata` partition, which erases the phone's own Android data, and
   gen boots with `gen.guest_disk=userdata`: the one partition gen may
   write (`ufs::WRITABLE`). Android boots to `sys.boot_completed`, the
   bridge attaches 45 s after `fastboot boot` returns: about 14 s of
   that is the bootloader before gen starts, gen's own boot to USB takes
   about 3 s (`adb shell boottimes` lists each step), and adb shows up
   about 26 s in; Android's disk reads take about 6 s. gen moves itself to the SoC's fastest core (cpu@800, a
   Cortex-X3; `kernel/src/bigcore.rs`) before it starts anything, which
   cut the guest's CPU time from 93 s to 36 s, and the other cores run
   four more vCPUs (More than one core). Then "メモを追加して" on the phone goes
   through gen's permission screen to `createNote` in the sample notes app
   inside Android. The first boot after flashing takes about 7 minutes.
   The Cuttlefish disk declares the radios gen's guest lacks (NFC,
   Bluetooth, telephony, UWB, Thread) unavailable, or Android looks for
   their HALs every second. Android runs headless; gen keeps the
   screen. `adb shell guest stats|console|type` and `adb shell functions`
   show what the guest does; `guest exits` lists the exits gen handled.

`tools/qemu.py --guest-initrd BUNDLE` passes a bundle as the initial RAM
disk instead, which gen also looks in (`guest::load_from_initrd`).
