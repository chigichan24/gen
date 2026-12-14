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
