//! Worker cores: more than one core running gen's code.
//!
//! gen itself runs on one core (the boot core, or on the Pixel 8 the
//! fastest one, `bigcore.rs`). The other cores can be started as
//! *workers*: each enters `_secondary` at EL2 by PSCI CPU_ON, sets up its
//! own EL2 (`hyp_boot`, with its own EL2 stack), drops to EL1, turns on
//! the MMU with gen's own tables and waits for work. A job is a plain
//! function and one argument, posted to one worker's slot; the worker runs
//! it and posts the result. That is all workers do for now: the plan is
//! that each one runs a guest vCPU (docs/hypervisor.md, "More than one
//! core").
//!
//! Rules for code that runs on a worker: no heap, no `println!`, no
//! `static mut` that gen's core also uses. Only the atomics in `Slot`
//! connect the cores.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::fdt_read::CpuList;

pub const MAX_WORKERS: usize = 4;
/// Workers, and after them the cores left over (on the Pixel 8 the four
/// little ones), which only `start_rest` starts.
const MAX_CORES: usize = 8;

const OFF: u64 = 0;
const IDLE: u64 = 1;
const POSTED: u64 = 2;
const DONE: u64 = 3;

/// One worker's mailbox.
struct Slot {
    mpidr: AtomicU64,
    state: AtomicU64,
    job: AtomicU64,
    arg: AtomicU64,
    result: AtomicU64,
}

#[allow(clippy::declare_interior_mutable_const)]
const EMPTY: Slot = Slot {
    mpidr: AtomicU64::new(0),
    state: AtomicU64::new(OFF),
    job: AtomicU64::new(0),
    arg: AtomicU64::new(0),
    result: AtomicU64::new(0),
};
static SLOTS: [Slot; MAX_CORES] = [EMPTY; MAX_CORES];

/// What a starting worker needs before its MMU is on: MAIR, TCR, TTBR0
/// and SCTLR of EL1, as gen's core has them. Read with the MMU off, so
/// gen cleans it to memory after writing it.
#[unsafe(no_mangle)]
static mut smp_boot_regs: [u64; 4] = [0; 4];

/// The cores the device tree lists (`fdt_read::Memory::cpus`).
static mut CPUS: CpuList = CpuList::new();

pub fn set_cpus(cpus: CpuList) {
    // SAFETY: called once by the boot core, before any worker exists.
    unsafe { *(&raw mut CPUS) = cpus };
}

/// The cores to start as workers: every core but this one, and when the
/// device tree gives capacities, only those of the largest capacity left
/// (on the Pixel 8 with gen on the Cortex-X3: the four middle cores).
fn candidates() -> ([u64; MAX_WORKERS], usize) {
    // SAFETY: written once before this runs.
    let cpus = unsafe { *(&raw const CPUS) };
    let me = affinity(mpidr());
    let others = || cpus.iter().filter(move |&(m, _)| affinity(m) != me);
    let best = others().map(|(_, cap)| cap).max().unwrap_or(0);
    let mut out = [0; MAX_WORKERS];
    let mut n = 0;
    for (m, _) in others().filter(|&(_, cap)| cap == best) {
        if n < MAX_WORKERS {
            out[n] = m;
            n += 1;
        }
    }
    (out, n)
}

pub fn affinity(mpidr: u64) -> u64 {
    mpidr & 0xff_00ff_ffff
}

pub fn mpidr() -> u64 {
    let m: u64;
    // SAFETY: reading MPIDR_EL1 has no side effects.
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) m) };
    m
}

/// Start up to `want` workers (`gen.workers=N`; default: all candidates).
/// Needs gen's hypervisor: CPU_ON comes from EL2 so that workers start at
/// EL2 too. Returns how many answered.
pub fn start_workers() -> usize {
    if !crate::hyp::available() {
        return 0;
    }
    let want = crate::guest::args().get("workers").and_then(|w| w.parse().ok()).unwrap_or(MAX_WORKERS);
    let (cores, n) = candidates();
    start(0, &cores[..n.min(want)])
}

/// Start every core that is not up yet, for work that must visit them all
/// (`run_on_all`); they take no part in `run_everywhere`. They stay up,
/// asleep. Returns how many answered.
#[cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]
pub fn start_rest() -> usize {
    if !crate::hyp::available() || (MAX_WORKERS..MAX_CORES).any(|i| worker_core(i).is_some()) {
        return 0;
    }
    // SAFETY: written once before this runs.
    let cpus = unsafe { *(&raw const CPUS) };
    let me = affinity(mpidr());
    let mut cores = [0; MAX_CORES - MAX_WORKERS];
    let mut n = 0;
    for (m, _) in cpus.iter() {
        let up = affinity(m) == me || (0..MAX_WORKERS).any(|i| worker_core(i) == Some(affinity(m)));
        if !up && n < cores.len() {
            cores[n] = m;
            n += 1;
        }
    }
    start(MAX_WORKERS, &cores[..n])
}

/// Start `cores`, with the slots from `first` on.
fn start(first: usize, cores: &[u64]) -> usize {
    save_boot_regs();
    unsafe extern "C" {
        static _secondary: u8;
    }
    let entry = &raw const _secondary as u64;
    let mut up = 0;
    for (i, &core) in cores.iter().enumerate() {
        let i = first + i;
        let slot = &SLOTS[i];
        slot.mpidr.store(core, Ordering::Relaxed);
        // PSCI CPU_ON (64-bit): target, entry point, context = slot index.
        let r = crate::hyp::smc([0xc400_0003, core, entry, i as u64, 0]);
        if r[0] != 0 {
            crate::println!("gen: worker core {:#x}: CPU_ON failed ({:#x})", affinity(core), r[0]);
            continue;
        }
        let ok = wait(1_000_000, || slot.state.load(Ordering::Acquire) == IDLE);
        let seen = slot.mpidr.load(Ordering::Relaxed);
        if ok {
            up += 1;
            crate::println!("gen: worker {i} up on core {:#x}", affinity(seen));
        } else {
            crate::println!("gen: worker core {:#x} did not answer", affinity(core));
        }
    }
    up
}

/// The core worker `i` runs on, if it is up.
pub fn worker_core(i: usize) -> Option<u64> {
    let s = SLOTS.get(i)?;
    (s.state.load(Ordering::Acquire) != OFF).then(|| affinity(s.mpidr.load(Ordering::Relaxed)))
}

/// Start `job(arg)` on worker `i` without waiting for it (a job that runs
/// for long: a guest vCPU). False if the worker is not up or busy.
pub fn post(i: usize, job: extern "C" fn(u64) -> u64, arg: u64) -> bool {
    let Some(slot) = SLOTS.get(i) else { return false };
    let state = slot.state.load(Ordering::Acquire);
    if state != IDLE && state != DONE {
        return false;
    }
    slot.job.store(job as usize as u64, Ordering::Relaxed);
    slot.arg.store(arg, Ordering::Relaxed);
    slot.state.store(POSTED, Ordering::Release);
    // SAFETY: wakes cores waiting in WFE; no other effect.
    unsafe { asm!("dsb ish", "sev") };
    true
}

/// How many workers are up.
pub fn up() -> usize {
    (0..MAX_WORKERS).filter(|&i| worker_core(i).is_some()).count()
}

/// Run `job(arg)` on worker `i` and wait for its result (at most
/// `timeout_us`). None if the worker is not up, busy, or too slow.
pub fn run_on(i: usize, job: extern "C" fn(u64) -> u64, arg: u64, timeout_us: u64) -> Option<u64> {
    let slot = SLOTS.get(i)?;
    if slot.state.load(Ordering::Acquire) != IDLE {
        return None;
    }
    slot.job.store(job as usize as u64, Ordering::Relaxed);
    slot.arg.store(arg, Ordering::Relaxed);
    slot.state.store(POSTED, Ordering::Release);
    // SAFETY: wakes cores waiting in WFE; no other effect.
    unsafe { asm!("dsb ish", "sev") };
    if !wait(timeout_us, || slot.state.load(Ordering::Acquire) == DONE) {
        return None;
    }
    let r = slot.result.load(Ordering::Relaxed);
    slot.state.store(IDLE, Ordering::Release);
    Some(r)
}

/// Run `job` on this core (as number 0) and on every worker that is free,
/// and return when all are done.
pub fn run_everywhere(job: &(dyn Fn(usize) + Sync)) {
    struct Work<'a>(&'a (dyn Fn(usize) + Sync), usize);
    extern "C" fn start(work: u64) -> u64 {
        // SAFETY: a `Work` on the stack of `run_everywhere`, which waits
        // for this worker before it returns.
        let work = unsafe { &*(work as *const Work) };
        (work.0)(work.1);
        0
    }
    let works: [Work; MAX_WORKERS] = core::array::from_fn(|i| Work(job, i + 1));
    let mut posted = [false; MAX_WORKERS];
    for (i, work) in works.iter().enumerate() {
        posted[i] = post(i, start, work as *const Work as u64);
    }
    job(0);
    for (slot, _) in SLOTS.iter().zip(posted).filter(|(_, p)| *p) {
        while slot.state.load(Ordering::Acquire) != DONE {
            core::hint::spin_loop();
        }
        slot.state.store(IDLE, Ordering::Release);
    }
}

/// Run `job(arg)` on this core and on every other core that is up and free;
/// returns how many cores did it.
#[cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]
pub fn run_on_all(job: extern "C" fn(u64) -> u64, arg: u64) -> usize {
    let posted: [bool; MAX_CORES] = core::array::from_fn(|i| post(i, job, arg));
    job(arg);
    let mut n = 1;
    for (slot, _) in SLOTS.iter().zip(posted).filter(|(_, p)| *p) {
        while slot.state.load(Ordering::Acquire) != DONE {
            core::hint::spin_loop();
        }
        slot.state.store(IDLE, Ordering::Release);
        n += 1;
    }
    n
}

/// A check that workers really run gen's code on another core: each sums
/// 1..=n and reports its MPIDR. Prints a line per worker; returns how many
/// answered right.
pub fn self_test() -> usize {
    extern "C" fn sum(n: u64) -> u64 {
        (1..=n).fold(0u64, |a, b| a.wrapping_add(b)) ^ (affinity(mpidr()) << 48)
    }
    let mut ok = 0;
    for i in 0..MAX_WORKERS {
        let Some(core) = worker_core(i) else { continue };
        let n = 1_000_000 + i as u64;
        let want = (n * (n + 1) / 2) ^ (core << 48);
        let start = counter();
        let got = run_on(i, sum, n, 1_000_000);
        let us = (counter() - start) * 1_000_000 / frequency();
        let good = got == Some(want);
        ok += good as usize;
        crate::println!("gen: worker {i} (core {core:#x}) job {} in {us} us", if good { "ok" } else { "FAILED" });
    }
    ok
}

fn wait(us: u64, mut done: impl FnMut() -> bool) -> bool {
    let (now, freq) = (counter(), frequency());
    let end = now + freq * us / 1_000_000;
    while counter() < end {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    done()
}

pub fn counter() -> u64 {
    let c: u64;
    // SAFETY: the virtual counter is readable at EL1.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) c) };
    c
}

pub fn frequency() -> u64 {
    let f: u64;
    // SAFETY: no side effects.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) f) };
    f
}

fn save_boot_regs() {
    // SAFETY: only the boot core writes these, before starting workers;
    // reading EL1 system registers has no side effects.
    unsafe {
        let r = &mut *(&raw mut smp_boot_regs);
        asm!(
            "mrs {0}, mair_el1", "mrs {1}, tcr_el1", "mrs {2}, ttbr0_el1", "mrs {3}, sctlr_el1",
            out(reg) r[0], out(reg) r[1], out(reg) r[2], out(reg) r[3],
        );
        // The workers read these with their MMU off: clean to memory.
        asm!("dc civac, {}", "dsb sy", in(reg) r.as_ptr());
    }
}

/// A worker's life after `_secondary`: MMU on, then jobs.
#[unsafe(no_mangle)]
extern "C" fn worker_main(index: usize) -> ! {
    crate::exceptions::init();
    let slot = &SLOTS[index];
    slot.mpidr.store(mpidr(), Ordering::Relaxed);
    slot.state.store(IDLE, Ordering::Release);
    // SAFETY: wakes gen's core if it waits in WFE.
    unsafe { asm!("dsb ish", "sev") };
    loop {
        if slot.state.load(Ordering::Acquire) == POSTED {
            let job = slot.job.load(Ordering::Relaxed);
            // SAFETY: `run_on` stored an `extern "C" fn(u64) -> u64`.
            let f: extern "C" fn(u64) -> u64 = unsafe { core::mem::transmute(job as usize) };
            let r = f(slot.arg.load(Ordering::Relaxed));
            slot.result.store(r, Ordering::Relaxed);
            slot.state.store(DONE, Ordering::Release);
            // SAFETY: as above.
            unsafe { asm!("dsb ish", "sev") };
        }
        // SAFETY: sleeps until an event (gen's SEV) or an interrupt.
        unsafe { asm!("wfe") };
    }
}

// A worker's entry, from PSCI CPU_ON with x0 = its slot index, MMU and
// caches off, at EL2 (gen made the call from EL2). Same steps as _start
// for one core, minus what the boot core already did (relocation, .bss).
global_asm!(
    r#"
.section .text
.global _secondary
_secondary:
    mov     x19, x0
    mrs     x1, CurrentEL
    cmp     x1, #(2 << 2)
    b.ne    1f
    ldr     x3, =__worker_hyp_stacks_top
    mov     x4, #0x4000
    msub    x3, x19, x4, x3         // top - index * 16 KiB
    bl      hyp_boot
    adr     x1, 1f
    msr     elr_el2, x1
    mov     x1, #0x3c5              // EL1h, interrupts masked
    msr     spsr_el2, x1
    eret
1:  mov     x1, #(1 << 20)          // CPACR_EL1.FPEN, as _start
    msr     cpacr_el1, x1
    ldr     x1, =smp_boot_regs      // gen's MMU settings (save_boot_regs)
    ldp     x2, x3, [x1]
    msr     mair_el1, x2
    msr     tcr_el1, x3
    ldp     x2, x3, [x1, #16]
    msr     ttbr0_el1, x2
    dsb     ish
    tlbi    vmalle1
    ic      iallu
    dsb     ish
    isb
    msr     sctlr_el1, x3
    isb
    ldr     x1, =__worker_stacks_top
    mov     x4, #0x10000
    msub    x1, x19, x4, x1         // top - index * 64 KiB
    mov     sp, x1
    mov     x0, x19
    bl      worker_main
2:  wfe
    b       2b
"#
);
