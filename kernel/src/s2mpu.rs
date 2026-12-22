//! What the Wi-Fi chip can reach: the tables of the S2MPU, the unit that
//! checks the physical address of every access by the devices behind it, as
//! plain functions.
//!
//! The unit (version 9, Tensor G3) looks an address up in two steps. A
//! register pair for each of the first 64 GiB says "nothing", "everything",
//! or "see this table"; the table has 4 bits for each 4 KiB page of its
//! GiB. gen allows one range of pages, the pool: its GiB gets a table, and
//! every other GiB says "nothing".
//!
//! Like `stage2.rs`, this file is pure and also compiles on the host, where
//! the harnesses at the bottom are model-checked with Kani. `allows` is the
//! model of how the unit reads the entries; the register layout is a fact
//! from Google's driver (`pkvm-s2mpu/common/kvm_s2mpu.h`).

pub const PAGE: u64 = 4096;
const GIB: u64 = 1 << 30;
/// The unit has entries for this many GiBs; an address above them faults.
pub const GIBS: u64 = 64;
/// These GiBs hold no RAM: their entries are fixed at "nothing".
pub const FIXED_GIBS: core::ops::Range<u64> = 4..34;

/// A table covers one GiB: 8 pages a word.
pub const TABLE_WORDS: usize = 32768;
pub const TABLE_SIZE: u64 = TABLE_WORDS as u64 * 4;

const PAGE_READ_WRITE: u32 = 0b1100; // bits 1:0: 4 KiB granule
const ATTR_TABLE: u32 = 1; // bit 3 clear: 4 KiB granule
const ATTR_NOTHING: u32 = 0;

/// A pool and where the table for its GiB lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    start: u64,
    end: u64,
    table: u64,
}

impl Plan {
    /// `None` unless the pool is whole pages in one GiB the unit can open,
    /// and the table is aligned to its size, below 64 GiB and outside the
    /// pool, so that the devices cannot change what they are allowed.
    pub const fn new(start: u64, end: u64, table: u64) -> Option<Plan> {
        if start >= end || start % PAGE != 0 || end % PAGE != 0 || end > GIBS * GIB {
            return None;
        }
        let gib = start / GIB;
        if (end - 1) / GIB != gib || (gib >= FIXED_GIBS.start && gib < FIXED_GIBS.end) {
            return None;
        }
        if table % TABLE_SIZE != 0 || table >= GIBS * GIB {
            return None;
        }
        if table < end && start < table + TABLE_SIZE {
            return None;
        }
        Some(Plan { start, end, table })
    }

    pub const fn table(&self) -> u64 {
        self.table
    }

    pub const fn contains(&self, pa: u64) -> bool {
        pa >= self.start && pa < self.end
    }

    /// The register pair for `gib`: the table's address, the attributes.
    pub const fn gib_entry(&self, gib: u64) -> (u32, u32) {
        if gib == self.start / GIB {
            ((self.table >> 4) as u32, ATTR_TABLE)
        } else {
            (0, ATTR_NOTHING)
        }
    }

    /// Word `index` of the table: the permissions of 8 pages.
    pub const fn word(&self, index: usize) -> u32 {
        let first = (self.start / GIB) * GIB + index as u64 * 8 * PAGE;
        let mut word = 0;
        let mut i = 0;
        while i < 8 {
            if self.contains(first + i * PAGE) {
                word |= PAGE_READ_WRITE << (4 * i);
            }
            i += 1;
        }
        word
    }
}

/// Does the unit let a read, or a write, of `pa` through? `entry` gives a
/// GiB's register pair and `word` the word at (table address, index).
pub fn allows(entry: impl Fn(u64) -> (u32, u32), word: impl Fn(u64, usize) -> u32, pa: u64, write: bool) -> bool {
    let gib = pa / GIB;
    if gib >= GIBS || FIXED_GIBS.contains(&gib) {
        return false;
    }
    let (address, attr) = entry(gib);
    let bits = if attr & 1 == 0 {
        (attr >> 1) & 0b11
    } else {
        let page = (pa % GIB) / PAGE;
        (word((address as u64) << 4, (page / 8) as usize) >> (4 * (page % 8) + 2)) & 0b11
    };
    bits & if write { 0b10 } else { 0b01 } != 0
}

/// A denied access, from the fault registers of one stream ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub pa: u64,
    pub write: bool,
    /// 1: the table could not be read, 2: not permitted, 4: no context.
    pub kind: u32,
}

impl Fault {
    pub const fn new(low: u32, high: u32, info: u32) -> Fault {
        Fault { pa: (high as u64) << 32 | low as u64, write: info & (1 << 20) != 0, kind: (info >> 21) & 0b111 }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    fn any_plan() -> Plan {
        let plan = Plan::new(kani::any(), kani::any(), kani::any());
        kani::assume(plan.is_some());
        plan.unwrap()
    }

    /// The unit's answer with the entries gen writes. A table elsewhere
    /// than gen's would be read as "everything", so the proof also needs
    /// the address in the entry to be right.
    fn answer(plan: &Plan, pa: u64, write: bool) -> bool {
        allows(
            |gib| plan.gib_entry(gib),
            |table, i| if table == plan.table() { plan.word(i) } else { u32::MAX },
            pa,
            write,
        )
    }

    /// For any pool, and any address: a device reads and writes the pool,
    /// all of it, and nothing else.
    #[kani::proof]
    #[kani::unwind(9)]
    fn devices_reach_exactly_the_pool() {
        let plan = any_plan();
        let pa: u64 = kani::any();
        let write: bool = kani::any();
        kani::cover!(plan.contains(pa) && write);
        kani::cover!(plan.contains(pa) && !write);
        kani::cover!(pa == plan.end);
        kani::cover!(pa.wrapping_add(1) == plan.start);
        kani::cover!(pa >= GIBS * GIB);
        kani::cover!(!plan.contains(pa) && pa / GIB == plan.start / GIB);
        assert!(answer(&plan, pa, write) == plan.contains(pa));
    }

    /// A device cannot reach the table that confines it.
    #[kani::proof]
    #[kani::unwind(9)]
    fn devices_cannot_reach_the_table() {
        let plan = any_plan();
        let offset: u64 = kani::any();
        kani::assume(offset < TABLE_SIZE);
        kani::cover!(plan.table() / GIB == plan.start / GIB);
        kani::cover!(plan.table() / GIB != plan.start / GIB);
        assert!(!answer(&plan, plan.table() + offset, kani::any()));
    }
}
