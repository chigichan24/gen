//! Move gen to the phone's fastest core before it starts anything.
//!
//! The Pixel 8's bootloader starts gen on a little core (Cortex-A520); the
//! SoC also has four middle cores and one Cortex-X4, several times faster.
//! gen runs on one core, and a guest's vCPU runs on gen's core, so the
//! fastest core is the one to be on. Right after it has read the device
//! tree, gen asks the firmware (PSCI CPU_ON, from EL2 so the new core
//! starts at EL2 too) to start the core the device tree lists as a
//! Cortex-X (or, as on the Pixel 8 where every core is "arm,armv9", the one
//! with the largest capacity-dmips-mhz) at gen's entry point, and the first core switches itself off.
//! The new core runs gen's boot from the start (relocation is a no-op by
//! then; `.bss` is cleared again), and finds the bootloader's arguments
//! here, in `.data`, which the MMU-off boot leaves alone.

use core::arch::asm;

const MAGIC: u64 = u64::from_le_bytes(*b"GENMOVED");
/// MAGIC, then the device tree and where the bootloader loaded gen. Not
/// zero-initialized, so it lives in `.data`, which a restart keeps.
static mut HANDOFF: [u64; 3] = [1, 0, 0];

/// The affinity fields of an MPIDR (Aff3, Aff2..Aff0).
pub fn affinity(mpidr: u64) -> u64 {
    mpidr & 0xff_00ff_ffff
}

pub fn mpidr() -> u64 {
    let m: u64;
    // SAFETY: reading MPIDR_EL1 has no side effects.
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) m) };
    m
}

/// On the core gen moved to: the bootloader's arguments the first core
/// left; elsewhere the ones passed in.
pub fn arrived(device_tree: usize, loaded_at: usize) -> (usize, usize, bool) {
    // SAFETY: one core runs at a time; the MMU is off, so these are plain
    // memory accesses that the first core's writes reached.
    unsafe {
        let h = &mut *(&raw mut HANDOFF);
        if core::ptr::read_volatile(&h[0]) == MAGIC {
            core::ptr::write_volatile(&mut h[0], 1);
            return (h[1] as usize, h[2] as usize, true);
        }
    }
    (device_tree, loaded_at, false)
}

/// Move to the core `fast` (an MPIDR) if gen is not on it; returns only if
/// gen stays on this core.
pub fn move_to(fast: Option<u64>, device_tree: usize, loaded_at: usize) {
    let Some(fast) = fast else {
        crate::println!("gen: the device tree names no fast core; staying on {:#x}", mpidr());
        return;
    };
    if affinity(fast) == affinity(mpidr()) {
        crate::println!("gen: on the fast core {:#x}", affinity(fast));
        return;
    }
    if !crate::hyp::available() || crate::guest::args().get("fast_core") == Some("0") {
        return;
    }
    unsafe extern "C" {
        static _start: u8;
    }
    // SAFETY: as in `arrived`.
    unsafe {
        let h = &mut *(&raw mut HANDOFF);
        core::ptr::write_volatile(&mut h[1], device_tree as u64);
        core::ptr::write_volatile(&mut h[2], loaded_at as u64);
        core::ptr::write_volatile(&mut h[0], MAGIC);
        asm!("dsb sy");
    }
    let entry = &raw const _start as u64;
    crate::println!("gen: moving from core {:#x} to the fast core {:#x}", affinity(mpidr()), affinity(fast));
    // PSCI CPU_ON (64-bit): target, entry point, context (x0 there).
    let r = crate::hyp::smc([0xc400_0003, fast, entry, device_tree as u64, 0]);
    if r[0] != 0 {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(&mut (*(&raw mut HANDOFF))[0], 1) };
        crate::println!("gen: CPU_ON failed ({:#x}); staying here", r[0]);
        return;
    }
    // This core is done: PSCI CPU_OFF, or sleep for good if that fails.
    // SAFETY: interrupts are masked this early; nothing returns here.
    unsafe {
        asm!("smc #0", inout("x0") 0x8400_0002u64 => _, options(nostack));
        loop {
            asm!("wfi");
        }
    }
}
