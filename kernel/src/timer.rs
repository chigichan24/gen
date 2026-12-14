//! The kernel tick, from the Arm generic timer the board names
//! (`board::TIMER`): the EL1 physical timer or the virtual timer.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::board::{self, Timer};

/// The timer's interrupt id.
pub const IRQ: u32 = match board::TIMER {
    Timer::Physical { irq } | Timer::Virtual { irq } => irq,
};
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
    // SAFETY: programs this core's own timer: enabled, unmasked.
    unsafe {
        match board::TIMER {
            Timer::Physical { .. } => asm!(
                "msr cntp_tval_el0, {i}",
                "msr cntp_ctl_el0, {on}",
                i = in(reg) interval,
                on = in(reg) 1u64,
            ),
            Timer::Virtual { .. } => asm!(
                "msr cntv_tval_el0, {i}",
                "msr cntv_ctl_el0, {on}",
                i = in(reg) interval,
                on = in(reg) 1u64,
            ),
        }
    }
}

pub fn init() {
    crate::gic::enable(IRQ);
    arm_next_tick();
}

/// Called from the IRQ handler on every tick.
pub fn on_tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
    pet_watchdog();
    arm_next_tick();
}

/// Restart the board's watchdog count, if it has one. Writing 1 to the
/// reset register (offset 4, as in Linux's qcom-wdt) does nothing else, so
/// it is harmless when the bootloader left the watchdog off.
fn pet_watchdog() {
    if let Some(base) = board::WATCHDOG_QCOM {
        // SAFETY: the board's watchdog MMIO region.
        unsafe { ((base + 4) as *mut u32).write_volatile(1) };
    }
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}
