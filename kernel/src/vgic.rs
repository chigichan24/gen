//! The guest's interrupt controller: GICv2 or GICv3, matching the host.
//!
//! A guest acknowledges and completes its interrupts on a virtual CPU
//! interface the hardware provides, without exiting: with GICv2 the GICV
//! frame (mapped by `stage2.rs`), with GICv3 the ICC_* system registers,
//! which the hardware redirects to their virtual versions while a guest
//! runs (HCR_EL2.IMO). Its distributor (and with GICv3 its redistributor)
//! is emulated here, from the register accesses that trap into gen, and
//! decides which interrupts the guest wants. gen raises an interrupt by
//! writing a list register: GICv2's are in the hypervisor control frame
//! (GICH), which gen at EL1 writes directly; GICv3's are ICH_LR<n>_EL2
//! system registers, which only EL2 can reach, so gen writes them in the
//! guest's `Context` and EL2 loads them on entry and saves them on exit
//! (`hyp.rs`). Virtual interrupts are delivered only while a guest runs.

use crate::hyp::{Context, ICH_LRS};

/// The guest's distributor, as on QEMU `virt`.
pub const GICD_IPA: u64 = 0x0800_0000;
pub const GICD_SIZE: u64 = 0x1_0000;
/// GICv3: the guest's one redistributor (RD_base and SGI_base frames).
pub const GICR_IPA: u64 = 0x080a_0000;
pub const GICR_SIZE: u64 = 0x2_0000;
/// Interrupts the guest's distributor has: SGIs, PPIs, and 32 SPIs.
pub const LINES: usize = 64;

/// The GICv2 hypervisor control interface on QEMU `virt`.
const GICH: usize = 0x0803_0000;
const GICH_HCR: usize = 0x000;
const GICH_VTR: usize = 0x004;
const GICH_LR0: usize = 0x100;

pub struct Distributor {
    v3: bool,
    ctlr: u32,
    enabled: [u32; LINES / 32],
    group: [u32; LINES / 32],
    priority: [u8; LINES],
    targets: [u8; LINES],
    config: [u32; LINES / 16],
    /// GICv3 redistributor: GICR_WAKER.ProcessorSleep.
    asleep: bool,
    /// GICv2: how many list registers GICH has.
    gich_lrs: usize,
}

fn gich_read(offset: usize) -> u32 {
    // SAFETY: GICH MMIO on QEMU `virt`, mapped as a device for gen.
    unsafe { ((GICH + offset) as *const u32).read_volatile() }
}

fn gich_write(offset: usize, value: u32) {
    // SAFETY: as for `gich_read`.
    unsafe { ((GICH + offset) as *mut u32).write_volatile(value) }
}

/// One list register, in a form common to both versions.
#[derive(Clone, Copy)]
struct Lr {
    id: u32,
    /// 0 invalid, 1 pending, 2 active, 3 pending and active.
    state: u32,
}

impl Distributor {
    /// A distributor with everything disabled, and the guest's virtual CPU
    /// interface turned on with empty list registers. With GICv3 that
    /// state lives in `ctx`.
    pub fn new(v3: bool, ctx: &mut Context) -> Distributor {
        let mut gich_lrs = 0;
        if v3 {
            ctx.gic3 = 1;
            ctx.ich_hcr = 1; // En
            ctx.ich_vmcr = 0;
            ctx.ich_lr = [0; ICH_LRS];
        } else {
            gich_lrs = (gich_read(GICH_VTR) & 0x3f) as usize + 1;
            for i in 0..gich_lrs {
                gich_write(GICH_LR0 + 4 * i, 0);
            }
            gich_write(GICH_HCR, 1); // En
        }
        Distributor {
            v3,
            ctlr: 0,
            enabled: [0; LINES / 32],
            group: [0; LINES / 32],
            priority: [0; LINES],
            targets: [0; LINES],
            config: [0; LINES / 16],
            asleep: true,
            gich_lrs,
        }
    }

    pub fn is_v3(&self) -> bool {
        self.v3
    }

    fn lr_count(&self) -> usize {
        if self.v3 { ICH_LRS } else { self.gich_lrs }
    }

    fn lr(&self, ctx: &Context, i: usize) -> Lr {
        if self.v3 {
            let v = ctx.ich_lr[i];
            Lr { id: v as u32, state: (v >> 62) as u32 }
        } else {
            let v = gich_read(GICH_LR0 + 4 * i);
            Lr { id: v & 0x3ff, state: (v >> 28) & 0b11 }
        }
    }

    fn set_pending(&self, ctx: &mut Context, i: usize, id: u32, priority: u8) {
        if self.v3 {
            // State pending, Group 1, priority, vINTID.
            ctx.ich_lr[i] = (0b01 << 62) | (1 << 60) | ((priority as u64) << 48) | id as u64;
        } else {
            gich_write(GICH_LR0 + 4 * i, (0b01 << 28) | (((priority >> 3) as u32) << 23) | id);
        }
    }

    /// Does the guest want interrupt `id` delivered?
    pub fn wants(&self, id: u32) -> bool {
        let id = id as usize;
        // GICv2: Enable (bit 0). GICv3 with affinity routing: EnableGrp1
        // (bit 1); Linux uses group 1 only.
        let on = if self.v3 { self.ctlr & 0b10 != 0 } else { self.ctlr & 1 != 0 };
        id < LINES && on && self.enabled[id / 32] & (1 << (id % 32)) != 0
    }

    /// Is `id` in a list register, pending or active? A level-triggered
    /// interrupt is raised again only once the guest has completed it.
    pub fn in_flight(&self, ctx: &Context, id: u32) -> bool {
        (0..self.lr_count()).any(|i| {
            let lr = self.lr(ctx, i);
            lr.state != 0 && lr.id == id
        })
    }

    /// Is any interrupt waiting for the guest to take it?
    pub fn any_pending(&self, ctx: &Context) -> bool {
        (0..self.lr_count()).any(|i| self.lr(ctx, i).state == 1)
    }

    /// Raise `id` in the guest if it wants it and it is not already in
    /// flight. Returns whether it is now pending or active there.
    pub fn raise(&mut self, ctx: &mut Context, id: u32) -> bool {
        if !self.wants(id) {
            return false;
        }
        if self.in_flight(ctx, id) {
            return true;
        }
        let Some(slot) = (0..self.lr_count()).find(|&i| self.lr(ctx, i).state == 0) else {
            return false; // all busy: raised again on a later exit
        };
        self.set_pending(ctx, slot, id, self.priority[id as usize]);
        true
    }

    /// Raise `id` as a new event, like an edge: if the guest is still
    /// handling the last one (active in a list register), it is made
    /// pending as well, so the guest takes it again once it completes that
    /// one. The virtual timer is raised this way: gen masks it once raised,
    /// so an expiry folded into the active one would be lost for good.
    pub fn raise_event(&mut self, ctx: &mut Context, id: u32) -> bool {
        if !self.wants(id) {
            return false;
        }
        if let Some(i) = (0..self.lr_count()).find(|&i| {
            let lr = self.lr(ctx, i);
            lr.state != 0 && lr.id == id
        }) {
            if self.lr(ctx, i).state == 2 {
                self.add_pending(ctx, i);
            }
            return true;
        }
        self.raise(ctx, id)
    }

    /// List register `i`, active, becomes active and pending.
    fn add_pending(&self, ctx: &mut Context, i: usize) {
        if self.v3 {
            ctx.ich_lr[i] |= 0b01 << 62;
        } else {
            gich_write(GICH_LR0 + 4 * i, gich_read(GICH_LR0 + 4 * i) | (0b01 << 28));
        }
    }

    /// Raise a software-generated interrupt the guest sent itself (the
    /// guest has one CPU, so every SGI targets it).
    pub fn sgi(&mut self, ctx: &mut Context, id: u32) {
        if id < 16 {
            self.raise(ctx, id);
        }
    }

    fn bytes(regs: &[u8], at: usize, size: u64) -> u64 {
        let mut v = 0u64;
        for i in 0..size as usize {
            v |= (*regs.get(at + i).unwrap_or(&0) as u64) << (8 * i);
        }
        v
    }

    fn set_bytes(regs: &mut [u8], at: usize, size: u64, value: u64) {
        for i in 0..size as usize {
            if let Some(r) = regs.get_mut(at + i) {
                *r = (value >> (8 * i)) as u8;
            }
        }
    }

    /// Reads of the registers both the distributor and (GICv3) the SGI
    /// frame of the redistributor have: `base` is the first interrupt the
    /// frame covers registers for.
    fn read_common(&self, o: usize, size: u64) -> Option<u64> {
        let word = |regs: &[u32], base: usize| regs.get((o - base) / 4).copied().unwrap_or(0) as u64;
        Some(match o {
            0x080..=0x0bf => word(&self.group, 0x080),
            0x100..=0x17f => word(&self.enabled, 0x100),
            0x180..=0x1ff => word(&self.enabled, 0x180),
            0x400..=0x7ff => Self::bytes(&self.priority, o - 0x400, size),
            0xc00..=0xcff => word(&self.config, 0xc00),
            _ => return None,
        })
    }

    fn write_common(&mut self, o: usize, size: u64, value: u64) -> bool {
        let v = value as u32;
        let index = |base: usize| (o - base) / 4;
        match o {
            0x080..=0x0bf => {
                if let Some(r) = self.group.get_mut(index(0x080)) {
                    *r = v;
                }
            }
            0x100..=0x17f => {
                if let Some(r) = self.enabled.get_mut(index(0x100)) {
                    *r |= v;
                }
            }
            0x180..=0x1ff => {
                if let Some(r) = self.enabled.get_mut(index(0x180)) {
                    *r &= !v;
                }
            }
            0x400..=0x7ff => Self::set_bytes(&mut self.priority, o - 0x400, size, value),
            0xc00..=0xcff => {
                if let Some(r) = self.config.get_mut(index(0xc00)) {
                    *r = v;
                }
            }
            _ => return false,
        }
        true
    }

    /// A trapped read of the distributor register at `offset`.
    pub fn read(&self, offset: u64, size: u64) -> u64 {
        let o = offset as usize;
        if self.v3 {
            // With affinity routing the private interrupts (0..32) are
            // configured in the redistributor, not here.
            return match o {
                0x000 => (self.ctlr | (1 << 4)) as u64, // ARE_NS is fixed on
                0x004 => (LINES / 32 - 1) as u64 | (9 << 19), // ITLinesNumber, IDbits: 10 bits
                0x008 => 0x0300_043b,
                0x084..=0x0bf | 0x104..=0x17f | 0x184..=0x1ff | 0x420..=0x7ff | 0xc08..=0xcff => {
                    self.read_common(o, size).unwrap_or(0)
                }
                0x6000..=0x7fff => 0, // IROUTER: every SPI goes to CPU 0
                0xffe8 => 0x30,       // PIDR2: architecture version 3
                _ => 0,
            };
        }
        match o {
            0x000 => self.ctlr as u64,
            0x004 => (LINES / 32 - 1) as u64, // TYPER: ITLinesNumber, one CPU
            0x008 => 0x0200_043b,             // IIDR: Arm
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
            0x820..=0xbff => Self::bytes(&self.targets, o - 0x800, size),
            0xfe8 => 0x2b, // PIDR2: architecture version 2
            _ => self.read_common(o, size).unwrap_or(0),
        }
    }

    /// A trapped write of `value` to the distributor register at `offset`.
    pub fn write(&mut self, ctx: &mut Context, offset: u64, size: u64, value: u64) {
        let o = offset as usize;
        if self.v3 {
            match o {
                0x000 => self.ctlr = value as u32 & 0b11,
                0x084..=0x0bf | 0x104..=0x17f | 0x184..=0x1ff | 0x420..=0x7ff | 0xc08..=0xcff => {
                    self.write_common(o, size, value);
                }
                _ => {} // IROUTER, pending, active: one CPU, nothing to do
            }
            return;
        }
        match o {
            0x000 => self.ctlr = value as u32 & 1,
            0x820..=0xbff => Self::set_bytes(&mut self.targets, o - 0x800, size, value),
            0xf00 => self.sgi(ctx, value as u32 & 0xf), // SGIR
            _ => {
                self.write_common(o, size, value);
            }
        }
    }

    /// GICv3: a trapped read of the redistributor at `offset` (RD_base
    /// frame, then SGI_base frame at 0x10000).
    pub fn read_redist(&self, offset: u64, size: u64) -> u64 {
        let o = offset as usize;
        match o {
            0x0000 => 0,               // CTLR, RWP clear
            0x0004 => 0x0300_043b,     // IIDR
            0x0008 => 1 << 4,          // TYPER: Last, CPU 0, affinity 0
            0x000c => 0,               // TYPER, upper half: affinity 0
            0x0014 => if self.asleep { 0b110 } else { 0 }, // WAKER
            0xffe8 => 0x30,            // PIDR2: architecture version 3
            0x1_0000.. => {
                let s = o - 0x1_0000;
                match s {
                    // Only the private interrupts' registers are here.
                    0x080 | 0x100 | 0x180 | 0x400..=0x41f | 0xc00 | 0xc04 => self.read_common(s, size).unwrap_or(0),
                    _ => 0,
                }
            }
            _ => 0,
        }
    }

    pub fn write_redist(&mut self, offset: u64, size: u64, value: u64) {
        let o = offset as usize;
        match o {
            0x0014 => self.asleep = value & 0b10 != 0,
            0x1_0000.. => {
                let s = o - 0x1_0000;
                if matches!(s, 0x080 | 0x100 | 0x180 | 0x400..=0x41f | 0xc00 | 0xc04) {
                    self.write_common(s, size, value);
                }
            }
            _ => {}
        }
    }
}
