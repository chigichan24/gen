//! QEMU `virt` (the machine every test and CI job boots).
//!
//! Addresses are from QEMU's hw/arm/virt.c memory map. They are the same
//! with `gic-version=2` and `gic-version=3`: the v2 CPU interface and the
//! v3 redistributors sit at different addresses, and only one exists.

use super::GicRegions;

pub const NAME: &str = "QEMU virt";

/// PL011 UART: the serial console.
pub const UART_PL011: usize = 0x0900_0000;

/// PL031 real-time clock.
pub const RTC_PL031: usize = 0x0901_0000;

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
