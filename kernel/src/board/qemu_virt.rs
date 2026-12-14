//! QEMU `virt` (the machine every test and CI job boots).
//!
//! Addresses are from QEMU's hw/arm/virt.c memory map. They are the same
//! with `gic-version=2` and `gic-version=3`: the v2 CPU interface and the
//! v3 redistributors sit at different addresses, and only one exists.

use super::{Framebuffer, GicRegions};

pub const NAME: &str = "QEMU virt";

/// PL011 UART: the serial console.
pub const UART_PL011: Option<usize> = Some(0x0900_0000);

/// PL031 real-time clock.
pub const RTC_PL031: Option<usize> = Some(0x0901_0000);

/// The display is virtio-gpu, found by probing. The `simple-framebuffer`
/// feature instead pretends a bootloader left a phone-sized framebuffer
/// in RAM past gen's own (run with `-m 384M` and no virtio-gpu), so
/// tools/boot_check.py can test the phone display path and read the
/// result back from memory.
#[cfg(not(feature = "simple-framebuffer"))]
pub const FRAMEBUFFER: Option<Framebuffer> = None;
#[cfg(feature = "simple-framebuffer")]
pub const FRAMEBUFFER: Option<Framebuffer> = Some(Framebuffer {
    base: crate::isolation::GUEST_RAM_START as usize,
    width: 1080,
    height: 2280,
    stride: 1080 * 4,
});

/// Semihosting is on (`-semihosting`): a panic exits QEMU, failing tests.
/// With `simple-framebuffer` a panic stays on screen, as on a phone.
pub const CAN_EXIT: bool = cfg!(not(feature = "simple-framebuffer"));

/// No watchdog to pet.
pub const WATCHDOG: super::Watchdog = super::Watchdog::None;
pub const DISPLAY_KICK: Option<super::DisplayKick> = None;

pub const GIC: GicRegions = GicRegions {
    distributor: 0x0800_0000,
    cpu_interface: 0x0801_0000,
    redistributors: 0x080a_0000,
};

/// EL1 physical timer, PPI 14. The `virtual-timer` feature uses the virtual
/// timer (PPI 11) instead, so tools/boot_check.py can test the path that
/// Snapdragon phones take.
#[cfg(not(feature = "virtual-timer"))]
pub const TIMER: super::Timer = super::Timer::Physical { irq: 30 };
#[cfg(feature = "virtual-timer")]
pub const TIMER: super::Timer = super::Timer::Virtual { irq: 27 };

/// virtio-mmio transports: `count` slots of `stride` bytes from `base`.
pub const VIRTIO_MMIO_BASE: usize = 0x0a00_0000;
pub const VIRTIO_MMIO_STRIDE: usize = 0x200;
pub const VIRTIO_MMIO_SLOTS: usize = 32;
