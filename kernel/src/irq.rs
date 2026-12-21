//! Interrupt dispatch.

use core::arch::asm;

use crate::{gic, timer};

pub fn handle() {
    loop {
        let id = gic::acknowledge();
        if id >= gic::SPURIOUS {
            return;
        }
        match id {
            timer::IRQ => timer::on_tick(),
            // gen's virtual timer, armed only while a guest idles (vm.rs).
            id if id == crate::vm::TIMER_IRQ => crate::vm::on_timer_irq(),
            gic::KICK => {} // only to wake this core (vm.rs)
            other => crate::println!("gen: unexpected interrupt {other}"),
        }
        gic::end_of_interrupt(id);
    }
}

/// Let IRQs reach this core (clear the I bit in DAIF).
pub fn enable() {
    // SAFETY: the vector table and GIC are set up before this is called.
    unsafe { asm!("msr daifclr, #2") };
}
