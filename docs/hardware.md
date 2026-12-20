# Real hardware

gen is developed on QEMU's `virt` machine. This page is about running it on
a phone: which one, what had to change, how each change is checked without
the phone, and how to boot it.

## Which device

The main device is the **Google Pixel 8** ("shiba", Google Tensor G3, SoC
"zuma"). The **Pixel 4** ("flame", Qualcomm Snapdragon 855 / SM8150) is
supported too; it came first because it was at hand. Candidates were
compared on how a kernel written from scratch gets onto them and what it
finds there:

| | Pixel 8 (Tensor G3) | Pixel 4 (Snapdragon 855) | Raspberry Pi 4 |
| --- | --- | --- | --- |
| Getting gen on it | `fastboot boot` from RAM; nothing written to the phone | same | SD card |
| Exception level at entry | EL2 (pKVM devices) | EL1: Qualcomm's hypervisor owns EL2 | EL2 |
| Display without a driver | splash framebuffer the bootloader leaves lit; the panel needs a refresh kick | framebuffer the bootloader leaves lit | firmware framebuffer |
| Touch | needs a driver | ST FTM5 over SPI; needs a driver | official display: simple |
| Serial log | only through a debug board | only through a USB-C debug cable | header pins |
| gen's hypervisor ([hypervisor.md](hypervisor.md)) | can run | **cannot run** | can run |

The Pixel 8 is the main target because it can run gen's hypervisor, which
the Android guest needs. On the Pixel 4 gen runs without it (as on QEMU at
EL1). Only the Pixel 8 and the Pixel 4 themselves are supported, not the
8 Pro (1344 x 2992) or the 4 XL (1440 x 3040): those need their own board
constants. The Pixel 8 is not in mainline Linux; its addresses come from
community device trees for zuma and must be confirmed on the phone (see
the end of this page).

## What changed for real hardware

Each item is checked on QEMU or in an emulator by `tools/boot_check.py`,
`tools/relocate_check.py`, `tools/pixel4_bootimg_check.py`,
`tools/pixel8_bootimg_check.py`, `verify` or the Kani proofs, because no
phone is in CI.

| Difference from QEMU | What gen does | Checked by |
| --- | --- | --- |
| Device addresses differ | Drivers read them from a board module (`kernel/src/board/`); `--features board-pixel8` or `board-pixel4` selects a phone | every board builds |
| GICv3, not GICv2 | `gic.rs` reads the GIC version at boot and drives either | boot_check: `gicv2`, `gicv3`, `*-el2` |
| EL1 may not use the physical timer (vendor hypervisor) | the board picks the physical or the virtual timer | boot_check: `gicv3-vtimer` |
| The bootloader loads a raw arm64 Image anywhere | the kernel starts with the arm64 Image header and copies itself to its link address first | relocate_check (Unicorn: 5 load addresses), boot_check: `image` |
| RAM and reserved firmware regions come from the device tree | gen reads the device tree the bootloader passes and stops if its memory is not free RAM | boot_check: `image-*` (5 device trees) |
| RAM is elsewhere (Pixel 4: gen at 3 GiB; Pixel 8: four 2 GiB banks, gen at 36 GiB) | the memory layout is per board in `isolation.rs`, and EL2's own map is built from it | Kani: every isolation proof for every layout; `verify` tests per board |
| The kernel is linked above 4 GiB (Pixel 8) but loaded below | addresses are loaded with full 64-bit sequences | relocate_check: a load below 4 GiB |
| No virtio-gpu | the bootloader's framebuffer is the display; gen's 360 x 720 surface is scaled by 3 | boot_check: `framebuffer-shell` (identical to virtio-gpu, pixel for pixel) |
| The Pixel 8 panel is in command mode: it shows memory only when told | after each frame gen writes the board's refresh register (DECON0 `TRIG_CON`) | not checked: no QEMU model |
| No serial port | the console keeps its output in memory and draws it on screen while booting and when a boot stops | boot_check: `framebuffer-panic` |
| A watchdog may be running | gen pets the board's watchdogs on every tick (Qualcomm on the Pixel 4, both Samsung-style ones on the Pixel 8) | not checked: no QEMU model |
| The bootloader wants an Android boot image | `tools/pixel8_bootimg.py` (header version 4) and `tools/pixel4_bootimg.py` (version 2) replace only the kernel in the phone's own stock `boot.img` | pixel8/pixel4_bootimg_check (byte-identical to AOSP's mkbootimg; Pixel 8: the AVB footer moved, the vbmeta and boot signature kept) |

Not done yet, on either phone: touch, the power and volume buttons, the
debug UART, a clock (the PMIC's RTC), and anything reached over USB. Until touch works, gen on the phone shows its
home surface and cannot be operated.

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
   installed.

### First boot (2026-12-14)

gen booted on a Pixel 8 (build BP1A.250305.019) on the first try, with
`fastboot boot` and an image made by `tools/pixel8_bootimg.py` from that
build's stock `boot.img`. It reached its home surface, Japanese text
included. That confirms:

- the bootloader accepts `fastboot boot` of the re-footered image, and an
  uncompressed Image (the stock kernel is uncompressed too);
- the splash framebuffer at 0xfac0_0000, its size and colour order, and the
  DECON0 refresh kick;
- RAM from 36 GiB is free for gen (the device tree check passed);
- the watchdog petting works: the phone stayed on gen's home surface for
  minutes without restarting (the watchdogs' timeout is 30 s).

Facts read from that build's images: boot.img is header version 4 with
only a kernel (no ramdisk, no boot signature) and an AVB footer, 64 MiB in
all. The SoC device tree in `vendor_kernel_boot` (google,zuma) agrees with
gen's board constants for the GICv3 (0x1040_0000, redistributors at
0x1044_0000) and the two watchdogs (0x1006_0000, 0x1007_0000, 30 s
timeout). Its /memory node lists only the first bank; the bootloader fills
in the rest at boot. It has no simple-framebuffer node.

Still open: whether gen
entered at EL2 (gen shows nothing about it yet).

### Touch and keys (2026-12-20)

Taps on the Pixel 8's screen reach gen's home surface: a button press
shows "No model connected" (no model backend runs on the phone yet).

- Keys: power gpa4-0, volume down gpa4-1, volume up gpa6-2 in the ALIVE
  pin controller, active low. Holding volume down for 3 s restarts the
  phone (PSCI SYSTEM_RESET, else the watchdogs); keep holding it to stop
  in Fastboot.
- Touch IC: Goodix Berlin (firmware "BERLIN", patch 9916R), 14-byte
  point records, events at 0x10308, 1080 x 2400 (`kernel/src/goodix.rs`,
  `goodix_proto.rs`; frames read from the phone are a test in `verify`).
  Power: S2MPG14 LDO25M (1.8 V) and LDO4M (3.3 V) through ACPM IPC
  (`zuma.rs`); reset gpp21-2, interrupt gpn0-0 (polled, not used).
- Bus: SPI on HSI0's USI2 (spi_20, 0x111D_0000). It only worked once set
  up exactly as mainline Linux does on zuma (derekross/linux-omarchy-mobile,
  Pixel 8 Pro and 8a): firmware mux kept, USI2 divider 9 (about 40 MHz IP
  clock, 10 MHz SCLK), only the source, IP and PCLK gates set manual-on
  (RSTNSYNC and the Q-channel untouched), then SW_CONF = SPI, USI reset
  released, CLKREQ_ON. An earlier sequence (I2C mode while leaving reset,
  oscillator clock, all four gates and the Q-channel forced) left CH_CFG
  bit 4 (slave) stuck at 1 and the shifter idle. The AOC touch bus
  negotiator does not need to be asked for the bus.

### USB and the model link (2026-12-20)

gen is a USB device on the Pixel 8: the DWC3 core (DWC_usb31, 0x1121_0000)
in device mode with one adb interface (VID 0x1209, PID 0x0001, serial
`gen-pixel8`; kernel/src/dwc3.rs). The host uses stock `adb`
(docs/debug-bridge.md).

- ABL switches the eUSB2 PHY off before it hands over, so the core soft
  reset never finishes without the PHY's UTMI clock. `zuma::usb_phy_init`
  wakes it first, in mainline Linux's order for zuma: PMU USB 2.0 PHY
  isolation off (0x1546_3EB0 bit 0; ABL already leaves it on), link init
  in the control block at 0x1110_0000, then the Synopsys eUSB2 PHY at
  0x1111_0000 with a 19.2 MHz reference clock.
- Seen on the phone: enumerates at High Speed; `adb shell`, `screencap`
  and `input tap` work. If an adb server was already running on the host,
  `adb kill-server` once.
- The model link runs over the same interface: `adb forward tcp:7001
  localabstract:gen-model`, then `tools/model_bridge.py tcp:127.0.0.1:7001
  BACKEND`. With the manual backend (each answer written by a fresh,
  isolated Claude session), a home-screen tap generated a working tap
  counter app on the phone, driven only from the host.
- Unattended loop (2026-12-21): `adb reboot bootloader` reaches Fastboot
  in about 15 s (reason SYSIP_DAT0 = 0xfc written through the monitor,
  then PSCI SYSTEM_RESET2 warm; the PMU's own SWRESET is refused by the
  monitor), `fastboot boot` brings adb back in about 35 s, and gen opens
  on the home screen: about 66 s per round with no button press.
- Do not clear CMU_HSI0 CONTROLLER_OPTION bits 28/29 (automatic clock
  gating): after that write no SMC returns from the monitor, not even
  SMCCC_VERSION.

## Booting gen on a Pixel 4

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

   The phone wipes itself and reboots into Android. Re-enable USB debugging
   if you want `adb reboot bootloader` again (or hold volume down while
   powering on to reach fastboot mode).
3. **Get the stock `boot.img`.** Download the Pixel 4 ("flame") factory
   image from <https://developers.google.com/android/images> (ideally the
   build the phone runs), unzip it, then unzip the `image-flame-*.zip`
   inside; `boot.img` is in there.
4. **Build gen's boot image.** With Rust installed:

   ```sh
   tools/pixel4_bootimg.py --stock path/to/boot.img --out gen-boot.img
   ```

5. **Boot it once, from RAM.** With the phone in fastboot mode:

   ```sh
   fastboot boot gen-boot.img
   ```

   What to expect: a dark screen with white text ("gen is starting" and the
   kernel log), then gen's home surface. If gen stops, the reason is on the
   screen in red. To get back to Android, hold the power button until the
   phone restarts; nothing was installed.

### What is not known until it runs on the Pixel 4

These come from the mainline Linux device tree and postmarketOS work, not
from a Pixel 4 running gen:

- that the bootloader accepts an uncompressed Image (the stock kernel is
  LZ4-compressed);
- that the framebuffer is at 0x9c40_0000, 1080 x 2280, 4 bytes per pixel in
  B, G, R, X order;
- that RAM from 3 GiB is free (gen checks this and says so on screen);
- whether the watchdog runs, and whether the panel shows changes to the
  framebuffer without being told.

If the screen stays on the bootloader's logo, or shows wrong colours, or the
phone restarts after some seconds, that narrows it to one of these.
