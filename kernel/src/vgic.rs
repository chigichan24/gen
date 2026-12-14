//! The guest's interrupt controller (GICv2).
//!
//! A guest gets the hardware's virtual CPU interface (GICV, mapped by
//! `stage2.rs`): it acknowledges and completes interrupts there without
//! exiting. Its distributor is emulated here, from the register writes
//! that trap into gen, and decides which interrupts the guest wants.
//! gen raises an interrupt in the guest by writing a list register in the
//! hypervisor control interface (GICH). Virtual interrupts are delivered
//! only while a guest runs (HCR_EL2.IMO), so gen can leave the list
//! registers as they are while it runs itself.

/// The guest's distributor, as on QEMU `virt`.
pub const GICD_IPA: u64 = 0x0800_0000;
pub const GICD_SIZE: u64 = 0x1_0000;
/// Interrupts the guest's distributor has: SGIs, PPIs, and 32 SPIs.
pub const LINES: usize = 64;

/// The hypervisor control interface on QEMU `virt` (GICv2 with
/// `virtualization=on`).
const GICH: usize = 0x0803_0000;
const GICH_HCR: usize = 0x000;
const GICH_VTR: usize = 0x004;
const GICH_ELRSR0: usize = 0x030;
const GICH_LR0: usize = 0x100;

const LR_PENDING: u32 = 0b01 << 28;
const LR_STATE: u32 = 0b11 << 28;

pub struct Distributor {
    ctlr: u32,
    enabled: [u32; LINES / 32],
    group: [u32; LINES / 32],
    priority: [u8; LINES],
    targets: [u8; LINES],
    config: [u32; LINES / 16],
    list_registers: usize,
}

fn gich_read(offset: usize) -> u32 {
    // SAFETY: GICH MMIO on QEMU `virt`, mapped as a device for gen.
    unsafe { ((GICH + offset) as *const u32).read_volatile() }
}

fn gich_write(offset: usize, value: u32) {
    // SAFETY: as for `gich_read`.
    unsafe { ((GICH + offset) as *mut u32).write_volatile(value) }
}

impl Distributor {
    /// A distributor with everything disabled, and the hardware's virtual
    /// CPU interface turned on with empty list registers.
    pub fn new() -> Distributor {
        let list_registers = (gich_read(GICH_VTR) & 0x3f) as usize + 1;
        for i in 0..list_registers {
            gich_write(GICH_LR0 + 4 * i, 0);
        }
        gich_write(GICH_HCR, 1); // En
        Distributor {
            ctlr: 0,
            enabled: [0; LINES / 32],
            group: [0; LINES / 32],
            priority: [0; LINES],
            targets: [0; LINES],
            config: [0; LINES / 16],
            list_registers,
        }
    }

    /// Does the guest want interrupt `id` delivered?
    pub fn wants(&self, id: u32) -> bool {
        let id = id as usize;
        id < LINES && self.ctlr & 1 != 0 && self.enabled[id / 32] & (1 << (id % 32)) != 0
    }

    /// Is `id` in a list register, pending or active? A level-triggered
    /// interrupt is raised again only once the guest has completed it.
    pub fn in_flight(&self, id: u32) -> bool {
        (0..self.list_registers).any(|i| {
            let lr = gich_read(GICH_LR0 + 4 * i);
            lr & LR_STATE != 0 && lr & 0x3ff == id
        })
    }

    /// Is any interrupt waiting for the guest to take it?
    pub fn any_pending(&self) -> bool {
        (0..self.list_registers).any(|i| gich_read(GICH_LR0 + 4 * i) & LR_STATE == LR_PENDING)
    }

    /// Raise `id` in the guest if it wants it and it is not already in
    /// flight. Returns whether it is now pending or active there.
    pub fn raise(&mut self, id: u32) -> bool {
        if !self.wants(id) {
            return false;
        }
        if self.in_flight(id) {
            return true;
        }
        let empty = gich_read(GICH_ELRSR0);
        let Some(slot) = (0..self.list_registers).find(|i| empty & (1 << i) != 0) else {
            return false; // all busy: raised again on a later exit
        };
        let priority = (self.priority[id as usize] >> 3) as u32;
        gich_write(GICH_LR0 + 4 * slot, LR_PENDING | (priority << 23) | id);
        true
    }

    /// A trapped read of the distributor register at `offset`.
    pub fn read(&self, offset: u64, size: u64) -> u64 {
        let o = offset as usize;
        let word = |regs: &[u32], base: usize| regs.get((o - base) / 4).copied().unwrap_or(0) as u64;
        let bytes = |regs: &[u8], base: usize| {
            let mut v = 0u64;
            for i in 0..size as usize {
                v |= (*regs.get(o - base + i).unwrap_or(&0) as u64) << (8 * i);
            }
            v
        };
        match o {
            0x000 => self.ctlr as u64,
            0x004 => (LINES / 32 - 1) as u64, // TYPER: ITLinesNumber, one CPU
            0x008 => 0x0200_043b,             // IIDR: Arm
            0x080..=0x0bf => word(&self.group, 0x080),
            0x100..=0x17f => word(&self.enabled, 0x100),
            0x180..=0x1ff => word(&self.enabled, 0x180),
            0x400..=0x7ff => bytes(&self.priority, 0x400),
            0x800..=0x81f => {
                // SGIs and PPIs target this CPU and cannot be changed.
                let mut v = 0u64;
                for i in 0..size as usize {
                    let n = o - 0x800 + i;
                    let t = if n < 32 { 1 } else { *self.targets.get(n).unwrap_or(&0) as u64 };
                    v |= t << (8 * i);
                }
                v
            }
            0x820..=0xbff => bytes(&self.targets, 0x800),
            0xc00..=0xcff => word(&self.config, 0xc00),
            0xfe8 => 0x2b, // PIDR2: architecture version 2
            _ => 0,
        }
    }

    /// A trapped write of `value` to the distributor register at `offset`.
    pub fn write(&mut self, offset: u64, size: u64, value: u64) {
        let o = offset as usize;
        let value32 = value as u32;
        let index = |base: usize| (o - base) / 4;
        match o {
            0x000 => self.ctlr = value32 & 1,
            0x080..=0x0bf => {
                if let Some(r) = self.group.get_mut(index(0x080)) {
                    *r = value32;
                }
            }
            0x100..=0x17f => {
                if let Some(r) = self.enabled.get_mut(index(0x100)) {
                    *r |= value32;
                }
            }
            0x180..=0x1ff => {
                if let Some(r) = self.enabled.get_mut(index(0x180)) {
                    *r &= !value32;
                }
            }
            0x400..=0x7ff => {
                for i in 0..size as usize {
                    if let Some(p) = self.priority.get_mut(o - 0x400 + i) {
                        *p = (value >> (8 * i)) as u8;
                    }
                }
            }
            0x820..=0xbff => {
                for i in 0..size as usize {
                    if let Some(t) = self.targets.get_mut(o - 0x800 + i) {
                        *t = (value >> (8 * i)) as u8;
                    }
                }
            }
            0xc00..=0xcff => {
                if let Some(r) = self.config.get_mut(index(0xc00)) {
                    *r = value32;
                }
            }
            // Pending, active, SGIs: one CPU and no SGIs to send.
            _ => {}
        }
    }
}
