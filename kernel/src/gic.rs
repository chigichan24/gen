//! Arm Generic Interrupt Controller, version 2 or 3.
//!
//! The distributor (GICD) decides which interrupts are delivered; each core
//! acknowledges and completes them through its CPU interface. In GICv2 that
//! interface is memory-mapped (GICC). In GICv3 it is a set of system
//! registers (ICC_*_EL1), and the per-core interrupts (SGIs and PPIs, such
//! as the timer) are configured in that core's redistributor (GICR).
//!
//! QEMU `virt` defaults to GICv2; phones with a recent SoC (Google Tensor
//! in the Pixel 6, for example) have GICv3. The version is read from the
//! distributor at boot, so the same kernel image runs on both.

use core::arch::asm;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::board;

const GICD_CTLR: usize = 0x000;
const GICD_IGROUPR: usize = 0x080;
const GICD_ISENABLER: usize = 0x100;
const GICD_IPRIORITYR: usize = 0x400;
const GICD_IROUTER: usize = 0x6000;
/// Peripheral ID2: bits [7:4] are the architecture version (ArchRev).
/// GICv2 puts it at 0xfe8 and GICv3 at 0xffe8.
const GICD_PIDR2_V2: usize = 0xfe8;
const GICD_PIDR2_V3: usize = 0xffe8;

const GICC_CTLR: usize = 0x000;
const GICC_PMR: usize = 0x004;
const GICC_IAR: usize = 0x00c;
const GICC_EOIR: usize = 0x010;

/// A redistributor is two 64 KiB frames: RD_base, then SGI_base.
const GICR_SGI: usize = 0x1_0000;
const GICR_WAKER: usize = 0x014;
const GICR_WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const GICR_WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;

/// Interrupt ids at or above this value mean "nothing pending".
pub const SPURIOUS: u32 = 1020;
/// Ids below this are private to a core (SGIs and PPIs).
const PRIVATE: u32 = 32;

/// 0 until `init`, then 2 or 3.
static VERSION: AtomicU8 = AtomicU8::new(0);

fn write(addr: usize, value: u32) {
    // SAFETY: callers pass GIC MMIO addresses from `board::GIC`.
    unsafe { (addr as *mut u32).write_volatile(value) }
}

fn read(addr: usize) -> u32 {
    // SAFETY: callers pass GIC MMIO addresses from `board::GIC`.
    unsafe { (addr as *const u32).read_volatile() }
}

/// The GIC architecture version, 2 or 3 (0 before `init`).
pub fn version() -> u8 {
    VERSION.load(Ordering::Relaxed)
}

/// Whether this CPU can use the GICv3 system-register interface: the
/// ID_AA64PFR0_EL1.GIC field says the registers are implemented.
fn has_system_registers() -> bool {
    let pfr0: u64;
    // SAFETY: reading an ID register has no side effects.
    unsafe { asm!("mrs {}, id_aa64pfr0_el1", out(reg) pfr0) };
    (pfr0 >> 24) & 0xf != 0
}

/// Read ArchRev from the distributor. A GICv2 distributor is only 4 KiB, so
/// the v3 offset is read only when the CPU says a v3 interface exists.
fn detect() -> u8 {
    let gicd = board::GIC.distributor;
    if has_system_registers() {
        let rev = (read(gicd + GICD_PIDR2_V3) >> 4) & 0xf;
        if rev >= 3 {
            return 3;
        }
    }
    let rev = (read(gicd + GICD_PIDR2_V2) >> 4) & 0xf;
    if rev == 2 || rev == 1 { 2 } else { panic!("gic: unknown architecture revision {rev}") }
}

pub fn init() {
    let version = detect();
    VERSION.store(version, Ordering::Relaxed);
    match version {
        3 => v3::init(),
        _ => {
            write(board::GIC.distributor + GICD_CTLR, 1);
            write(board::GIC.cpu_interface + GICC_PMR, 0xff); // let every priority through
            write(board::GIC.cpu_interface + GICC_CTLR, 1);
        }
    }
}

/// Enable one interrupt id at the highest priority, delivered to this core.
/// The SGI cores send each other to make one leave a guest or wake from
/// WFI (smp.rs, vm.rs); its handler does nothing.
pub const KICK: u32 = 8;

/// GICv3: set up this core's redistributor and CPU interface (a worker
/// core; gen's own is done by `init`).
pub fn init_this_core() {
    if version() == 3 {
        v3::init_this_core();
    }
}

/// GICv3: send SGI `id` to the core with MPIDR `mpidr` (Aff0 below 16).
pub fn send_sgi(id: u32, mpidr: u64) {
    let aff = |n: u32| (mpidr >> (8 * n)) & 0xff;
    let value = ((mpidr >> 32) & 0xff) << 48 | aff(2) << 32 | (id as u64 & 0xf) << 24 | aff(1) << 16 | 1 << (aff(0) & 0xf);
    // SAFETY: generates an interrupt; no other effect.
    unsafe { asm!("dsb ish", "msr icc_sgi1r_el1, {}", "isb", in(reg) value) };
}

pub fn enable(id: u32) {
    let gicd = board::GIC.distributor;
    let i = id as usize;
    if version() == 3 && id < PRIVATE {
        let sgi = v3::redistributor() + GICR_SGI;
        // SAFETY: byte-wide priority registers are allowed by the spec.
        unsafe { ((sgi + GICD_IPRIORITYR + i) as *mut u8).write_volatile(0) };
        write(sgi + GICD_IGROUPR, read(sgi + GICD_IGROUPR) | 1 << i);
        write(sgi + GICD_ISENABLER, 1 << i);
        return;
    }
    // SAFETY: byte-wide priority registers are allowed by the spec.
    unsafe { ((gicd + GICD_IPRIORITYR + i) as *mut u8).write_volatile(0) };
    if version() == 3 {
        let group = gicd + GICD_IGROUPR + (i / 32) * 4;
        write(group, read(group) | 1 << (i % 32));
        // Route to the core gen runs on (its affinity, Aff3 at bit 32).
        let mpidr: u64;
        // SAFETY: reading MPIDR_EL1 has no side effects.
        unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr) };
        let route = mpidr & 0xff_00ff_ffff;
        // SAFETY: GICD_IROUTER<n> is a 64-bit register in the distributor.
        unsafe { ((gicd + GICD_IROUTER + i * 8) as *mut u64).write_volatile(route) };
    }
    write(gicd + GICD_ISENABLER + (i / 32) * 4, 1 << (i % 32));
}

/// Take the highest-priority pending interrupt.
pub fn acknowledge() -> u32 {
    if version() == 3 {
        let iar: u64;
        // SAFETY: reading IAR acknowledges the interrupt, which the caller
        // completes with `end_of_interrupt`.
        unsafe { asm!("mrs {}, icc_iar1_el1", out(reg) iar) };
        iar as u32 & 0xff_ffff
    } else {
        read(board::GIC.cpu_interface + GICC_IAR) & 0x3ff
    }
}

/// Tell the GIC we finished handling `id`.
pub fn end_of_interrupt(id: u32) {
    if version() == 3 {
        // SAFETY: completes an interrupt this core acknowledged.
        unsafe { asm!("msr icc_eoir1_el1, {}", "isb", in(reg) id as u64) };
    } else {
        write(board::GIC.cpu_interface + GICC_EOIR, id);
    }
}

mod v3 {
    use super::*;

    /// This core's redistributor: the frame whose GICR_TYPER affinity is
    /// this core's (gen may run on any core: bigcore.rs). Frames are two
    /// 64 KiB pages, four with virtual LPIs (TYPER.VLPIS); the last one
    /// says so (TYPER.Last). Falls back to the first frame.
    pub fn redistributor() -> usize {
        let mpidr: u64;
        // SAFETY: reading MPIDR_EL1 has no side effects.
        unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr) };
        let me = ((mpidr >> 32) & 0xff) << 24 | (mpidr & 0xff_ffff);
        let mut rd = board::GIC.redistributors;
        for _ in 0..64 {
            // SAFETY: GICR_TYPER is a 64-bit register of a redistributor frame.
            let typer = unsafe { ((rd + 0x8) as *const u64).read_volatile() };
            if typer >> 32 == me {
                return rd;
            }
            if typer & (1 << 4) != 0 {
                break;
            }
            rd += if typer & (1 << 1) != 0 { 0x40000 } else { 0x20000 };
        }
        board::GIC.redistributors
    }

    pub fn init() {
        let gicd = board::GIC.distributor;
        // Affinity routing on, both group-1 enables (bits 0 and 1 cover
        // the secure and non-secure views of the register), so this works
        // with and without a separate secure world.
        write(gicd + GICD_CTLR, (1 << 4) | 0b11);
        while read(gicd + GICD_CTLR) & (1 << 31) != 0 {} // RWP: write pending
        init_this_core();
    }

    /// This core's redistributor and CPU interface (every core that takes
    /// interrupts: gen's, and workers', smp.rs).
    pub fn init_this_core() {
        let rd = redistributor();
        // Wake the redistributor so it forwards interrupts to the core.
        write(rd + GICR_WAKER, read(rd + GICR_WAKER) & !GICR_WAKER_PROCESSOR_SLEEP);
        while read(rd + GICR_WAKER) & GICR_WAKER_CHILDREN_ASLEEP != 0 {}

        // SAFETY: configures this core's own GIC CPU interface. SRE must be
        // set before any other ICC register is touched; an ISB makes it
        // take effect. If EL2 left ICC_SRE_EL2.Enable clear, the write is
        // ignored and the check below panics with a clear message.
        let sre: u64;
        unsafe {
            asm!(
                "mrs {t}, icc_sre_el1",
                "orr {t}, {t}, #1",
                "msr icc_sre_el1, {t}",
                "isb",
                "mrs {t}, icc_sre_el1",
                t = out(reg) sre,
            );
        }
        assert!(sre & 1 != 0, "gic: EL2 did not allow the GICv3 system registers at EL1");
        // SAFETY: as above.
        unsafe {
            asm!(
                "msr icc_pmr_el1, {pmr}",   // let every priority through
                "msr icc_bpr1_el1, xzr",    // no priority grouping
                "msr icc_igrpen1_el1, {on}", // deliver group-1 interrupts
                "isb",
                pmr = in(reg) 0xffu64,
                on = in(reg) 1u64,
            );
        }
    }
}
