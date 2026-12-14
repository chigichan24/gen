//! The machine gen runs on: where its devices are.
//!
//! Drivers take addresses from here instead of hard-coding them, so a new
//! board is a new file in this directory plus a cargo feature, and the
//! drivers stay the same. Exactly one board is compiled in; QEMU `virt`
//! is the default. See docs/hardware.md for the boards gen aims at.

mod qemu_virt;
pub use qemu_virt::*;

/// Where the interrupt controller lives. Which GIC version is present is
/// read from the hardware at boot (`gic::init`), so one kernel image runs
/// on QEMU `virt` with either `gic-version=2` or `gic-version=3`.
pub struct GicRegions {
    /// Distributor, used by both versions.
    pub distributor: usize,
    /// GICv2 CPU interface.
    pub cpu_interface: usize,
    /// GICv3 redistributors, one 128 KiB frame per core in core order.
    pub redistributors: usize,
}

/// Which EL1 timer gen ticks with.
#[allow(dead_code)] // each board uses one variant
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Timer {
    /// The EL1 physical timer (CNTP_*). QEMU `virt`, and any machine where
    /// gen owns EL2 or EL2 lets EL1 use it.
    Physical { irq: u32 },
    /// The virtual timer (CNTV_*). Where a vendor hypervisor owns EL2 (all
    /// production Snapdragon phones), EL1 may not touch the physical timer.
    Virtual { irq: u32 },
}
