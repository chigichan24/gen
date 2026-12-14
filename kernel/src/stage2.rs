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

use crate::isolation::{BLOCK_2M, GUEST_RAM_SIZE, GUEST_RAM_START};
#[cfg(kani)]
use crate::isolation::GUEST_RAM_END;

/// Where the guest's RAM starts in its own address space.
pub const GUEST_IPA_BASE: u64 = 0x4000_0000;
pub const GUEST_IPA_END: u64 = GUEST_IPA_BASE + GUEST_RAM_SIZE;
/// IPAs at or above this are outside VTCR_EL2.T0SZ = 25.
pub const IPA_LIMIT: u64 = 1 << 39;

// Stage-2 block descriptor bits (ARM DDI 0487, D8.3).
pub const VALID_BLOCK: u64 = 0b01;
pub const VALID_TABLE: u64 = 0b11;
pub const MEMATTR_NORMAL_WB: u64 = 0b1111 << 2;
pub const S2AP_RW: u64 = 0b11 << 6;
pub const INNER_SHAREABLE: u64 = 0b11 << 8;
pub const ACCESSED: u64 = 1 << 10;
pub const XN: u64 = 1 << 54;

/// The level 1 entry that covers the guest's RAM (1 GiB per entry).
pub const RAM_L1_INDEX: usize = (GUEST_IPA_BASE >> 30) as usize;

/// One 2 MiB block of guest RAM: normal memory, readable, writable and
/// executable by the guest.
pub const fn ram_block(index: u64) -> u64 {
    (GUEST_RAM_START + index * BLOCK_2M) | VALID_BLOCK | MEMATTR_NORMAL_WB | S2AP_RW | INNER_SHAREABLE | ACCESSED
}

/// Fill the guest's tables. `l2_table_pa` is where `l2` lives.
pub fn build(l1: &mut [u64; 512], l2: &mut [u64; 512], l2_table_pa: u64) {
    *l1 = [0; 512];
    *l2 = [0; 512];
    l1[RAM_L1_INDEX] = l2_table_pa | VALID_TABLE;
    let mut i = 0;
    while i < GUEST_RAM_SIZE / BLOCK_2M {
        l2[i as usize] = ram_block(i);
        i += 1;
    }
}

/// Turn a guest IPA in its RAM into gen's physical address for it, or
/// `None`. gen uses this to read what a guest hands it (a buffer, a
/// virtqueue); `walk` below agrees with it (`translate_matches_walk`).
pub const fn translate(ipa: u64, len: u64) -> Option<u64> {
    if ipa < GUEST_IPA_BASE || len > GUEST_IPA_END - GUEST_IPA_BASE {
        return None;
    }
    if ipa - GUEST_IPA_BASE > GUEST_IPA_END - GUEST_IPA_BASE - len {
        return None;
    }
    Some(ipa - GUEST_IPA_BASE + GUEST_RAM_START)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Walk {
    /// The guest's access reaches this physical address.
    Allowed { pa: u64, execute: bool },
    /// A stage-2 fault: the access exits to gen.
    Fault,
    /// The tables point somewhere this model does not follow.
    Unknown,
}

/// How the MMU translates `ipa` with these stage-2 tables. Stage 2 is
/// checked on every guest access whatever its own stage 1 says.
pub fn walk(l1: &[u64; 512], l2: &[u64; 512], l2_table_pa: u64, ipa: u64) -> Walk {
    if ipa >= IPA_LIMIT {
        return Walk::Fault;
    }
    const OA_MASK: u64 = 0x0000_ffff_ffff_f000;
    let d1 = l1[((ipa >> 30) & 0x1ff) as usize];
    let (desc, size) = match d1 & 0b11 {
        0b01 => (d1, 1 << 30),
        0b11 => {
            if d1 & OA_MASK != l2_table_pa {
                return Walk::Unknown;
            }
            let d2 = l2[((ipa >> 21) & 0x1ff) as usize];
            match d2 & 0b11 {
                0b01 => (d2, BLOCK_2M),
                0b11 => return Walk::Unknown,
                _ => return Walk::Fault,
            }
        }
        _ => return Walk::Fault,
    };
    if desc & ACCESSED == 0 || desc & S2AP_RW != S2AP_RW {
        return Walk::Fault; // access flag, or not readable and writable
    }
    let base = desc & OA_MASK & !(size - 1);
    Walk::Allowed { pa: base | (ipa & (size - 1)), execute: desc & XN == 0 }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::isolation::{RAM_START, USER_WINDOW};

    const L2_PA: u64 = 0x4020_0000;

    fn tables() -> ([u64; 512], [u64; 512]) {
        let mut l1 = [0; 512];
        let mut l2 = [0; 512];
        build(&mut l1, &mut l2, L2_PA);
        (l1, l2)
    }

    /// Whatever IPA a guest uses, it reaches only the guest region of RAM:
    /// never gen's kernel, a Cell's window, a device, or anything else.
    #[kani::proof]
    fn guest_reaches_only_its_ram() {
        let (l1, l2) = tables();
        let ipa: u64 = kani::any();
        match walk(&l1, &l2, L2_PA, ipa) {
            Walk::Allowed { pa, .. } => {
                kani::cover!(true);
                assert!(pa >= GUEST_RAM_START && pa < GUEST_RAM_END);
                assert!(pa == ipa - GUEST_IPA_BASE + GUEST_RAM_START);
                assert!(!(pa >= RAM_START && pa < GUEST_RAM_START)); // gen's RAM
                assert!(pa != USER_WINDOW);
            }
            Walk::Fault => kani::cover!(true),
            Walk::Unknown => panic!("the tables are outside the model"),
        }
    }

    /// All of the guest's RAM is usable by it, and nothing outside it is.
    #[kani::proof]
    fn guest_ram_is_exactly_mapped() {
        let (l1, l2) = tables();
        let ipa: u64 = kani::any();
        let inside = ipa >= GUEST_IPA_BASE && ipa < GUEST_IPA_END;
        kani::cover!(ipa == GUEST_IPA_BASE);
        kani::cover!(ipa == GUEST_IPA_END - 1);
        kani::cover!(ipa == GUEST_IPA_END);
        let w = walk(&l1, &l2, L2_PA, ipa);
        if inside {
            assert!(w == Walk::Allowed { pa: ipa - GUEST_IPA_BASE + GUEST_RAM_START, execute: true });
        } else {
            assert!(w == Walk::Fault);
        }
    }

    /// `translate`, which gen uses to read guest buffers, accepts exactly
    /// the ranges that lie in guest RAM and agrees with the MMU.
    #[kani::proof]
    fn translate_matches_walk() {
        let (l1, l2) = tables();
        let ipa: u64 = kani::any();
        let len: u64 = kani::any();
        let inside = len >= 1 && ipa >= GUEST_IPA_BASE && (ipa as u128) + (len as u128) <= GUEST_IPA_END as u128;
        kani::cover!(inside);
        kani::cover!(!inside && len >= 1);
        match translate(ipa, len) {
            Some(pa) => {
                assert!(len == 0 || inside);
                if len >= 1 {
                    assert!(walk(&l1, &l2, L2_PA, ipa) == Walk::Allowed { pa, execute: true });
                    let last = ipa + (len - 1);
                    match walk(&l1, &l2, L2_PA, last) {
                        Walk::Allowed { pa: p, .. } => assert!(p == pa + (len - 1)),
                        _ => panic!("the last byte is not mapped"),
                    }
                }
            }
            None => assert!(!inside),
        }
    }
}
