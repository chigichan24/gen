//! The EL2 hypervisor: a small world switch between gen and one guest.
//!
//! gen's kernel runs at EL1 as it always has. When the CPU starts at EL2
//! (QEMU with `virtualization=on`, and most phones), the boot code in
//! `main.rs` calls `hyp_boot` here first: it installs the vectors below,
//! turns on an identity-mapped MMU for EL2, and drops to EL1. From then on
//! EL2 does one thing: when gen asks with `hvc #0`, it saves gen's whole
//! EL1 state, loads a guest's, and runs the guest behind stage-2
//! translation. When the guest traps (a fault, an HVC, WFI, an interrupt),
//! EL2 saves the guest, restores gen exactly as it was, and returns from
//! gen's `hvc` with the reason. Everything else (decoding the trap,
//! emulating devices, deciding whether the guest runs again) is ordinary
//! gen code at EL1, in `vm.rs`.
//!
//! This is the split pKVM uses on Android: the code at EL2 is small and
//! does not interpret anything. The stage-2 tables come from
//! `stage2::build`, whose guarantee (a guest reaches only its own RAM) is
//! model-checked like the rest of `isolation.rs` (docs/hypervisor.md).
//!
//! Started at EL1 (no EL2), `available()` is false and gen runs as before.

use core::arch::{asm, global_asm};
use core::mem::offset_of;

/// Everything that differs between gen and a guest while either runs at
/// EL1. The assembly below reads and writes it by the offsets of this
/// struct, so the layout is defined once.
#[repr(C, align(16))]
pub struct Context {
    /// x0..x30.
    pub x: [u64; 31],
    /// Where to resume (ELR_EL2).
    pub pc: u64,
    /// PSTATE to resume with (SPSR_EL2).
    pub pstate: u64,
    /// EL1 system registers, in the order of `SYSREGS` in the assembly.
    pub sys: [u64; 26],
    pub fpcr: u64,
    pub fpsr: u64,
    _pad: u64,
    /// q0..q31.
    pub fp: [u128; 32],
    /// EL2 configuration while this context runs.
    pub hcr: u64,
    pub vttbr: u64,
    pub cnthctl: u64,
    /// Syndrome of the last exit (guest contexts only).
    pub esr: u64,
    pub far: u64,
    pub hpfar: u64,
    /// Nonzero: this context has a GICv3 virtual CPU interface, and EL2
    /// loads these ICH_*_EL2 registers on entry and saves them on exit
    /// (gen cannot reach them from EL1). gen raises interrupts by writing
    /// `ich_lr`.
    pub gic3: u64,
    pub ich_hcr: u64,
    pub ich_vmcr: u64,
    pub ich_ap0r0: u64,
    pub ich_ap1r0: u64,
    pub ich_lr: [u64; ICH_LRS],
    /// The MPIDR a guest context reads (VMPIDR_EL2); gen's own context
    /// gets the core's real one.
    pub vmpidr: u64,
}

/// List registers EL2 switches. GICv3 CPU interfaces have at least this
/// many on the cores gen targets (QEMU, Cortex-A76/X1); `hyp_boot` checks
/// ICH_VTR_EL2 and leaves `gic3_ok` false if there are fewer.
pub const ICH_LRS: usize = 4;

/// Indices into `Context::sys`. Must follow `SYSREGS` below.
#[allow(dead_code)]
pub mod sys {
    pub const SCTLR: usize = 0;
    pub const CPACR: usize = 1;
    pub const SP_EL1: usize = 13;
    pub const CNTV_CVAL: usize = 24;
    pub const CNTV_CTL: usize = 25;
}

impl Context {
    pub const fn zeroed() -> Context {
        Context {
            x: [0; 31],
            pc: 0,
            pstate: 0,
            sys: [0; 26],
            fpcr: 0,
            fpsr: 0,
            _pad: 0,
            fp: [0; 32],
            hcr: 0,
            vttbr: 0,
            cnthctl: 0,
            esr: 0,
            far: 0,
            hpfar: 0,
            gic3: 0,
            ich_hcr: 0,
            ich_vmcr: 0,
            ich_ap0r0: 0,
            ich_ap1r0: 0,
            ich_lr: [0; ICH_LRS],
            vmpidr: 0x8000_0000,
        }
    }
}

// HCR_EL2 bits.
pub const HCR_VM: u64 = 1 << 0; // stage-2 translation
pub const HCR_SWIO: u64 = 1 << 1;
pub const HCR_FMO: u64 = 1 << 3; // physical FIQ, IRQ, SError go to EL2
pub const HCR_IMO: u64 = 1 << 4;
pub const HCR_AMO: u64 = 1 << 5;
pub const HCR_TWI: u64 = 1 << 13; // WFI traps
pub const HCR_TID3: u64 = 1 << 18; // ID register reads trap (vm::id_register)
pub const HCR_TSC: u64 = 1 << 19; // SMC traps
pub const HCR_RW: u64 = 1 << 31; // EL1 is AArch64
pub const HCR_APK: u64 = 1 << 40; // pointer authentication key registers do not trap
pub const HCR_API: u64 = 1 << 41; // pointer authentication instructions do not trap

/// What gen runs with: no traps, no stage 2. Interrupts stay with gen.
const HOST_HCR: u64 = HCR_RW;
/// What a guest runs with. Every physical interrupt exits to gen, so a guest
/// cannot keep the CPU; WFI exits too, and so does SMC. Reading an ID
/// register exits, so gen can hide the CPU features it does not give a
/// guest (`vm::id_register`). Pointer authentication is the guest's: gen
/// itself does not use it, so the guest's keys need no switching.
pub const GUEST_HCR: u64 = HCR_VM
    | HCR_SWIO
    | HCR_FMO
    | HCR_IMO
    | HCR_AMO
    | HCR_TWI
    | HCR_TID3
    | HCR_TSC
    | HCR_RW
    | HCR_APK
    | HCR_API;
/// CNTHCTL_EL2: gen may use the EL1 physical timer and counter.
const HOST_CNTHCTL: u64 = 0b11;
/// A guest may read the physical counter but not touch gen's physical
/// timer (EL1PCEN = 0 traps it); it has the virtual timer.
pub const GUEST_CNTHCTL: u64 = 0b01;

/// Why `run` returned.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exit {
    /// A synchronous exception from the guest; see `Context::esr`.
    Sync,
    /// A physical interrupt arrived. It is still pending, and gen takes it
    /// as soon as `run` returns.
    Irq,
    Fiq,
    SError,
}

const HVC_RUN: u64 = 1;
const HVC_FLUSH: u64 = 2;
/// Make an SMC from EL2 for gen (the debug bridge, on phones whose monitor
/// does not answer gen's own SMCs from EL1).
const HVC_SMC: u64 = 3;

unsafe extern "C" {
    /// Set to 1 by `hyp_boot` (in .data, so clearing .bss keeps it).
    static hyp_present: u8;
    /// Set to 1 by `hyp_boot` if there is a GICv3 CPU interface with at
    /// least `ICH_LRS` list registers.
    static hyp_gic3: u8;
    /// See `set_marker`.
    static mut hyp_marker: [u64; 3];
}

/// Let EL2 paint progress markers at the top of this framebuffer (and kick
/// the panel with `kick` = (register, value)), so a hang inside EL2 or the
/// monitor still shows how far it got (see `host_smc`).
pub fn set_marker(framebuffer: usize, kick: Option<(usize, u32)>) {
    let (reg, value) = kick.unwrap_or((0, 0));
    // SAFETY: plain words EL2 only reads; written before any SMC.
    unsafe {
        let m = &raw mut hyp_marker as *mut u64;
        m.write_volatile(framebuffer as u64);
        m.add(1).write_volatile(reg as u64);
        m.add(2).write_volatile(value as u64);
    }
}

/// Can a guest get a GICv3 virtual CPU interface?
pub fn gic3_ok() -> bool {
    // SAFETY: written once by the boot code before Rust runs.
    unsafe { (&raw const hyp_gic3).read_volatile() != 0 }
}

/// Is there an EL2 hypervisor? False when gen was started at EL1.
pub fn available() -> bool {
    // SAFETY: written once by the boot code before Rust runs.
    unsafe { (&raw const hyp_present).read_volatile() != 0 }
}

/// Nothing to prepare any more: EL2 keeps gen's context on its own stack
/// while a guest runs (one per core), and fills in gen's EL2
/// configuration itself.
pub fn init() {}

/// Run `guest` until it traps. gen's own state, including the stack this
/// is called on, is saved and restored by EL2 around the guest.
pub fn run(guest: &mut Context) -> Exit {
    assert!(available());
    let reason: u64;
    // SAFETY: EL2 restores every register of gen except x0, the reason.
    unsafe {
        asm!("hvc #0", inout("x0") HVC_RUN => reason, in("x1") guest as *mut Context);
    }
    match reason {
        1 => Exit::Sync,
        2 => Exit::Irq,
        3 => Exit::Fiq,
        _ => Exit::SError,
    }
}

/// Forget every stage-1 and stage-2 translation cached for `vttbr`'s VMID.
/// Call before a VMID is used with new tables.
pub fn flush(vttbr: u64) {
    assert!(available());
    // SAFETY: as for `run`.
    unsafe { asm!("hvc #0", inout("x0") HVC_FLUSH => _, in("x1") vttbr) };
}

/// An SMC made from EL2: `x` are the SMC's x0..x4; returns its x0..x3.
/// SMCs from EL2 are what the monitor sees under pKVM on Android.
pub fn smc(x: [u64; 5]) -> [u64; 4] {
    assert!(available());
    let (r0, r1, r2, r3): (u64, u64, u64, u64);
    // SAFETY: EL2 makes exactly this SMC and returns its results; the
    // monitor may clobber x0..x17 (SMC Calling Convention 1.0).
    unsafe {
        asm!(
            "hvc #0",
            inout("x0") HVC_SMC => r0,
            inout("x1") x[0] => r1,
            inout("x2") x[1] => r2,
            inout("x3") x[2] => r3,
            inout("x4") x[3] => _,
            inout("x5") x[4] => _,
            out("x6") _, out("x7") _, out("x8") _, out("x9") _, out("x10") _, out("x11") _,
            out("x12") _, out("x13") _, out("x14") _, out("x15") _, out("x16") _, out("x17") _,
            options(nostack)
        );
    }
    [r0, r1, r2, r3]
}

// The EL2 side. Rules for this code: assembly only (no compiler-generated
// code ever runs at EL2, so nothing touches FP/SIMD registers or a stack
// layout behind its back), and it interprets nothing a guest controls
// except to save it.
global_asm!(
    r#"
.equ CTX_PC,      {pc}
.equ CTX_SYS,     {sys}
.equ CTX_FPCR,    {fpcr}
.equ CTX_FP,      {fp}
.equ CTX_HCR,     {hcr}
.equ CTX_VMPIDR,  {vmpidr}
.equ CTX_ESR,     {esr}
.equ CTX_GIC3,    {gic3}

// Pairs of EL1 registers that gen and a guest each own. The timer's
// compare value is loaded before its control, so it never fires early.
.macro SYSREGS op
    \op sctlr_el1, cpacr_el1, 0
    \op ttbr0_el1, ttbr1_el1, 1
    \op tcr_el1, mair_el1, 2
    \op amair_el1, vbar_el1, 3
    \op contextidr_el1, tpidr_el1, 4
    \op tpidr_el0, tpidrro_el0, 5
    \op sp_el0, sp_el1, 6
    \op esr_el1, far_el1, 7
    \op afsr0_el1, afsr1_el1, 8
    \op par_el1, cntkctl_el1, 9
    \op elr_el1, spsr_el1, 10
    \op csselr_el1, mdscr_el1, 11
    \op cntv_cval_el0, cntv_ctl_el0, 12
.endm

.macro save_pair r1, r2, i
    mrs     x2, \r1
    mrs     x3, \r2
    stp     x2, x3, [x0, #(CTX_SYS + \i * 16)]
.endm

.macro load_pair r1, r2, i
    ldp     x2, x3, [x0, #(CTX_SYS + \i * 16)]
    msr     \r1, x2
    msr     \r2, x3
.endm

// Save the EL1 state of whoever just ran into the context at x0.
// Clobbers x2, x3.
.macro SAVE_EL1
    mrs     x2, elr_el2
    mrs     x3, spsr_el2
    stp     x2, x3, [x0, #CTX_PC]
    SYSREGS save_pair
    mrs     x2, fpcr
    mrs     x3, fpsr
    stp     x2, x3, [x0, #CTX_FPCR]
    add     x2, x0, #CTX_FP
    stp     q0, q1, [x2, #(0 * 32)]
    stp     q2, q3, [x2, #(1 * 32)]
    stp     q4, q5, [x2, #(2 * 32)]
    stp     q6, q7, [x2, #(3 * 32)]
    stp     q8, q9, [x2, #(4 * 32)]
    stp     q10, q11, [x2, #(5 * 32)]
    stp     q12, q13, [x2, #(6 * 32)]
    stp     q14, q15, [x2, #(7 * 32)]
    stp     q16, q17, [x2, #(8 * 32)]
    stp     q18, q19, [x2, #(9 * 32)]
    stp     q20, q21, [x2, #(10 * 32)]
    stp     q22, q23, [x2, #(11 * 32)]
    stp     q24, q25, [x2, #(12 * 32)]
    stp     q26, q27, [x2, #(13 * 32)]
    stp     q28, q29, [x2, #(14 * 32)]
    stp     q30, q31, [x2, #(15 * 32)]
.endm

// Load the EL1 state and EL2 configuration of the context at x0.
// Clobbers x2, x3.
.macro LOAD_EL1
    ldr     x2, [x0, #CTX_HCR]
    msr     hcr_el2, x2
    // MPIDR as EL1 reads it: a guest (stage 2 on) gets its vCPU's
    // (Context::vmpidr, matching the virtual redistributor's GICR_TYPER),
    // whatever core it runs on; gen sees the real one, which its GIC
    // setup needs to find this core's redistributor.
    mrs     x3, mpidr_el1
    tbz     x2, #0, 1f
    ldr     x3, [x0, #CTX_VMPIDR]
1:  msr     vmpidr_el2, x3
    ldr     x2, [x0, #(CTX_HCR + 8)]
    msr     vttbr_el2, x2
    ldr     x2, [x0, #(CTX_HCR + 16)]
    msr     cnthctl_el2, x2
    isb
    ldp     x2, x3, [x0, #CTX_PC]
    msr     elr_el2, x2
    msr     spsr_el2, x3
    SYSREGS load_pair
    ldp     x2, x3, [x0, #CTX_FPCR]
    msr     fpcr, x2
    msr     fpsr, x3
    add     x2, x0, #CTX_FP
    ldp     q0, q1, [x2, #(0 * 32)]
    ldp     q2, q3, [x2, #(1 * 32)]
    ldp     q4, q5, [x2, #(2 * 32)]
    ldp     q6, q7, [x2, #(3 * 32)]
    ldp     q8, q9, [x2, #(4 * 32)]
    ldp     q10, q11, [x2, #(5 * 32)]
    ldp     q12, q13, [x2, #(6 * 32)]
    ldp     q14, q15, [x2, #(7 * 32)]
    ldp     q16, q17, [x2, #(8 * 32)]
    ldp     q18, q19, [x2, #(9 * 32)]
    ldp     q20, q21, [x2, #(10 * 32)]
    ldp     q22, q23, [x2, #(11 * 32)]
    ldp     q24, q25, [x2, #(12 * 32)]
    ldp     q26, q27, [x2, #(13 * 32)]
    ldp     q28, q29, [x2, #(14 * 32)]
    ldp     q30, q31, [x2, #(15 * 32)]
    isb
.endm

// The GICv3 virtual CPU interface of the context at x0, if it has one.
// Clobbers x2, x3.
.macro LOAD_ICH
    ldr     x2, [x0, #CTX_GIC3]
    cbz     x2, 1f
    ldr     x2, [x0, #(CTX_GIC3 + 8)]
    msr     S3_4_C12_C11_0, x2      // ICH_HCR_EL2
    ldr     x2, [x0, #(CTX_GIC3 + 16)]
    msr     S3_4_C12_C11_7, x2      // ICH_VMCR_EL2
    ldr     x2, [x0, #(CTX_GIC3 + 24)]
    msr     S3_4_C12_C8_0, x2       // ICH_AP0R0_EL2
    ldr     x2, [x0, #(CTX_GIC3 + 32)]
    msr     S3_4_C12_C9_0, x2       // ICH_AP1R0_EL2
    ldr     x2, [x0, #(CTX_GIC3 + 40)]
    msr     S3_4_C12_C12_0, x2      // ICH_LR0_EL2
    ldr     x2, [x0, #(CTX_GIC3 + 48)]
    msr     S3_4_C12_C12_1, x2
    ldr     x2, [x0, #(CTX_GIC3 + 56)]
    msr     S3_4_C12_C12_2, x2
    ldr     x2, [x0, #(CTX_GIC3 + 64)]
    msr     S3_4_C12_C12_3, x2
    isb
1:
.endm

// Save it, and turn the virtual interface off while gen runs.
.macro SAVE_ICH
    ldr     x2, [x0, #CTX_GIC3]
    cbz     x2, 1f
    mrs     x2, S3_4_C12_C11_0
    str     x2, [x0, #(CTX_GIC3 + 8)]
    mrs     x2, S3_4_C12_C11_7
    str     x2, [x0, #(CTX_GIC3 + 16)]
    mrs     x2, S3_4_C12_C8_0
    str     x2, [x0, #(CTX_GIC3 + 24)]
    mrs     x2, S3_4_C12_C9_0
    str     x2, [x0, #(CTX_GIC3 + 32)]
    mrs     x2, S3_4_C12_C12_0
    str     x2, [x0, #(CTX_GIC3 + 40)]
    mrs     x2, S3_4_C12_C12_1
    str     x2, [x0, #(CTX_GIC3 + 48)]
    mrs     x2, S3_4_C12_C12_2
    str     x2, [x0, #(CTX_GIC3 + 56)]
    mrs     x2, S3_4_C12_C12_3
    str     x2, [x0, #(CTX_GIC3 + 64)]
    msr     S3_4_C12_C11_0, xzr
    isb
1:
.endm

// x4..x30 into the context at \base.
.macro SAVE_X4_X30 base
    stp     x4, x5,   [\base, #(4 * 8)]
    stp     x6, x7,   [\base, #(6 * 8)]
    stp     x8, x9,   [\base, #(8 * 8)]
    stp     x10, x11, [\base, #(10 * 8)]
    stp     x12, x13, [\base, #(12 * 8)]
    stp     x14, x15, [\base, #(14 * 8)]
    stp     x16, x17, [\base, #(16 * 8)]
    stp     x18, x19, [\base, #(18 * 8)]
    stp     x20, x21, [\base, #(20 * 8)]
    stp     x22, x23, [\base, #(22 * 8)]
    stp     x24, x25, [\base, #(24 * 8)]
    stp     x26, x27, [\base, #(26 * 8)]
    stp     x28, x29, [\base, #(28 * 8)]
    str     x30,      [\base, #(30 * 8)]
.endm

// Every x register from the context at x0, then return to it.
.macro LOAD_X_AND_ERET
    ldp     x2, x3,   [x0, #(2 * 8)]
    ldp     x4, x5,   [x0, #(4 * 8)]
    ldp     x6, x7,   [x0, #(6 * 8)]
    ldp     x8, x9,   [x0, #(8 * 8)]
    ldp     x10, x11, [x0, #(10 * 8)]
    ldp     x12, x13, [x0, #(12 * 8)]
    ldp     x14, x15, [x0, #(14 * 8)]
    ldp     x16, x17, [x0, #(16 * 8)]
    ldp     x18, x19, [x0, #(18 * 8)]
    ldp     x20, x21, [x0, #(20 * 8)]
    ldp     x22, x23, [x0, #(22 * 8)]
    ldp     x24, x25, [x0, #(24 * 8)]
    ldp     x26, x27, [x0, #(26 * 8)]
    ldp     x28, x29, [x0, #(28 * 8)]
    ldr     x30,      [x0, #(30 * 8)]
    ldp     x0, x1,   [x0]
    eret
.endm

.macro LOWER reason
.balign 0x80
    stp     x0, x1, [sp, #-16]!
    mov     x1, #\reason
    b       hyp_lower
.endm

.macro STOP
.balign 0x80
    b       hyp_panic
.endm

.macro SELF_SYNC
.balign 0x80
    b       hyp_self_sync
.endm

// Fill the top of the board's framebuffer with `color` and kick the panel,
// if gen gave EL2 a framebuffer (`set_marker`). Uses x9..x12. A sign on
// screen of how far EL2 got, for hangs nothing else can report.
.macro PAINT color
    ldr     x9, =hyp_marker
    ldr     x10, [x9]
    cbz     x10, 99f
    ldr     w11, =\color
    mov     x12, #0x10000
98: str     w11, [x10], #4
    subs    x12, x12, #1
    b.ne    98b
    ldr     x10, [x9, #8]
    cbz     x10, 99f
    ldr     x11, [x9, #16]
    str     w11, [x10]
    dsb     sy
99:
.endm

.section .text.hyp, "ax"
.balign 0x800
.global hyp_vectors
hyp_vectors:
    STOP                    // EL2 itself, SP_EL0
    STOP
    STOP
    STOP
    SELF_SYNC               // EL2 itself, SP_EL2: synchronous
    STOP
    STOP
    STOP
    LOWER 1                 // EL1/EL0 AArch64: synchronous
    LOWER 2                 //   IRQ
    LOWER 3                 //   FIQ
    LOWER 4                 //   SError
    STOP                    // AArch32: never enabled
    STOP
    STOP
    STOP

// x1 = reason, [sp] = the interrupted x0, x1. TPIDR_EL2 holds the running
// guest's context, or 0 while gen runs.
hyp_lower:
    mrs     x0, tpidr_el2
    cbnz    x0, guest_exit
    cmp     x1, #1                  // gen only ever reaches EL2 by HVC
    b.ne    hyp_panic
    mrs     x0, esr_el2
    lsr     x0, x0, #26
    cmp     x0, #0x16
    b.ne    hyp_panic
    ldr     x0, [sp]
    cmp     x0, #{hvc_run}
    b.eq    host_run
    cmp     x0, #{hvc_flush}
    b.eq    host_flush
    cmp     x0, #{hvc_smc}
    b.eq    host_smc
    ldp     x0, x1, [sp], #16
    mov     x0, #-1                 // unknown call
    eret

host_flush:                         // x1 (on the stack) = VTTBR to flush
    ldr     x1, [sp, #8]
    msr     vttbr_el2, x1
    isb
    tlbi    vmalls12e1
    dsb     ish
    msr     vttbr_el2, xzr
    isb
    ldp     x0, x1, [sp], #16
    mov     x0, #0
    eret

host_smc:                           // gen's x1..x5 = the SMC's x0..x4
    ldp     x0, x1, [sp], #16
    ldr     x9, =hyp_smc_state      // in flight, and where gen resumes
    mov     x10, #1
    str     x10, [x9]
    mrs     x10, elr_el2
    str     x10, [x9, #8]
    mrs     x10, spsr_el2
    str     x10, [x9, #16]
    PAINT   0x00ffff00              // yellow: EL2 is about to make the SMC
    mov     x0, x1
    mov     x1, x2
    mov     x2, x3
    mov     x3, x4
    mov     x4, x5
    smc     #0
    PAINT   0x000000ff              // blue: the monitor returned
    ldr     x9, =hyp_smc_state
    str     xzr, [x9]
    ldr     x10, [x9, #8]
    msr     elr_el2, x10
    ldr     x10, [x9, #16]
    msr     spsr_el2, x10
    eret

// A synchronous exception in EL2 itself. During `host_smc` that is the
// SMC being refused (UNDEFINED): return to gen with x0 = 0xdead << 48 |
// ESR_EL2 and x1 = FAR_EL2 instead of stopping. Anything else is a bug.
hyp_self_sync:
    ldr     x9, =hyp_smc_state
    ldr     x10, [x9]
    cbz     x10, hyp_panic
    str     xzr, [x9]
    PAINT   0x00ff00ff              // magenta: the SMC trapped in EL2
    ldr     x9, =hyp_smc_state
    ldr     x10, [x9, #8]
    msr     elr_el2, x10
    ldr     x10, [x9, #16]
    msr     spsr_el2, x10
    mrs     x0, esr_el2
    mrs     x1, far_el2
    movz    x10, #0xdead, lsl #48
    orr     x0, x0, x10
    eret

// gen's context goes on this core's EL2 stack while the guest runs, so
// each core that runs guests has its own (and finds it again in
// guest_exit: nothing else uses the stack meanwhile).
host_run:                           // gen's x1 = the guest's context
    ldp     x0, x1, [sp], #16
    sub     sp, sp, #{ctx_size}
    stp     x0, x1, [sp]
    stp     x2, x3, [sp, #(2 * 8)]
    mov     x2, sp
    SAVE_X4_X30 x2
    ldr     x3, ={host_hcr}         // what EL2 restores gen with
    str     x3, [x2, #CTX_HCR]
    str     xzr, [x2, #(CTX_HCR + 8)]
    mov     x3, #{host_cnthctl}
    str     x3, [x2, #(CTX_HCR + 16)]
    mov     x0, x2
    SAVE_EL1
    ldr     x0, [x0, #8]
    msr     tpidr_el2, x0
    LOAD_EL1
    LOAD_ICH
    LOAD_X_AND_ERET

guest_exit:                         // x0 = the guest's context
    stp     x2, x3, [x0, #(2 * 8)]
    SAVE_X4_X30 x0
    mov     x9, x1                  // the reason
    ldp     x2, x3, [sp], #16
    stp     x2, x3, [x0]
    mrs     x2, esr_el2
    str     x2, [x0, #CTX_ESR]
    mrs     x2, far_el2
    str     x2, [x0, #(CTX_ESR + 8)]
    mrs     x2, hpfar_el2
    str     x2, [x0, #(CTX_ESR + 16)]
    SAVE_EL1
    SAVE_ICH
    msr     tpidr_el2, xzr
    mov     x0, sp                  // gen's context (host_run)
    add     sp, sp, #{ctx_size}
    LOAD_EL1
    str     x9, [x0]                // gen's hvc returns the reason in x0
    LOAD_X_AND_ERET

hyp_panic:                          // a bug in gen or here: stop this core
    PAINT   0x0000ffff              // cyan
    wfe
    b       hyp_panic

// Called on each core from _start (or smp.rs's _secondary) at EL2, before
// the stack or .bss exist. Leaves EL2 ready for `hyp_vectors` and returns;
// the caller then drops to EL1.
.global hyp_boot
hyp_boot:                           // x3 = top of this core's EL2 stack
    mov     sp, x3
    ldr     x1, =hyp_vectors
    msr     vbar_el2, x1
    // EL2's own translation: identity, from the board (isolation::hyp_l1_table).
    ldr     x1, =0xff04             // attr 0: Device-nGnRE, 1: Normal WB
    msr     mair_el2, x1
    ldr     x1, =((1 << 31) | (1 << 23) | (0b010 << 16) | (0b11 << 12) | (0b01 << 10) | (0b01 << 8) | 25)
    msr     tcr_el2, x1
    ldr     x1, =hyp_l1
    msr     ttbr0_el2, x1
    dsb     ish
    tlbi    alle2
    dsb     ish
    isb
    ldr     x1, =(0x30c50830 | (1 << 12) | (1 << 2) | 1)   // RES1, I, C, M
    msr     sctlr_el2, x1
    isb
    // What gen at EL1 sees and may do.
    mov     x1, #(1 << 31)          // HCR_EL2.RW, nothing trapped
    msr     hcr_el2, x1
    mov     x1, #0x33ff             // CPTR_EL2: RES1, FP/SIMD not trapped
    msr     cptr_el2, x1
    msr     hstr_el2, xzr
    mov     x1, #0b11               // CNTHCTL_EL2: EL1 physical timer/counter
    msr     cnthctl_el2, x1
    msr     cntvoff_el2, xzr
    msr     vttbr_el2, xzr
    msr     tpidr_el2, xzr
    mrs     x1, midr_el1
    msr     vpidr_el2, x1
    // gen at EL1 reads MPIDR_EL1 from VMPIDR_EL2: show it the real one
    // (LOAD_EL1 gives a guest its own).
    mrs     x1, mpidr_el1
    msr     vmpidr_el2, x1
    // Stage 2 for guests: 4 KiB granule, 39-bit IPA starting at level 1,
    // 40-bit PA, write-back inner shareable walks.
    ldr     x1, =((1 << 31) | (0b010 << 16) | (0b11 << 12) | (0b01 << 10) | (0b01 << 8) | (0b01 << 6) | 25)
    msr     vtcr_el2, x1
    // A GICv3 CPU interface is reached through system registers; let EL1
    // use them (ICC_SRE_EL2: Enable, DIB, DFB, SRE).
    mrs     x1, id_aa64pfr0_el1
    ubfx    x1, x1, #24, #4
    cbz     x1, 1f
    mov     x1, #0xf
    msr     S3_4_C12_C9_5, x1
    isb
    mrs     x1, S3_4_C12_C11_1      // ICH_VTR_EL2: ListRegs is n - 1
    and     x1, x1, #0x1f
    cmp     x1, #({ich_lrs} - 1)
    b.lo    1f
    ldr     x1, =hyp_gic3
    mov     x2, #1
    strb    w2, [x1]
1:  isb
    ldr     x1, =hyp_present
    mov     x2, #1
    strb    w2, [x1]
    ret

.section .data.hyp, "aw"
.global hyp_present
hyp_present:
    .byte   0
.global hyp_gic3
hyp_gic3:
    .byte   0
.balign 8
hyp_smc_state:                      // in flight, gen's ELR_EL2, SPSR_EL2
    .quad   0, 0, 0
.global hyp_marker
hyp_marker:                         // framebuffer, kick register, kick value
    .quad   0, 0, 0
"#,
    pc = const offset_of!(Context, pc),
    sys = const offset_of!(Context, sys),
    fpcr = const offset_of!(Context, fpcr),
    fp = const offset_of!(Context, fp),
    hcr = const offset_of!(Context, hcr),
    vmpidr = const offset_of!(Context, vmpidr),
    esr = const offset_of!(Context, esr),
    gic3 = const offset_of!(Context, gic3),
    ich_lrs = const ICH_LRS,
    hvc_run = const HVC_RUN,
    hvc_flush = const HVC_FLUSH,
    hvc_smc = const HVC_SMC,
    ctx_size = const CTX_SIZE,
    host_hcr = const HOST_HCR,
    host_cnthctl = const HOST_CNTHCTL,
);

/// A Context's size on the EL2 stack, rounded up to keep SP 16-aligned.
const CTX_SIZE: usize = (core::mem::size_of::<Context>() + 15) & !15;
const _: () = assert!(CTX_SIZE < 4096); // one SUB/ADD immediate

/// `hyp_boot`'s level 1 table, built from the board's memory layout.
#[repr(C, align(4096))]
struct HypL1([u64; 512]);

#[unsafe(export_name = "hyp_l1")]
#[unsafe(link_section = ".data.hyp")]
static HYP_L1: HypL1 = HypL1(crate::isolation::hyp_l1_table());

// The assembly relies on these.
const _: () = {
    assert!(offset_of!(Context, pstate) == offset_of!(Context, pc) + 8);
    assert!(offset_of!(Context, fpsr) == offset_of!(Context, fpcr) + 8);
    assert!(offset_of!(Context, vttbr) == offset_of!(Context, hcr) + 8);
    assert!(offset_of!(Context, cnthctl) == offset_of!(Context, hcr) + 16);
    assert!(offset_of!(Context, far) == offset_of!(Context, esr) + 8);
    assert!(offset_of!(Context, hpfar) == offset_of!(Context, esr) + 16);
    assert!(offset_of!(Context, fp) % 16 == 0);
    assert!(offset_of!(Context, ich_hcr) == offset_of!(Context, gic3) + 8);
    assert!(offset_of!(Context, ich_vmcr) == offset_of!(Context, gic3) + 16);
    assert!(offset_of!(Context, ich_ap0r0) == offset_of!(Context, gic3) + 24);
    assert!(offset_of!(Context, ich_ap1r0) == offset_of!(Context, gic3) + 32);
    assert!(offset_of!(Context, ich_lr) == offset_of!(Context, gic3) + 40);
    assert!(ICH_LRS == 4); // the assembly switches exactly four
};
