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
    #[cfg(feature = "board-pixel8")]
    if !crate::zuma::on_tick() {
        arm_next_tick();
        return;
    }
    pet_watchdog();
    arm_next_tick();
}

/// Restart the board's watchdog count, if it has one. Both kinds of write
/// only restart the count (as Linux's qcom-wdt and s3c2410_wdt do), so they
/// are harmless when the bootloader left the watchdog off.
fn pet_watchdog() {
    // SAFETY: the board's watchdog MMIO regions.
    unsafe {
        match board::WATCHDOG {
            board::Watchdog::None => {}
            board::Watchdog::Qualcomm(base) => ((base + 4) as *mut u32).write_volatile(1),
            board::Watchdog::Samsung(bases) => {
                for &base in bases {
                    let reload = ((base + 4) as *const u32).read_volatile();
                    ((base + 8) as *mut u32).write_volatile(reload);
                }
            }
        }
    }
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}
