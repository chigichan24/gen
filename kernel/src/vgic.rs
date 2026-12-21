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

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use crate::hyp::{Context, ICH_LRS};

/// The guest's distributor, as on QEMU `virt`.
pub const GICD_IPA: u64 = 0x0800_0000;
pub const GICD_SIZE: u64 = 0x1_0000;
/// GICv3: the guest's redistributors, one per vCPU (RD_base and SGI_base
/// frames, `GICR_STRIDE` apart).
pub const GICR_IPA: u64 = 0x080a_0000;
pub const GICR_STRIDE: u64 = 0x2_0000;
/// How many vCPUs a guest can have: gen's core and one per worker.
pub const MAX_VCPUS: usize = 1 + crate::smp::MAX_WORKERS;
/// The redistributor region of a guest with `vcpus` vCPUs.
pub fn gicr_size(vcpus: usize) -> u64 {
    GICR_STRIDE * vcpus as u64
}

/// GICv3: each vCPU's private interrupts (SGIs and PPIs), configured in
/// its redistributor. Shared with the worker cores that run vCPUs (vm.rs),
/// which read what their vCPU enabled, so these are atomics.
struct Private {
    enabled: AtomicU32,
    group: AtomicU32,
    /// Four priorities per word, as in GICR_IPRIORITYR.
    priority: [AtomicU32; 8],
    config: [AtomicU32; 2],
    asleep: AtomicBool,
}

#[allow(clippy::declare_interior_mutable_const)]
const PRIVATE_RESET: Private = Private {
    enabled: AtomicU32::new(0),
    group: AtomicU32::new(0),
    priority: [const { AtomicU32::new(0) }; 8],
    config: [const { AtomicU32::new(0) }; 2],
    asleep: AtomicBool::new(true),
};
static PRIVATE: [Private; MAX_VCPUS] = [PRIVATE_RESET; MAX_VCPUS];
/// GICv3 GICD_CTLR.EnableGrp1, which every vCPU's delivery depends on.
static GROUP1: AtomicBool = AtomicBool::new(false);
/// How many vCPUs the guest has (`set_vcpus`).
static VCPUS: AtomicUsize = AtomicUsize::new(1);

pub fn set_vcpus(n: usize) {
    VCPUS.store(n.clamp(1, MAX_VCPUS), Ordering::Relaxed);
}

pub fn vcpus() -> usize {
    VCPUS.load(Ordering::Relaxed)
}

/// GICv3: does `vcpu` want its private interrupt `id` (below 32)?
pub fn wants_private(vcpu: usize, id: u32) -> bool {
    let p = &PRIVATE[vcpu];
    id < 32 && GROUP1.load(Ordering::Relaxed) && p.enabled.load(Ordering::Relaxed) & (1 << id) != 0
}

fn private_priority(vcpu: usize, id: u32) -> u8 {
    (PRIVATE[vcpu].priority[id as usize / 4].load(Ordering::Relaxed) >> (8 * (id % 4))) as u8
}

/// GICv3 list registers of a context, for any vCPU (also on a worker core).
pub mod lr3 {
    use super::*;

    fn state(ctx: &Context, i: usize) -> (u32, u64) {
        let v = ctx.ich_lr[i];
        (v as u32, v >> 62)
    }

    pub fn in_flight(ctx: &Context, id: u32) -> bool {
        (0..ICH_LRS).any(|i| {
            let (lid, st) = state(ctx, i);
            st != 0 && lid == id
        })
    }

    pub fn any_pending(ctx: &Context) -> bool {
        (0..ICH_LRS).any(|i| state(ctx, i).1 == 1)
    }

    /// Make `id` pending in a free list register, unless it is in flight.
    pub fn raise(ctx: &mut Context, id: u32, priority: u8) -> bool {
        if in_flight(ctx, id) {
            return true;
        }
        let Some(slot) = (0..ICH_LRS).find(|&i| state(ctx, i).1 == 0) else {
            return false;
        };
        ctx.ich_lr[slot] = (0b01 << 62) | (1 << 60) | ((priority as u64) << 48) | id as u64;
        true
    }

    /// As `Distributor::raise_event`.
    pub fn raise_event(ctx: &mut Context, id: u32, priority: u8) -> bool {
        if let Some(i) = (0..ICH_LRS).find(|&i| {
            let (lid, st) = state(ctx, i);
            st != 0 && lid == id
        }) {
            if state(ctx, i).1 == 2 {
                ctx.ich_lr[i] |= 0b01 << 62;
            }
            return true;
        }
        raise(ctx, id, priority)
    }
}

/// GICv3: raise private interrupt `id` in `vcpu`'s context, if it wants it.
pub fn raise_private(ctx: &mut Context, vcpu: usize, id: u32, event: bool) -> bool {
    if !wants_private(vcpu, id) {
        return false;
    }
    let pr = private_priority(vcpu, id);
    if event { lr3::raise_event(ctx, id, pr) } else { lr3::raise(ctx, id, pr) }
}

/// SGIs sent to each vCPU and not yet raised in it.
static SGI_PENDING: [AtomicU32; MAX_VCPUS] = [const { AtomicU32::new(0) }; MAX_VCPUS];

/// GICv3: ICC_SGI1R_EL1 as `from` wrote it: mark the SGI pending for its
/// targets. Returns the vCPUs it went to, as a bit mask (to kick).
pub fn send_sgi(from: usize, value: u64) -> u32 {
    let id = ((value >> 24) & 0xf) as u32;
    let all_but_self = value & (1 << 40) != 0;
    let aff1 = (value >> 16) & 0xff;
    let n = vcpus();
    let mut mask = 0u32;
    for v in 0..n {
        let hit = if all_but_self { v != from } else { aff1 == 0 && value & (1 << v) != 0 };
        if hit {
            SGI_PENDING[v].fetch_or(1 << id, Ordering::AcqRel);
            mask |= 1 << v;
        }
    }
    mask
}

/// Raise in `vcpu`'s context the SGIs sent to it.
pub fn raise_sgis(ctx: &mut Context, vcpu: usize) {
    let pending = SGI_PENDING[vcpu].swap(0, Ordering::AcqRel);
    let mut left = 0;
    for id in 0..16 {
        if pending & (1 << id) != 0 && wants_private(vcpu, id) && !raise_private(ctx, vcpu, id, false) {
            left |= 1 << id; // no free list register: next time
        }
    }
    if left != 0 {
        SGI_PENDING[vcpu].fetch_or(left, Ordering::AcqRel);
    }
}

/// Are SGIs waiting for `vcpu`?
pub fn sgis_waiting(vcpu: usize) -> bool {
    SGI_PENDING[vcpu].load(Ordering::Acquire) != 0
}

fn reset_private() {
    for p in &PRIVATE {
        p.enabled.store(0, Ordering::Relaxed);
        p.group.store(0, Ordering::Relaxed);
        for w in &p.priority {
            w.store(0, Ordering::Relaxed);
        }
        for w in &p.config {
            w.store(0, Ordering::Relaxed);
        }
        p.asleep.store(true, Ordering::Relaxed);
    }
    for s in &SGI_PENDING {
        s.store(0, Ordering::Relaxed);
    }
    GROUP1.store(false, Ordering::Relaxed);
}

fn read_private(vcpu: usize, s: usize) -> u64 {
    let p = &PRIVATE[vcpu];
    (match s {
        0x080 => p.group.load(Ordering::Relaxed),
        0x100 | 0x180 => p.enabled.load(Ordering::Relaxed),
        0x400..=0x41f => p.priority[(s - 0x400) / 4].load(Ordering::Relaxed),
        0xc00 | 0xc04 => p.config[(s - 0xc00) / 4].load(Ordering::Relaxed),
        _ => 0,
    }) as u64
}

fn write_private(vcpu: usize, s: usize, size: u64, value: u64) {
    let p = &PRIVATE[vcpu];
    let v = value as u32;
    match s {
        0x080 => p.group.store(v, Ordering::Relaxed),
        0x100 => {
            p.enabled.fetch_or(v, Ordering::Relaxed);
        }
        0x180 => {
            p.enabled.fetch_and(!v, Ordering::Relaxed);
        }
        0x400..=0x41f => {
            // Byte or word writes.
            let w = &p.priority[(s - 0x400) / 4];
            let shift = 8 * (s % 4) as u32;
            let m = if size >= 4 { u32::MAX } else { ((1u64 << (8 * size)) - 1) as u32 } << shift;
            let old = w.load(Ordering::Relaxed);
            w.store((old & !m) | ((v << shift) & m), Ordering::Relaxed);
        }
        0xc00 | 0xc04 => p.config[(s - 0xc00) / 4].store(v, Ordering::Relaxed),
        _ => {}
    }
}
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
    /// GICv2: how many list registers GICH has.
    gich_lrs: usize,
}

/// GICv3: turn on a vCPU's virtual CPU interface, list registers empty.
pub fn init_context(ctx: &mut Context) {
    ctx.gic3 = 1;
    ctx.ich_hcr = 1; // En
    ctx.ich_vmcr = 0;
    ctx.ich_lr = [0; ICH_LRS];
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
            init_context(ctx);
            reset_private();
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
        if self.v3 && id < 32 {
            return wants_private(0, id);
        }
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
        let priority = if self.v3 && id < 32 { private_priority(0, id) } else { self.priority[id as usize] };
        self.set_pending(ctx, slot, id, priority);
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
                0x6000..=0x7fff => 0, // IROUTER: every SPI goes to vCPU 0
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
                0x000 => {
                    self.ctlr = value as u32 & 0b11;
                    GROUP1.store(self.ctlr & 0b10 != 0, Ordering::Relaxed);
                }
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

    /// GICv3: a trapped read at `offset` into the redistributor region:
    /// vCPU `offset / GICR_STRIDE`'s RD_base frame, then its SGI_base
    /// frame at 0x10000.
    pub fn read_redist(&self, offset: u64, _size: u64) -> u64 {
        let vcpu = (offset / GICR_STRIDE) as usize;
        let o = (offset % GICR_STRIDE) as usize;
        if vcpu >= vcpus() {
            return 0;
        }
        let last = if vcpu + 1 == vcpus() { 1 << 4 } else { 0 };
        match o {
            0x0000 => 0,           // CTLR, RWP clear
            0x0004 => 0x0300_043b, // IIDR
            // TYPER: Processor_Number, Last; upper half: affinity (Aff0).
            0x0008 => ((vcpu as u64) << 8) | last | ((vcpu as u64) << 32),
            0x000c => vcpu as u64,
            0x0014 => if PRIVATE[vcpu].asleep.load(Ordering::Relaxed) { 0b110 } else { 0 }, // WAKER
            0xffe8 => 0x30,        // PIDR2: architecture version 3
            0x1_0000.. => read_private(vcpu, o - 0x1_0000),
            _ => 0,
        }
    }

    pub fn write_redist(&mut self, offset: u64, size: u64, value: u64) {
        let vcpu = (offset / GICR_STRIDE) as usize;
        let o = (offset % GICR_STRIDE) as usize;
        if vcpu >= vcpus() {
            return;
        }
        match o {
            0x0014 => PRIVATE[vcpu].asleep.store(value & 0b10 != 0, Ordering::Relaxed),
            0x1_0000.. => write_private(vcpu, o - 0x1_0000, size, value),
            _ => {}
        }
    }
}
