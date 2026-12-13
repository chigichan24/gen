//! GICv2 interrupt controller as mapped on QEMU `virt` (the default model).
//!
//! The distributor (GICD) decides which interrupts are delivered; the CPU
//! interface (GICC) is where this core acknowledges and completes them.

const GICD: usize = 0x0800_0000;
const GICC: usize = 0x0801_0000;

const GICD_CTLR: usize = 0x000;
const GICD_ISENABLER: usize = 0x100;
const GICD_IPRIORITYR: usize = 0x400;

const GICC_CTLR: usize = 0x000;
const GICC_PMR: usize = 0x004;
const GICC_IAR: usize = 0x00c;
const GICC_EOIR: usize = 0x010;

/// Interrupt ids at or above this value mean "nothing pending".
pub const SPURIOUS: u32 = 1020;

fn write(addr: usize, value: u32) {
    // SAFETY: callers pass GIC MMIO addresses on QEMU `virt`.
    unsafe { (addr as *mut u32).write_volatile(value) }
}

fn read(addr: usize) -> u32 {
    // SAFETY: callers pass GIC MMIO addresses on QEMU `virt`.
    unsafe { (addr as *const u32).read_volatile() }
}

pub fn init() {
    write(GICD + GICD_CTLR, 1);
    write(GICC + GICC_PMR, 0xff); // let every priority through
    write(GICC + GICC_CTLR, 1);
}

/// Enable one interrupt id at the highest priority.
pub fn enable(id: u32) {
    let id = id as usize;
    // SAFETY: byte-wide priority registers are allowed by the GICv2 spec.
    unsafe { ((GICD + GICD_IPRIORITYR + id) as *mut u8).write_volatile(0) };
    write(GICD + GICD_ISENABLER + (id / 32) * 4, 1 << (id % 32));
}

/// Take the highest-priority pending interrupt.
pub fn acknowledge() -> u32 {
    read(GICC + GICC_IAR) & 0x3ff
}

/// Tell the GIC we finished handling `id`.
pub fn end_of_interrupt(id: u32) {
    write(GICC + GICC_EOIR, id);
}
