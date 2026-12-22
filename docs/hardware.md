# Running gen on a Pixel 8

gen runs on a real **Google Pixel 8** ("shiba", Google Tensor G3, SoC
"zuma"). It boots from RAM with `fastboot boot`, so nothing is written to
the phone, and it is driven from a Mac over the USB cable.

![gen's home screen on a Pixel 8](images/pixel8-home.jpg)

## What works

- **Boot.** `fastboot boot` of an Android boot image whose kernel is gen.
  gen enters at EL2, so its hypervisor layer runs on the phone.
- **Display.** gen draws into the framebuffer the bootloader leaves lit and
  tells the panel to refresh after each frame. Its 360 x 720 surface is
  scaled by 3.
- **Touch and keys.** The Goodix touch controller over SPI, and the power
  and volume keys.
- **USB.** gen is a USB device with one adb interface. The stock `adb`
  sees it as `gen-pixel8`; screenshots, taps, typing and memory reads work
  ([debug-bridge.md](debug-bridge.md)).
- **The model.** The model link rides on the same USB connection, so a tap
  on the phone goes to a model on the Mac and the generated screen comes
  back. A tap counter has been generated and used this way.
- **Unattended rounds.** `adb reboot bootloader` takes the phone back to
  Fastboot by itself, so a host can boot a new build, look and tap with
  nobody at the phone: about 66 s per round.
- **Storage, read-only.** gen brings up the phone's UFS flash itself and
  reads it with SCSI READ (10); it never writes it. A guest gets a
  partition as its disk (`gen.guest_disk=super`), with its writes kept in
  gen's RAM. The link runs at HS-G4 rate B on two lanes; Android's boot
  reads about 900 MiB in 6 s.

- **Android inside gen.** Cuttlefish Android runs as a guest under gen's
  hypervisor, from the phone's `userdata` partition, and a request on the
  phone calls an Android app's AppFunction through gen's permission
  screen ([hypervisor.md](hypervisor.md#real-hardware)).

Not yet: a Store partition (so gen's own Cells do not persist on the phone),
Wi-Fi without a computer to hand over the chip's firmware after each start,
and typing on the phone itself (but for a Wi-Fi password). gen runs on the fastest core
(the Cortex-X3) and gives Android's guest five vCPUs on it and the four
middle cores ([hypervisor.md](hypervisor.md#more-than-one-core)).

## Why the Pixel 8

| | Pixel 8 (Tensor G3) | Raspberry Pi 4 |
| --- | --- | --- |
| Getting gen on it | `fastboot boot` from RAM; nothing written to the phone | SD card |
| Exception level at entry | EL2 (pKVM devices) | EL2 |
| Display without a driver | splash framebuffer the bootloader leaves lit; the panel needs a refresh kick | firmware framebuffer |
| Touch | needs a driver | official display: simple |
| Serial log | only through a debug board | header pins |
| gen's hypervisor ([hypervisor.md](hypervisor.md)) | can run | can run |

It is a phone, and it hands the OS control at EL2, which gen's hypervisor
(and so the Android guest) needs. Only the Pixel 8 itself is supported,
not the 8 Pro (1344 x 2992) or the 8a: those need their own board
constants. The Pixel 8 is not in mainline Linux; its addresses came from
community device trees for zuma and were confirmed on the phone.

## Booting gen on a Pixel 8

Nothing below writes to the phone except step 2, which erases it.

1. **Check the phone can be unlocked.** On the phone: Settings, About phone,
   tap Build number seven times; then Settings, System, Developer options,
   and turn on **OEM unlocking**. If it is greyed out (some carrier models),
   the bootloader cannot be unlocked and gen cannot run on that phone.
2. **Unlock the bootloader. This erases everything on the phone.** Connect
   it over USB, then:

   ```sh
   adb reboot bootloader
   fastboot flashing unlock      # confirm on the phone with the volume and power keys
   ```

   From now on the phone shows a warning about an unlocked bootloader for a
   few seconds at every start; that is expected.
3. **Get the stock `boot.img`.** Download the Pixel 8 ("shiba") factory
   image from <https://developers.google.com/android/images>, ideally the
   build the phone runs (Settings, About phone, Build number), unzip it, then
   unzip the `image-shiba-*.zip` inside; `boot.img` is in there. Only
   `boot.img` is used: the device trees stay in the phone's own
   `vendor_kernel_boot` and `dtbo`, so they always match its firmware.
4. **Build gen's boot image.** With Rust installed:

   ```sh
   tools/pixel8_bootimg.py --stock path/to/boot.img --out gen-boot.img
   ```

5. **Boot it once, from RAM.** With the phone in fastboot mode:

   ```sh
   fastboot boot gen-boot.img
   ```

   What to expect: after the unlocked-bootloader warning, a dark screen
   with white text ("gen is starting" and the kernel log), then gen's home
   surface. If gen stops, the reason is on the screen in red. To get back to
   Android, hold the power button until the phone restarts; nothing was
   installed. Holding volume down for 3 s restarts the phone; keep holding
   it to stop in Fastboot.

## Driving it from a Mac

With gen running on the phone and the cable connected:

```sh
adb devices                                # lists gen-pixel8
adb exec-out screencap -p > screen.png     # what the screen shows
adb shell input tap 540 300                # tap, in screen pixels
```

If an adb server was already running, run `adb kill-server` once. To give
the phone a model:

```sh
adb forward tcp:7001 localabstract:gen-model
tools/model_bridge.py tcp:127.0.0.1:7001 BACKEND
```

To boot a new build without touching the phone:

```sh
adb reboot bootloader          # about 15 s to Fastboot
fastboot boot gen-boot.img     # adb is back about 35 s later
adb wait-for-device
```

See [debug-bridge.md](debug-bridge.md) for every command.

## What changed for real hardware

Each item is checked on QEMU or in an emulator by `tools/boot_check.py`,
`tools/relocate_check.py`, `tools/pixel8_bootimg_check.py`, `verify` or the
Kani proofs, because no phone is in CI.

| Difference from QEMU | What gen does | Checked by |
| --- | --- | --- |
| Device addresses differ | Drivers read them from a board module (`kernel/src/board/`); `--features board-pixel8` or `board-pixel4` selects a phone | every board builds |
| GICv3, not GICv2 | `gic.rs` reads the GIC version at boot and drives either | boot_check: `gicv2`, `gicv3`, `*-el2` |
| EL1 may not use the physical timer (vendor hypervisor) | the board picks the physical or the virtual timer | boot_check: `gicv3-vtimer` |
| The bootloader loads a raw arm64 Image anywhere | the kernel starts with the arm64 Image header and copies itself to its link address first | relocate_check (Unicorn: 5 load addresses), boot_check: `image` |
| RAM and reserved firmware regions come from the device tree | gen reads the device tree the bootloader passes and stops if its memory is not free RAM | boot_check: `image-*` (5 device trees) |
| RAM is elsewhere (four 2 GiB banks; gen at 36 GiB) | the memory layout is per board in `isolation.rs`, and EL2's own map is built from it | Kani: every isolation proof for every layout; `verify` tests per board |
| The kernel is linked above 4 GiB (Pixel 8) but loaded below | addresses are loaded with full 64-bit sequences | relocate_check: a load below 4 GiB |
| No virtio-gpu | the bootloader's framebuffer is the display; gen's 360 x 720 surface is scaled by 3 | boot_check: `framebuffer-shell` (identical to virtio-gpu, pixel for pixel) |
| The Pixel 8 panel is in command mode: it shows memory only when told | after each frame gen writes the board's refresh register (DECON0 `TRIG_CON`) | not checked: no QEMU model |
| No serial port | the console keeps its output in memory and draws it on screen while booting and when a boot stops | boot_check: `framebuffer-panic` |
| A watchdog may be running | gen pets the board's watchdogs on every tick (both Samsung-style ones on the Pixel 8) | not checked: no QEMU model |
| The bootloader wants an Android boot image | `tools/pixel8_bootimg.py` (header version 4) replaces only the kernel in the phone's own stock `boot.img` | pixel8_bootimg_check (byte-identical to AOSP's mkbootimg; the AVB footer moved, the vbmeta and boot signature kept) |

## Board notes

Facts confirmed on the phone, for whoever touches the Pixel 8 board
(`kernel/src/board/pixel8.rs`, `kernel/src/zuma.rs`):

- **Boot image.** The stock `boot.img` is header version 4 with only a
  kernel (no ramdisk, no boot signature) and an AVB footer, 64 MiB in all.
  The bootloader accepts `fastboot boot` of the re-footered image and an
  uncompressed Image. RAM from 36 GiB is free for gen. The SoC device tree
  in `vendor_kernel_boot` agrees with gen's constants for the GICv3
  (0x1040_0000, redistributors at 0x1044_0000) and the two watchdogs
  (0x1006_0000, 0x1007_0000, 30 s timeout). Its /memory node lists only
  the first bank; the bootloader fills in the rest at boot. There is no
  simple-framebuffer node; the splash framebuffer is at 0xfac0_0000.
- **Keys.** Power gpa4-0, volume down gpa4-1, volume up gpa6-2 in the
  ALIVE pin controller, active low.
- **Touch.** Goodix Berlin (firmware "BERLIN", patch 9916R), 14-byte point
  records, events at 0x10308, 1080 x 2400 (`kernel/src/goodix.rs`,
  `goodix_proto.rs`; frames read from the phone are a test in `verify`).
  Power: S2MPG14 LDO25M (1.8 V) and LDO4M (3.3 V) through ACPM IPC; reset
  gpp21-2, interrupt gpn0-0 (polled, not used).
- **SPI for touch.** SPI on HSI0's USI2 (spi_20, 0x111D_0000). It works
  only when set up exactly as mainline Linux does on zuma
  (derekross/linux-omarchy-mobile): firmware mux kept, USI2 divider 9
  (about 40 MHz IP clock, 10 MHz SCLK), only the source, IP and PCLK gates
  set manual-on (RSTNSYNC and the Q-channel untouched), then SW_CONF = SPI,
  USI reset released, CLKREQ_ON. Otherwise CH_CFG bit 4 (slave) sticks at
  1 and the shifter stays idle. The AOC touch bus negotiator does not need
  to be asked for the bus.
- **USB.** The DWC3 core (DWC_usb31, 0x1121_0000) in device mode, VID
  0x1209, PID 0x0001, serial `gen-pixel8` (`kernel/src/dwc3.rs`); it
  enumerates at High Speed. The bootloader switches the eUSB2 PHY off
  before it hands over, so the core soft reset never finishes without the
  PHY's UTMI clock. `zuma::usb_phy_init` wakes it first, in mainline
  Linux's order: PMU USB 2.0 PHY isolation off (0x1546_3EB0 bit 0), link
  init in the control block at 0x1110_0000, then the Synopsys eUSB2 PHY at
  0x1111_0000 with a 19.2 MHz reference clock.
- **Clock.** The date is in the main PMIC, S2MPG14 block 2: CTRL 0x00
  (0x02 = 24-hour mode), UPDATE 0x01, then second to year, in binary, from
  0x06 (`kernel/src/s2mpg14_rtc.rs`). The registers hold the time of the
  last read until UPDATE bit 0 is written 0, then 1; that bit clears itself
  and does not change the time. gen reads the clock and never sets it. On the
  phone tried, it ran at the right rate but 21 h 8 min slow; gen corrects
  the date from the network ([network.md](network.md#the-date)).
- **Randomness.** The secure monitor's TRNG (SMCCC TRNG_RND64) answers, but
  asking it for 8 bytes (with a look at its version) took 62 ms; gen uses it
  to seed a generator.
- **PCIe to the Wi-Fi chip.** The chip hangs on the second root complex
  (HSI2: ELBI 0x1312_0000, DBI 0x1340_0000, PHY 0x1316_0000), one lane. The
  bootloader leaves the PHY isolated (PMU 0x1546_3EC8 = 0xc0), the link
  down, WL_REG_ON (gph3-4) and PERST# (gph3-0) low, HSI2 powered with its
  clock gates automatic, and the block's SysMMU and S2MPU off.
  `adb shell pcie up` (`kernel/src/zuma_pcie.rs`) takes the PHY out of
  isolation through the monitor's atomic set-bit alias (0x1546_FEC8, value
  = bit number; the register then reads 0x01 for a moment and 0xc1 or 0x01
  later, bits 6 and 7 being the hardware's), powers the chip and waits
  200 ms, starts the PHY from its external PLL, lets PERST# go and trains
  the link: Gen3 x1, at the first try on two boots. `pcie config` reads
  configuration space: 14e4:4444 revision 3, subsystem 14e4:4398, a BCM4398.
  Bus mastering stays off on both ends until the S2MPU confines the chip
  (next entry). The configuration window (0x60FF_E000) lies in a GiB gen
  does not map, so `mmu::with_device_view` maps it for the read.
- **What HSI2's devices reach in memory.** The S2MPU (0x131F_0000, version
  9, eight contexts, one per stream) checks the physical address of every
  access by the PCIe port and the storage controller. gen
  (`kernel/src/zuma_s2mpu.rs`) lets them reach one 8 MiB pool and denies the
  rest. Registers 0x50 and 0x54 switch the check on and off and read as
  zero; 0x58 has the state. `adb shell s2mpu test` shows that it holds, with
  storage reads, which are device writes to memory: with the buffer allowed
  all 1024 words arrive, without it none do, and the fault register names
  the buffer's address (write, stream 0). The storage shares the unit, so
  once the chip is confined gen cannot read the storage until a restart, and
  the setup is refused while an Android guest, which needs its disk, runs.
- **Reboot to Fastboot.** The reboot reason (PMU SYSIP_DAT0 = 0xfc) is
  written through the secure monitor, then PSCI SYSTEM_RESET2 warm-resets.
  A cold reset clears the reason, and the monitor refuses the PMU's own
  SWRESET.
- **UFS.** Exynos UFSHCI at 0x1320_0000 (vendor registers +0x1100, PHY
  +0x4000, UniPro 0x1328_0000), set up as mainline Linux's `zuma` driver
  does (`kernel/src/ufs.rs`). The bootloader hands over with the link in
  Hibern8, the device held in reset and its VCC off (GPIO gpp0-1 at
  0x1084_0000), so gen resets everything and starts the link again. The
  request list and data buffer live in the bootloader's reserved region
  at 0xf880_0000, which the UFS DMA reaches. LUN 0 has 4 KiB blocks and
  Android's partitions (`super` 8136 MiB, `userdata` about 110 GiB);
  LUNs 1 and 2 the bootloaders, LUN 3 device info. The bootloader leaves
  the reference clock pad (gph5-0) in function 1 instead of 2; then PWM
  works (it needs no reference clock) and every HS change fails with power
  mode status 5. With the pad set, HS-G4 rate B works. The device's PWM
  limit is G1. A second init in the same boot leaves LUN 0 answering
  LOGICAL UNIT NOT SUPPORTED, even after a power cycle (not understood
  yet), so the speed is chosen at boot (`gen.ufs_speed=hsN|pwmN`).
  Debug bridge: `adb shell ufs init|status|gpt LUN|read LUN LBA BLOCKS`.
- **Never clear CMU_HSI0 CONTROLLER_OPTION bits 28 and 29** (automatic
  clock gating): after that write no SMC returns from the monitor, not even
  SMCCC_VERSION.

## Pixel 4

A board for the Pixel 4 ("flame", Snapdragon 855) also exists
(`--features board-pixel4`), built and checked on QEMU but not yet tried
on a phone. Its firmware keeps EL2, so gen runs there without its
hypervisor. To try it, build a boot image from the stock `boot.img` with
`tools/pixel4_bootimg.py --stock boot.img --out gen-boot.img` and
`fastboot boot` it, as for the Pixel 8.
