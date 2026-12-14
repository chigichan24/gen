# Real hardware

gen is developed on QEMU's `virt` machine. This page is about running it on
a phone: which one, what had to change, how each change is checked without
the phone, and how to boot it.

## Which device

The first device is the **Google Pixel 4** ("flame", Qualcomm Snapdragon 855
/ SM8150), because it is the phone at hand. Candidates were compared on how
a kernel written from scratch gets onto them and what it finds there:

| | Pixel 4 (Snapdragon 855) | Pixel 6 (Google Tensor) | Raspberry Pi 4 |
| --- | --- | --- | --- |
| Getting gen on it | `fastboot boot` from RAM; nothing written to the phone | same | SD card |
| Exception level at entry | EL1: Qualcomm's hypervisor owns EL2 | EL2 (pKVM devices) | EL2 |
| Display without a driver | framebuffer the bootloader leaves lit | same | firmware framebuffer |
| Touch | ST FTM5 over SPI; needs a driver | needs a driver | official display: simple |
| Serial log | only through a USB-C debug cable | same | header pins |
| gen's hypervisor ([hypervisor.md](hypervisor.md)) | **cannot run** | can run | can run |

So on the Pixel 4 gen runs without its hypervisor (it boots without it, as on
QEMU at EL1); running Android guests on a phone needs a Tensor Pixel later.
Only the Pixel 4, not the Pixel 4 XL ("coral", 1440 x 3040), is supported:
the XL needs its own board constants.

## What changed for real hardware

Each item is checked on QEMU or in an emulator by `tools/boot_check.py`,
`tools/relocate_check.py`, `tools/pixel4_bootimg_check.py` or the Kani
proofs, because the phone is not in CI.

| Difference from QEMU | What gen does | Checked by |
| --- | --- | --- |
| Device addresses differ | Drivers read them from a board module (`kernel/src/board/`); `--features board-pixel4` selects the Pixel 4 | both boards build |
| GICv3, not GICv2 | `gic.rs` reads the GIC version at boot and drives either | boot_check: `gicv2`, `gicv3`, `*-el2` |
| EL1 may not use the physical timer (vendor hypervisor) | the board picks the physical or the virtual timer | boot_check: `gicv3-vtimer` |
| The bootloader loads a raw arm64 Image anywhere | the kernel starts with the arm64 Image header and copies itself to its link address first | relocate_check (Unicorn: 5 load addresses), boot_check: `image` |
| RAM and reserved firmware regions come from the device tree | gen reads the device tree the bootloader passes and stops if its memory is not free RAM | boot_check: `image-*` (5 device trees) |
| RAM starts at 2 GiB, gen at 3 GiB | the memory layout is per board in `isolation.rs` | Kani: every isolation proof for both layouts |
| No virtio-gpu | the bootloader's framebuffer is the display; gen's 360 x 720 surface is scaled by 3 | boot_check: `framebuffer-shell` (identical to virtio-gpu, pixel for pixel) |
| No serial port | the console keeps its output in memory and draws it on screen while booting and when a boot stops | boot_check: `framebuffer-panic` |
| A watchdog may be running | gen pets the Qualcomm watchdog on every tick | not checked: no QEMU model |
| The bootloader wants an Android boot image | `tools/pixel4_bootimg.py` replaces only the kernel in the phone's own stock `boot.img` | pixel4_bootimg_check (byte-identical to AOSP's mkbootimg) |

Not done yet: touch (the ST FTM5 controller over the SM8150's SPI), the
power and volume buttons, the debug UART, a clock (the PMIC's RTC), and
anything reached over USB. Until touch works, gen on the phone shows its
home surface and cannot be operated.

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

### What is not known until it runs on the phone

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
