//! Virtual memory: turn on the MMU with an identity map.
//!
//! Layout (4 KiB granule, 39-bit addresses, one level-1 and one level-2 table):
//!
//! | Range                     | Size     | Maps to          | Who may use it          |
//! | ------------------------- | -------- | ---------------- | ----------------------- |
//! | 0x0000_0000..0x4000_0000  | 1 GiB    | devices (MMIO)   | kernel only, no execute |
//! | 0x4000_0000..0x47e0_0000  | 126 MiB  | RAM: kernel      | kernel only             |
//! | 0x47e0_0000..0x4800_0000  | 2 MiB    | RAM: user window | EL0 and kernel, kernel cannot execute |
//!
//! Everything else is unmapped, so a stray access faults instead of
//! silently touching memory. The user window is where the first Cell will
//! live in roadmap step 2.

use core::arch::asm;

const RAM_START: u64 = 0x4000_0000;
const RAM_SIZE: u64 = 128 * 1024 * 1024; // matches `-m 128M`
const BLOCK_2M: u64 = 2 * 1024 * 1024;

pub const USER_WINDOW: u64 = RAM_START + RAM_SIZE - BLOCK_2M;
pub const USER_WINDOW_SIZE: u64 = BLOCK_2M;

// Descriptor bits.
const VALID_BLOCK: u64 = 0b01;
const VALID_TABLE: u64 = 0b11;
const ATTR_DEVICE: u64 = 0 << 2; // MAIR index 0
const ATTR_NORMAL: u64 = 1 << 2; // MAIR index 1
const AP_EL1_ONLY: u64 = 0b00 << 6;
const AP_EL0_RW: u64 = 0b01 << 6;
const INNER_SHAREABLE: u64 = 0b11 << 8;
const ACCESSED: u64 = 1 << 10;
const PXN: u64 = 1 << 53; // kernel may not execute
const UXN: u64 = 1 << 54; // user may not execute

#[repr(C, align(4096))]
struct Table([u64; 512]);

static mut LEVEL1: Table = Table([0; 512]);
static mut LEVEL2_RAM: Table = Table([0; 512]);

pub fn init() {
    // SAFETY: runs once on the boot core before anything else uses the
    // tables, and the MMU is still off.
    unsafe {
        let l1 = &mut *(&raw mut LEVEL1);
        let l2 = &mut *(&raw mut LEVEL2_RAM);

        l1.0[0] = 0 | VALID_BLOCK | ATTR_DEVICE | AP_EL1_ONLY | ACCESSED | PXN | UXN;
        l1.0[1] = (&raw const LEVEL2_RAM as u64) | VALID_TABLE;

        let normal = VALID_BLOCK | ATTR_NORMAL | INNER_SHAREABLE | ACCESSED;
        for i in 0..(RAM_SIZE / BLOCK_2M) {
            let addr = RAM_START + i * BLOCK_2M;
            l2.0[i as usize] = if addr == USER_WINDOW {
                addr | normal | AP_EL0_RW | PXN
            } else {
                addr | normal | AP_EL1_ONLY | UXN
            };
        }

        let mair: u64 = 0x04 | (0xff << 8); // 0: Device-nGnRE, 1: Normal write-back
        let tcr: u64 = 25            // T0SZ: 39-bit addresses
            | (0b01 << 8)           // IRGN0: write-back
            | (0b01 << 10)          // ORGN0: write-back
            | (0b11 << 12)          // SH0: inner shareable
            | (1 << 23)             // EPD1: no TTBR1 (upper half) yet
            | (0b010 << 32); // IPS: 40-bit physical addresses

        asm!(
            "msr mair_el1, {mair}",
            "msr tcr_el1, {tcr}",
            "msr ttbr0_el1, {ttbr}",
            "dsb ish",
            "tlbi vmalle1",
            "dsb ish",
            "isb",
            "mrs {tmp}, sctlr_el1",
            "orr {tmp}, {tmp}, #1",         // M: MMU on
            "orr {tmp}, {tmp}, #(1 << 2)",  // C: data cache
            "orr {tmp}, {tmp}, #(1 << 12)", // I: instruction cache
            "msr sctlr_el1, {tmp}",
            "isb",
            mair = in(reg) mair,
            tcr = in(reg) tcr,
            ttbr = in(reg) &raw const LEVEL1 as u64,
            tmp = out(reg) _,
        );
    }
}

/// Ask the MMU how it would translate `va` for a kernel read.
/// Returns the physical address, or `None` if the access would fault.
pub fn translate(va: u64) -> Option<u64> {
    let par: u64;
    // SAFETY: AT only queries the translation; it changes no mapping.
    unsafe {
        asm!("at s1e1r, {va}", "isb", "mrs {par}, par_el1", va = in(reg) va, par = out(reg) par);
    }
    if par & 1 != 0 {
        None
    } else {
        Some((par & 0x000f_ffff_ffff_f000) | (va & 0xfff))
    }
}
