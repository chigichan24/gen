//! What a guest can reach: the stage-2 translation tables, as plain
//! functions.
//!
//! A guest under gen's hypervisor (`hyp.rs`, `vm.rs`) sees "intermediate
//! physical addresses" (IPAs). Stage 2 turns them into real physical
//! addresses, and it is the only thing between a guest and gen's memory.
//! The guest's RAM appears at the address Linux expects on QEMU `virt`
//! (`GUEST_IPA_BASE`) and is backed by the guest region of physical RAM,
//! which gen never uses for itself. Nothing else is mapped: every device a
//! guest sees is emulated by gen, so an access to it faults into gen.
//!
//! Like `isolation.rs`, this file is pure and compiles on the host too,
//! where the harnesses at the bottom are model-checked with Kani. `walk`
//! is the model of how the MMU reads these tables (stage 2, 4 KiB granule,
//! 39-bit IPA, starting at level 1, as `hyp_boot` sets VTCR_EL2).

use crate::isolation::{BLOCK_1G, BLOCK_2M, GUEST_HIGH_GIBS_MAX, GUEST_HIGH_START, GUEST_RAM_SIZE, GUEST_RAM_START};
#[cfg(kani)]
use crate::isolation::GUEST_RAM_END;

/// Where the guest's RAM starts in its own address space.
pub const GUEST_IPA_BASE: u64 = 0x4000_0000;
pub const GUEST_IPA_END: u64 = GUEST_IPA_BASE + GUEST_RAM_SIZE;
/// IPAs at or above this are outside VTCR_EL2.T0SZ = 25.
pub const IPA_LIMIT: u64 = 1 << 39;
/// Where the guest's high RAM (`isolation::GUEST_HIGH_START`, whole GiBs)
/// appears to it, if gen found any: the next GiB boundary after the first
/// 256 MiB, so each GiB is one level 1 block.
pub const GUEST_HIGH_IPA: u64 = 0x8000_0000;
const _: () = assert!(GUEST_HIGH_IPA >= GUEST_IPA_END && GUEST_HIGH_IPA % BLOCK_1G == 0);
const _: () = assert!(GUEST_HIGH_IPA + GUEST_HIGH_GIBS_MAX * BLOCK_1G <= IPA_LIMIT);

// Stage-2 descriptor bits (ARM DDI 0487, D8.3).
pub const VALID_BLOCK: u64 = 0b01;
pub const VALID_TABLE: u64 = 0b11; // also a valid page at level 3
pub const MEMATTR_NORMAL_WB: u64 = 0b1111 << 2;
pub const MEMATTR_DEVICE: u64 = 0b0001 << 2; // Device-nGnRE
pub const S2AP_RW: u64 = 0b11 << 6;
pub const INNER_SHAREABLE: u64 = 0b11 << 8;
pub const ACCESSED: u64 = 1 << 10;
pub const XN: u64 = 1 << 54;

/// The guest's GIC CPU interface, as on QEMU `virt` with GICv2, is the
/// hardware's virtual CPU interface (GICV): the guest acknowledges and
/// completes its interrupts there without exiting. It is the one device
/// page a guest reaches directly, two 4 KiB pages.
pub const GICC_IPA: u64 = 0x0801_0000;
pub const GICV_PA: u64 = 0x0804_0000;
pub const GICV_SIZE: u64 = 0x2000;

/// The level 1 entry that covers the guest's RAM (1 GiB per entry).
pub const RAM_L1_INDEX: usize = (GUEST_IPA_BASE >> 30) as usize;

/// The guest's stage-2 tables, in one page-aligned block so each table's
/// address follows from the first: `l1`, then `l2` for RAM, then `l2_dev`
/// and `l3_dev` for the GIC CPU interface.
#[repr(C, align(4096))]
pub struct Tables {
    pub l1: [u64; 512],
    pub l2: [u64; 512],
    pub l2_dev: [u64; 512],
    pub l3_dev: [u64; 512],
}

/// Physical addresses of the tables in a `Tables` at `base`.
pub const fn table_pas(base: u64) -> (u64, u64, u64) {
    (base + 0x1000, base + 0x2000, base + 0x3000)
}

/// One 2 MiB block of guest RAM: normal memory, readable, writable and
/// executable by the guest.
pub const fn ram_block(index: u64) -> u64 {
    (GUEST_RAM_START + index * BLOCK_2M) | VALID_BLOCK | MEMATTR_NORMAL_WB | S2AP_RW | INNER_SHAREABLE | ACCESSED
}

/// One GiB of high guest RAM, as one level 1 block.
pub const fn high_block(gib: u64) -> u64 {
    (GUEST_HIGH_START + gib * BLOCK_1G) | VALID_BLOCK | MEMATTR_NORMAL_WB | S2AP_RW | INNER_SHAREABLE | ACCESSED
}

/// One 4 KiB page of the GIC virtual CPU interface: device memory, never
/// executable.
pub const fn gicv_page(index: u64) -> u64 {
    (GICV_PA + index * 0x1000) | VALID_TABLE | MEMATTR_DEVICE | S2AP_RW | ACCESSED | XN
}

/// Fill the guest's tables, which live at physical address `base`.
/// `gicv` maps the GIC virtual CPU interface (GICv2 only); `gibs` GiBs of
/// high guest RAM are mapped (at most `GUEST_HIGH_GIBS_MAX`).
pub fn build(t: &mut Tables, base: u64, gicv: bool, gibs: u64) {
    let (l2_pa, l2_dev_pa, l3_dev_pa) = table_pas(base);
    t.l1 = [0; 512];
    t.l2 = [0; 512];
    t.l2_dev = [0; 512];
    t.l3_dev = [0; 512];
    t.l1[RAM_L1_INDEX] = l2_pa | VALID_TABLE;
    let mut i = 0;
    while i < GUEST_RAM_SIZE / BLOCK_2M {
        t.l2[i as usize] = ram_block(i);
        i += 1;
    }
    let mut k = 0;
    while k < gibs && k < GUEST_HIGH_GIBS_MAX {
        t.l1[((GUEST_HIGH_IPA >> 30) + k) as usize] = high_block(k);
        k += 1;
    }
    if gicv {
        t.l1[(GICC_IPA >> 30) as usize] = l2_dev_pa | VALID_TABLE;
        t.l2_dev[((GICC_IPA >> 21) & 0x1ff) as usize] = l3_dev_pa | VALID_TABLE;
        let mut p = 0;
        while p < GICV_SIZE / 0x1000 {
            t.l3_dev[(((GICC_IPA >> 12) & 0x1ff) + p) as usize] = gicv_page(p);
            p += 1;
        }
    }
}

/// Turn a guest IPA range in its RAM into gen's physical address for it,
/// or `None`, for a guest with `gibs` GiBs of high RAM. gen uses this to
/// read what a guest hands it (a buffer, a virtqueue); `walk` below agrees
/// with it (`translate_matches_walk`). A range must lie in one of the two
/// parts of guest RAM, which are not next to each other.
pub const fn translate(gibs: u64, ipa: u64, len: u64) -> Option<u64> {
    let gibs = if gibs < GUEST_HIGH_GIBS_MAX { gibs } else { GUEST_HIGH_GIBS_MAX };
    if let Some(offset) = offset_in(GUEST_IPA_BASE, GUEST_RAM_SIZE, ipa, len) {
        return Some(GUEST_RAM_START + offset);
    }
    if let Some(offset) = offset_in(GUEST_HIGH_IPA, gibs * BLOCK_1G, ipa, len) {
        return Some(GUEST_HIGH_START + offset);
    }
    None
}

/// `ipa - start` if `[ipa, ipa + len)` lies in `[start, start + size)`.
const fn offset_in(start: u64, size: u64, ipa: u64, len: u64) -> Option<u64> {
    if ipa < start || len > size || ipa - start > size - len {
        return None;
    }
    Some(ipa - start)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Walk {
    /// The guest's access reaches this physical address.
    Allowed { pa: u64, execute: bool, device: bool },
    /// A stage-2 fault: the access exits to gen.
    Fault,
    /// The tables point somewhere this model does not follow.
    Unknown,
}

/// How the MMU translates `ipa` with the tables in `t` at `base`. Stage 2
/// is checked on every guest access whatever its own stage 1 says.
pub fn walk(t: &Tables, base: u64, ipa: u64) -> Walk {
    if ipa >= IPA_LIMIT {
        return Walk::Fault;
    }
    const OA_MASK: u64 = 0x0000_ffff_ffff_f000;
    let (l2_pa, l2_dev_pa, l3_dev_pa) = table_pas(base);
    let d1 = t.l1[((ipa >> 30) & 0x1ff) as usize];
    let (desc, size) = match d1 & 0b11 {
        0b01 => (d1, 1 << 30),
        0b11 => {
            let l2 = if d1 & OA_MASK == l2_pa {
                &t.l2
            } else if d1 & OA_MASK == l2_dev_pa {
                &t.l2_dev
            } else {
                return Walk::Unknown;
            };
            let d2 = l2[((ipa >> 21) & 0x1ff) as usize];
            match d2 & 0b11 {
                0b01 => (d2, BLOCK_2M),
                0b11 => {
                    if d2 & OA_MASK != l3_dev_pa {
                        return Walk::Unknown;
                    }
                    let d3 = t.l3_dev[((ipa >> 12) & 0x1ff) as usize];
                    if d3 & 0b11 != 0b11 {
                        return Walk::Fault; // level 3 has only pages
                    }
                    (d3, 0x1000)
                }
                _ => return Walk::Fault,
            }
        }
        _ => return Walk::Fault,
    };
    if desc & ACCESSED == 0 || desc & S2AP_RW != S2AP_RW {
        return Walk::Fault; // access flag, or not readable and writable
    }
    let base = desc & OA_MASK & !(size - 1);
    Walk::Allowed {
        pa: base | (ipa & (size - 1)),
        execute: desc & XN == 0,
        device: (desc >> 2) & 0b1111 == 0b0001,
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::isolation::{in_guest_high, RAM_START, USER_WINDOW};

    const BASE: u64 = 0x4020_0000;

    /// Any number of high GiBs gen may have found (more than the maximum
    /// included: `build` must cap it).
    fn any_gibs() -> u64 {
        let gibs: u64 = kani::any();
        kani::assume(gibs <= GUEST_HIGH_GIBS_MAX + 1);
        gibs
    }

    fn capped(gibs: u64) -> u64 {
        if gibs < GUEST_HIGH_GIBS_MAX { gibs } else { GUEST_HIGH_GIBS_MAX }
    }

    fn tables(gicv: bool, gibs: u64) -> Tables {
        let mut t = Tables { l1: [0; 512], l2: [0; 512], l2_dev: [0; 512], l3_dev: [0; 512] };
        build(&mut t, BASE, gicv, gibs);
        t
    }

    fn in_gicv(pa: u64) -> bool {
        pa >= GICV_PA && pa < GICV_PA + GICV_SIZE
    }

    fn in_high_ipa(ipa: u64, gibs: u64) -> bool {
        ipa >= GUEST_HIGH_IPA && ipa - GUEST_HIGH_IPA < capped(gibs) * BLOCK_1G
    }

    /// Whatever IPA a guest uses, it reaches only its own RAM (the guest
    /// region, and the high GiBs gen found), or (with GICv2) the GIC
    /// virtual CPU interface as device memory it cannot execute: never
    /// gen's kernel, a Cell's window, another device, or anything else.
    #[kani::proof]
    fn guest_reaches_only_its_ram() {
        let gicv: bool = kani::any();
        let gibs = any_gibs();
        let t = tables(gicv, gibs);
        let ipa: u64 = kani::any();
        match walk(&t, BASE, ipa) {
            Walk::Allowed { pa, execute, device } => {
                if in_gicv(pa) {
                    kani::cover!(true);
                    assert!(gicv);
                    assert!(device && !execute);
                    assert!(pa == ipa - GICC_IPA + GICV_PA);
                } else if pa >= GUEST_RAM_START && pa < GUEST_RAM_END {
                    kani::cover!(true);
                    assert!(pa == ipa - GUEST_IPA_BASE + GUEST_RAM_START);
                    assert!(!device);
                } else {
                    kani::cover!(true);
                    assert!(in_guest_high(pa, capped(gibs)));
                    assert!(pa == ipa - GUEST_HIGH_IPA + GUEST_HIGH_START);
                    assert!(!device);
                }
                assert!(!(pa >= RAM_START && pa < GUEST_RAM_START)); // gen's RAM
                assert!(pa != USER_WINDOW);
            }
            Walk::Fault => kani::cover!(true),
            Walk::Unknown => panic!("the tables are outside the model"),
        }
    }

    /// All of the guest's RAM is usable by it, and outside it only the GIC
    /// CPU interface pages are mapped.
    #[kani::proof]
    fn guest_ram_is_exactly_mapped() {
        let gicv: bool = kani::any();
        let gibs = any_gibs();
        let t = tables(gicv, gibs);
        let ipa: u64 = kani::any();
        let ram = ipa >= GUEST_IPA_BASE && ipa < GUEST_IPA_END;
        let high = in_high_ipa(ipa, gibs);
        let gicc = ipa >= GICC_IPA && ipa < GICC_IPA + GICV_SIZE;
        kani::cover!(ipa == GUEST_IPA_BASE);
        kani::cover!(ipa == GUEST_IPA_END - 1);
        kani::cover!(ipa == GUEST_IPA_END);
        kani::cover!(gicc && gicv);
        kani::cover!(ipa == GICC_IPA + GICV_SIZE);
        kani::cover!(gibs == 0 && ipa == GUEST_HIGH_IPA);
        kani::cover!(gibs == 1 && ipa == GUEST_HIGH_IPA + BLOCK_1G - 1);
        kani::cover!(gibs == 1 && ipa == GUEST_HIGH_IPA + BLOCK_1G);
        kani::cover!(gibs > GUEST_HIGH_GIBS_MAX && ipa == GUEST_HIGH_IPA + GUEST_HIGH_GIBS_MAX * BLOCK_1G);
        let w = walk(&t, BASE, ipa);
        if ram {
            assert!(w == Walk::Allowed { pa: ipa - GUEST_IPA_BASE + GUEST_RAM_START, execute: true, device: false });
        } else if high {
            assert!(w == Walk::Allowed { pa: ipa - GUEST_HIGH_IPA + GUEST_HIGH_START, execute: true, device: false });
        } else if gicc && gicv {
            assert!(w == Walk::Allowed { pa: ipa - GICC_IPA + GICV_PA, execute: false, device: true });
        } else {
            assert!(w == Walk::Fault);
        }
    }

    /// `translate`, which gen uses to read guest buffers, accepts exactly
    /// the ranges that lie in one part of guest RAM and agrees with the
    /// MMU at both ends.
    #[kani::proof]
    fn translate_matches_walk() {
        let gibs = any_gibs();
        let t = tables(true, gibs);
        let ipa: u64 = kani::any();
        let len: u64 = kani::any();
        let end = (ipa as u128) + (len as u128);
        let in_low = ipa >= GUEST_IPA_BASE && end <= GUEST_IPA_END as u128;
        let high_end = GUEST_HIGH_IPA as u128 + (capped(gibs) * BLOCK_1G) as u128;
        let in_high = ipa >= GUEST_HIGH_IPA && end <= high_end;
        let inside = len >= 1 && (in_low || in_high);
        kani::cover!(inside && in_low);
        kani::cover!(inside && in_high);
        kani::cover!(!inside && len >= 1);
        // A range from the end of the first part into the high part.
        kani::cover!(gibs >= 1 && ipa == GUEST_IPA_END - 1 && len == GUEST_HIGH_IPA - GUEST_IPA_END + 2);
        match translate(gibs, ipa, len) {
            Some(pa) => {
                assert!(len == 0 || inside);
                if len >= 1 {
                    assert!(walk(&t, BASE, ipa) == Walk::Allowed { pa, execute: true, device: false });
                    let last = ipa + (len - 1);
                    match walk(&t, BASE, last) {
                        Walk::Allowed { pa: p, .. } => assert!(p == pa + (len - 1)),
                        _ => panic!("the last byte is not mapped"),
                    }
                }
            }
            None => assert!(!inside),
        }
    }
}
