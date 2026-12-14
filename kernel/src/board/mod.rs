//! The machine gen runs on: where its devices are.
//!
//! Drivers take addresses from here instead of hard-coding them, so a new
//! board is a new file in this directory plus a cargo feature, and the
//! drivers stay the same. Exactly one board is compiled in: QEMU `virt` by
//! default, or the one a `board-*` feature names. The memory layout each
//! board uses (where RAM is, which address ranges are devices) is in
//! `isolation.rs`, next to the proofs about it. See docs/hardware.md.

#[cfg(not(any(feature = "board-pixel4", feature = "board-pixel8")))]
mod qemu_virt;
#[cfg(not(any(feature = "board-pixel4", feature = "board-pixel8")))]
pub use qemu_virt::*;

#[cfg(feature = "board-pixel4")]
mod pixel4;
#[cfg(feature = "board-pixel4")]
pub use pixel4::*;

#[cfg(feature = "board-pixel8")]
mod pixel8;
#[cfg(feature = "board-pixel8")]
pub use pixel8::*;

#[cfg(all(feature = "board-pixel4", feature = "board-pixel8"))]
compile_error!("choose one board feature");

/// Where the interrupt controller lives. Which GIC version is present is
/// read from the hardware at boot (`gic::init`), so one kernel image runs
/// on QEMU `virt` with either `gic-version=2` or `gic-version=3`.
pub struct GicRegions {
    /// Distributor, used by both versions.
    pub distributor: usize,
    /// GICv2 CPU interface (unused with a GICv3).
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

/// A framebuffer the bootloader left scanning out ("simple-framebuffer"):
/// gen draws into it and the display shows it, with no display driver.
/// Pixels are 32-bit, 0x00RRGGBB (little-endian B, G, R, X in memory).
#[derive(Clone, Copy)]
pub struct Framebuffer {
    pub base: usize,
    pub width: u32,
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
}

/// A watchdog the bootloader may leave running, which resets the phone
/// unless gen restarts its count (`timer::on_tick` does, on every tick).
#[allow(dead_code)] // each board uses one variant
#[derive(Clone, Copy)]
pub enum Watchdog {
    None,
    /// Qualcomm APSS watchdog: write 1 to the reset register (offset 4).
    Qualcomm(usize),
    /// Samsung-style watchdogs (Google Tensor): copy the reload value
    /// (WTDAT, offset 4) into the counter (WTCNT, offset 8).
    Samsung(&'static [usize]),
}

/// A register write that makes the display show the framebuffer: on
/// panels in DSI command mode the display controller sends a frame only
/// when triggered, and the bootloader may leave its trigger masked.
#[derive(Clone, Copy)]
pub struct DisplayKick {
    pub register: usize,
    pub value: u32,
}
