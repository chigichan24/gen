//! Google Pixel 4 ("flame", Qualcomm Snapdragon 855 / SM8150).
//!
//! Booted with `fastboot boot` (docs/hardware.md); the bootloader (ABL)
//! enters the kernel at EL1, because Qualcomm's hypervisor owns EL2.
//! Addresses are from the mainline device tree (sm8150.dtsi) and the
//! postmarketOS Pixel 4 work:
//! - GICv3: distributor 0x17a0_0000, redistributors 0x17a6_0000.
//! - Timer: the virtual timer, PPI 3 (the SoC wires the EL1 timers to
//!   PPIs 1..3, not the usual 13..14).
//! - Display: the bootloader lights the panel and leaves a framebuffer at
//!   0x9c40_0000 ("Display Reserved"), 1080 x 2280, 4 bytes per pixel.
//! - No PL011 and no PL031: the debug UART is a Qualcomm GENI serial
//!   engine reached through the USB-C port with a special cable, and the
//!   clock is in the PMIC. gen logs to the screen instead.

use super::{Framebuffer, GicRegions, Timer};

pub const NAME: &str = "Google Pixel 4";

pub const UART_PL011: Option<usize> = None;
pub const RTC_PL031: Option<usize> = None;

pub const GIC: GicRegions = GicRegions {
    distributor: 0x17a0_0000,
    cpu_interface: 0,
    redistributors: 0x17a6_0000,
};

pub const TIMER: Timer = Timer::Virtual { irq: 16 + 3 };

pub const FRAMEBUFFER: Option<Framebuffer> = Some(Framebuffer {
    base: 0x9c40_0000,
    width: 1080,
    height: 2280,
    stride: 1080 * 4,
});

/// The Qualcomm APSS watchdog (sm8150.dtsi: watchdog@17c10000). If the
/// bootloader leaves it running it resets the phone unless petted, so gen
/// pets it on every timer tick (`timer::on_tick`).
pub const WATCHDOG: super::Watchdog = super::Watchdog::Qualcomm(0x17c1_0000);

/// The bootloader leaves the panel refreshing from the framebuffer.
pub const DISPLAY_KICK: Option<super::DisplayKick> = None;

/// No virtio on real hardware.
pub const VIRTIO_MMIO_BASE: usize = 0;
pub const VIRTIO_MMIO_STRIDE: usize = 0;
pub const VIRTIO_MMIO_SLOTS: usize = 0;

/// No semihosting: a panic stays on screen.
pub const CAN_EXIT: bool = false;
