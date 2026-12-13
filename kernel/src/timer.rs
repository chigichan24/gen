//! The Arm generic timer (EL1 physical timer), used as the kernel tick.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

/// The physical timer's interrupt id on QEMU `virt` (PPI 14 = INTID 30).
pub const IRQ: u32 = 30;
pub const TICK_HZ: u64 = 10;

static TICKS: AtomicU64 = AtomicU64::new(0);

fn frequency() -> u64 {
    let f: u64;
    // SAFETY: reading the counter frequency has no side effects.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) f) };
    f
}

fn arm_next_tick() {
    let interval = frequency() / TICK_HZ;
    // SAFETY: programs this core's own timer.
    unsafe {
        asm!("msr cntp_tval_el0, {}", in(reg) interval);
        asm!("msr cntp_ctl_el0, {}", in(reg) 1u64); // enable, unmasked
    }
}

pub fn init() {
    crate::gic::enable(IRQ);
    arm_next_tick();
}

/// Called from the IRQ handler on every tick.
pub fn on_tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
    arm_next_tick();
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}
