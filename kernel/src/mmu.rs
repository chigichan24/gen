//! Virtual memory: turn on the MMU with an identity map.
//!
//! Layout (4 KiB granule, 39-bit addresses, one level-1 and one level-2 table):
//!
//! | Range                     | Size     | Maps to          | Who may use it          |
//! | ------------------------- | -------- | ---------------- | ----------------------- |
//! | 0x0000_0000..0x4000_0000  | 1 GiB    | devices (MMIO)   | kernel only, no execute |
//! | 0x4000_0000..0x47e0_0000  | 126 MiB  | RAM: kernel      | kernel only             |
//! | 0x47e0_0000..0x4800_0000  | 2 MiB    | RAM: user window | EL0 and kernel, kernel cannot execute |
//! | 0x4800_0000..0x5800_0000  | 256 MiB  | RAM: guest       | kernel data, hypervisor boots only |
//! | 0x8000_0000.. N GiB       | 0-4 GiB  | RAM: guest, high | kernel data, the GiBs `check_memory` found |
//!
//! Everything else is unmapped, so a stray access faults instead of
//! silently touching memory. Cells run in the user window. The entries are
//! built by `isolation::build_tables`, whose guarantees are model-checked.

use core::arch::asm;

use crate::isolation::build_tables;
pub use crate::isolation::{USER_WINDOW, USER_WINDOW_SIZE};

#[repr(C, align(4096))]
struct Table([u64; 512]);

static mut LEVEL1: Table = Table([0; 512]);
static mut LEVEL2_RAM: Table = Table([0; 512]);
static mut GUEST_GIBS: u64 = 0;

/// Map gen's memory, and `guest_gibs` GiBs of high guest RAM
/// (`isolation::GUEST_HIGH_START`) that the board has.
pub fn init(guest_gibs: u64) {
    // SAFETY: runs once on the boot core before anything else uses the
    // tables, and the MMU is still off.
    unsafe {
        let l1 = &mut *(&raw mut LEVEL1);
        let l2 = &mut *(&raw mut LEVEL2_RAM);
        // The entries come from `isolation`, where Kani proves what they
        // allow (docs/verification.md).
        let guest_gibs = guest_gibs.min(crate::isolation::GUEST_HIGH_GIBS_MAX);
        *(&raw mut GUEST_GIBS) = guest_gibs;
        build_tables(&mut l1.0, &mut l2.0, &raw const LEVEL2_RAM as u64, guest_gibs);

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

/// How many GiBs of high guest RAM `init` mapped.
pub fn guest_gibs() -> u64 {
    // SAFETY: written once by `init`, before anything reads it.
    unsafe { *(&raw const GUEST_GIBS) }
}

/// Run `f` with `range` mapped read-only, cacheable and never executable,
/// then unmap it again. For reading what the bootloader left outside gen's
/// memory (the initial RAM disk) at cache speed, before any Cell or guest
/// runs; with the MMU off the same reads are uncached and take a minute.
/// GiBs that are already mapped (gen's own, devices) are left alone, so the
/// tables are exactly `isolation::build_tables`' again afterwards.
pub fn with_mapped_read_only<R>(start: u64, end: u64, f: impl FnOnce() -> R) -> R {
    const AP_EL1_RO: u64 = 0b10 << 6;
    let first = start / crate::isolation::BLOCK_1G;
    let last = (end.max(start + 1) - 1) / crate::isolation::BLOCK_1G;
    let mut added = [false; 512];
    // SAFETY: one core, before Cells or guests run; only entries that are
    // empty are filled, and they are emptied again below.
    unsafe {
        let l1 = &mut *(&raw mut LEVEL1);
        for gib in first..=last.min(511) {
            if l1.0[gib as usize] == 0 {
                l1.0[gib as usize] = (gib * crate::isolation::BLOCK_1G)
                    | crate::isolation::VALID_BLOCK
                    | crate::isolation::ATTR_NORMAL
                    | crate::isolation::INNER_SHAREABLE
                    | AP_EL1_RO
                    | crate::isolation::ACCESSED
                    | crate::isolation::PXN
                    | crate::isolation::UXN;
                added[gib as usize] = true;
            }
        }
        asm!("dsb ishst", "isb");
    }
    let r = f();
    // SAFETY: as above.
    unsafe {
        let l1 = &mut *(&raw mut LEVEL1);
        for (gib, &a) in added.iter().enumerate() {
            if a {
                l1.0[gib] = 0;
            }
        }
        asm!("dsb ishst", "tlbi vmalle1", "dsb ish", "isb");
    }
    r
}

/// Run `f` with `len` bytes of device registers at `pa`, outside the device
/// GiBs gen maps for good (`isolation::DEVICE_GIBS`), mapped as device
/// memory for gen's EL1 only. As in `with_cached_view`, the view is a 1 GiB
/// block at a free top-level slot, gone again afterwards; being device
/// memory, nothing in it is read unless `f` reads it.
#[cfg(feature = "board-pixel8")]
pub fn with_device_view<R>(pa: u64, len: usize, f: impl FnOnce(*const u8) -> R) -> R {
    const G: u64 = crate::isolation::BLOCK_1G;
    let gib = pa / G;
    assert!(len > 0 && (pa + len as u64 - 1) / G == gib, "the range must lie in one GiB");
    // SAFETY: one core; the slot is empty and emptied again below.
    let slot = unsafe {
        let l1 = &mut *(&raw mut LEVEL1);
        let slot = (64..512).rev().find(|&i| l1.0[i] == 0).expect("a free top-level slot");
        l1.0[slot] = crate::isolation::l1_device_entry(gib);
        asm!("dsb ishst", "isb");
        slot
    };
    let r = f((slot as u64 * G + (pa - gib * G)) as *const u8);
    // SAFETY: as above.
    unsafe {
        asm!("dsb sy");
        let l1 = &mut *(&raw mut LEVEL1);
        l1.0[slot] = 0;
        asm!("dsb ishst", "tlbi vmalle1", "dsb ish", "isb");
    }
    r
}

/// Run `f` with a cacheable view of `len` bytes of RAM at `pa` that gen
/// maps as device memory (a DMA buffer): reads of device memory are
/// uncached and one at a time, about a hundred times slower than a cached
/// copy. The view is a 1 GiB block at a free top-level slot, gen's EL1
/// only, never executable; its cache lines are invalidated first, so `f`
/// sees what the device wrote, and `f` must not write through it.
#[cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]
pub fn with_cached_view<R>(pa: u64, len: usize, f: impl FnOnce(*const u8) -> R) -> R {
    const G: u64 = crate::isolation::BLOCK_1G;
    let gib = pa / G;
    assert!(len > 0 && (pa + len as u64 - 1) / G == gib, "the range must lie in one GiB");
    // SAFETY: one core; the slot is empty and emptied again below.
    let slot = unsafe {
        let l1 = &mut *(&raw mut LEVEL1);
        let slot = (64..512).rev().find(|&i| l1.0[i] == 0).expect("a free top-level slot");
        l1.0[slot] = (gib * G)
            | crate::isolation::VALID_BLOCK
            | crate::isolation::ATTR_NORMAL
            | crate::isolation::INNER_SHAREABLE
            | crate::isolation::ACCESSED
            | crate::isolation::PXN
            | crate::isolation::UXN;
        asm!("dsb ishst", "isb");
        slot
    };
    let va = slot as u64 * G + (pa - gib * G);
    // Lines from an earlier view may still be cached: drop them (DC IVAC
    // counts as a write for permissions, so the view is writable).
    let mut line = va & !63;
    while line < va + len as u64 {
        // SAFETY: the line is mapped by the view.
        unsafe { asm!("dc ivac, {}", in(reg) line) };
        line += 64;
    }
    // SAFETY: completes the invalidation before the reads.
    unsafe { asm!("dsb sy") };
    let r = f(va as *const u8);
    // SAFETY: as above.
    unsafe {
        let l1 = &mut *(&raw mut LEVEL1);
        l1.0[slot] = 0;
        asm!("dsb ishst", "tlbi vmalle1", "dsb ish", "isb");
    }
    r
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
