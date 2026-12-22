//! Exception vectors for EL1.
//!
//! When the CPU takes an exception (a fault, a system call from EL0, or an
//! interrupt), it jumps to an entry in this table. Each entry saves every
//! general-purpose register into a `TrapFrame` on the stack, the FP/SIMD
//! registers below it, and calls Rust.

use core::arch::{asm, global_asm};

/// Registers saved on entry. The layout must match `SAVE_REGS` below.
#[repr(C)]
pub struct TrapFrame {
    pub x: [u64; 31],
    pub elr: u64,
    pub spsr: u64,
    _pad: u64,
}

/// What kind of entry the CPU used, in vector-table order.
const KINDS: [&str; 4] = ["synchronous", "IRQ", "FIQ", "SError"];
/// Where the exception came from, in vector-table order.
const ORIGINS: [&str; 4] = ["EL1 (SP_EL0)", "EL1", "EL0 (AArch64)", "EL0 (AArch32)"];

global_asm!(
    r#"
.macro SAVE_REGS
    sub     sp, sp, #(34 * 8)
    stp     x0, x1,   [sp, #(0 * 8)]
    stp     x2, x3,   [sp, #(2 * 8)]
    stp     x4, x5,   [sp, #(4 * 8)]
    stp     x6, x7,   [sp, #(6 * 8)]
    stp     x8, x9,   [sp, #(8 * 8)]
    stp     x10, x11, [sp, #(10 * 8)]
    stp     x12, x13, [sp, #(12 * 8)]
    stp     x14, x15, [sp, #(14 * 8)]
    stp     x16, x17, [sp, #(16 * 8)]
    stp     x18, x19, [sp, #(18 * 8)]
    stp     x20, x21, [sp, #(20 * 8)]
    stp     x22, x23, [sp, #(22 * 8)]
    stp     x24, x25, [sp, #(24 * 8)]
    stp     x26, x27, [sp, #(26 * 8)]
    stp     x28, x29, [sp, #(28 * 8)]
    mrs     x9, elr_el1
    mrs     x10, spsr_el1
    stp     x30, x9,  [sp, #(30 * 8)]
    str     x10,      [sp, #(32 * 8)]
.endm

.macro RESTORE_REGS
    ldr     x10,      [sp, #(32 * 8)]
    ldp     x30, x9,  [sp, #(30 * 8)]
    msr     elr_el1, x9
    msr     spsr_el1, x10
    ldp     x0, x1,   [sp, #(0 * 8)]
    ldp     x2, x3,   [sp, #(2 * 8)]
    ldp     x4, x5,   [sp, #(4 * 8)]
    ldp     x6, x7,   [sp, #(6 * 8)]
    ldp     x8, x9,   [sp, #(8 * 8)]
    ldp     x10, x11, [sp, #(10 * 8)]
    ldp     x12, x13, [sp, #(12 * 8)]
    ldp     x14, x15, [sp, #(14 * 8)]
    ldp     x16, x17, [sp, #(16 * 8)]
    ldp     x18, x19, [sp, #(18 * 8)]
    ldp     x20, x21, [sp, #(20 * 8)]
    ldp     x22, x23, [sp, #(22 * 8)]
    ldp     x24, x25, [sp, #(24 * 8)]
    ldp     x26, x27, [sp, #(26 * 8)]
    ldp     x28, x29, [sp, #(28 * 8)]
    add     sp, sp, #(34 * 8)
.endm

.macro VECTOR index
.balign 0x80
    // An entry holds at most 32 instructions, so it saves state and
    // jumps to the shared tail.
    SAVE_REGS
    mov     x0, sp
    mov     x1, #\index
    b       exception_tail
.endm

.section .text
.balign 0x800
.global exception_vectors
exception_vectors:
    VECTOR 0
    VECTOR 1
    VECTOR 2
    VECTOR 3
    VECTOR 4
    VECTOR 5
    VECTOR 6
    VECTOR 7
    VECTOR 8
    VECTOR 9
    VECTOR 10
    VECTOR 11
    VECTOR 12
    VECTOR 13
    VECTOR 14
    VECTOR 15

exception_tail:
    // The handler is Rust, which uses FP/SIMD registers as it likes, and so
    // does the kernel code it interrupted (TLS above all): keep them.
    sub     sp, sp, #(34 * 16)
    stp     q0, q1, [sp, #(0 * 16)]
    stp     q2, q3, [sp, #(2 * 16)]
    stp     q4, q5, [sp, #(4 * 16)]
    stp     q6, q7, [sp, #(6 * 16)]
    stp     q8, q9, [sp, #(8 * 16)]
    stp     q10, q11, [sp, #(10 * 16)]
    stp     q12, q13, [sp, #(12 * 16)]
    stp     q14, q15, [sp, #(14 * 16)]
    stp     q16, q17, [sp, #(16 * 16)]
    stp     q18, q19, [sp, #(18 * 16)]
    stp     q20, q21, [sp, #(20 * 16)]
    stp     q22, q23, [sp, #(22 * 16)]
    stp     q24, q25, [sp, #(24 * 16)]
    stp     q26, q27, [sp, #(26 * 16)]
    stp     q28, q29, [sp, #(28 * 16)]
    stp     q30, q31, [sp, #(30 * 16)]
    mrs     x9, fpsr
    mrs     x10, fpcr
    str     x9,       [sp, #512]
    str     x10,      [sp, #520]
    bl      handle_exception
    ldr     x9,       [sp, #512]
    ldr     x10,      [sp, #520]
    msr     fpsr, x9
    msr     fpcr, x10
    ldp     q0, q1, [sp, #(0 * 16)]
    ldp     q2, q3, [sp, #(2 * 16)]
    ldp     q4, q5, [sp, #(4 * 16)]
    ldp     q6, q7, [sp, #(6 * 16)]
    ldp     q8, q9, [sp, #(8 * 16)]
    ldp     q10, q11, [sp, #(10 * 16)]
    ldp     q12, q13, [sp, #(12 * 16)]
    ldp     q14, q15, [sp, #(14 * 16)]
    ldp     q16, q17, [sp, #(16 * 16)]
    ldp     q18, q19, [sp, #(18 * 16)]
    ldp     q20, q21, [sp, #(20 * 16)]
    ldp     q22, q23, [sp, #(22 * 16)]
    ldp     q24, q25, [sp, #(24 * 16)]
    ldp     q26, q27, [sp, #(26 * 16)]
    ldp     q28, q29, [sp, #(28 * 16)]
    ldp     q30, q31, [sp, #(30 * 16)]
    add     sp, sp, #(34 * 16)
    RESTORE_REGS
    eret
"#
);

/// Point VBAR_EL1 at the table so the CPU uses it.
pub fn init() {
    unsafe extern "C" {
        static exception_vectors: u8;
    }
    // SAFETY: the table is 0x800-aligned and lives for the kernel's lifetime.
    unsafe {
        asm!(
            "msr vbar_el1, {v}",
            "isb",
            v = in(reg) &raw const exception_vectors,
        );
    }
}

#[unsafe(no_mangle)]
extern "C" fn handle_exception(frame: &mut TrapFrame, index: u64) {
    let kind = index as usize % 4;
    let origin = index as usize / 4;

    if kind == 1 {
        crate::irq::handle();
        if origin == 2 {
            crate::cell::on_interrupt_from_el0(frame);
        }
        return;
    }

    let esr: u64;
    let far: u64;
    // SAFETY: reading syndrome registers has no side effects.
    unsafe {
        asm!("mrs {}, esr_el1", out(reg) esr);
        asm!("mrs {}, far_el1", out(reg) far);
    }
    let class = (esr >> 26) & 0x3f;

    // Anything synchronous from EL0 belongs to the running Cell.
    if kind == 0 && origin == 2 {
        crate::cell::handle_from_el0(frame, esr, far);
        return;
    }

    // `fp_self_test`: use registers the interrupted code was using.
    if kind == 0 && class == 0x3c && esr & 0xffff == FP_TEST_BRK {
        // SAFETY: clears registers this function may clobber.
        unsafe {
            asm!(
                "movi v0.2d, #0", "movi v7.2d, #0", "movi v8.2d, #0", "movi v15.2d, #0",
                "movi v16.2d, #0", "movi v23.2d, #0", "movi v31.2d, #0",
                out("v0") _, out("v7") _, out("v8") _, out("v15") _, out("v16") _, out("v23") _, out("v31") _,
            );
        }
        frame.elr += 4;
        return;
    }

    // BRK from the kernel: report it and step over the instruction.
    if kind == 0 && class == 0x3c {
        crate::println!(
            "gen: breakpoint #{} at {:#x}, resuming",
            esr & 0xffff,
            frame.elr
        );
        frame.elr += 4;
        return;
    }

    panic!(
        "unhandled {} exception from {}: ESR={esr:#x} (class {class:#x}) ELR={:#x} FAR={far:#x}",
        KINDS[kind], ORIGINS[origin], frame.elr
    );
}

/// The breakpoint whose handler overwrites FP/SIMD registers on purpose.
const FP_TEST_BRK: u64 = 43;

/// Check that exceptions, interrupts included, leave the FP/SIMD registers
/// of the code they interrupt alone: fill some, take an exception that
/// overwrites them, and compare. A TLS key that changed while it was in a
/// register would be hard to find any other way.
pub fn fp_self_test() {
    for round in 0..3u32 {
        let changed: u64;
        // SAFETY: uses only the registers declared here; the handler steps
        // over the breakpoint.
        unsafe {
            asm!(
                "dup v0.2d, {p}", "dup v7.2d, {p}", "dup v8.2d, {p}", "dup v15.2d, {p}",
                "dup v16.2d, {p}", "dup v23.2d, {p}", "dup v31.2d, {p}",
                "brk #{brk}",
                "mov {c}, #0",
                "dup v1.2d, {p}",
                "eor v0.16b, v0.16b, v1.16b", "eor v7.16b, v7.16b, v1.16b",
                "eor v8.16b, v8.16b, v1.16b", "eor v15.16b, v15.16b, v1.16b",
                "eor v16.16b, v16.16b, v1.16b", "eor v23.16b, v23.16b, v1.16b",
                "eor v31.16b, v31.16b, v1.16b",
                "orr v0.16b, v0.16b, v7.16b", "orr v0.16b, v0.16b, v8.16b",
                "orr v0.16b, v0.16b, v15.16b", "orr v0.16b, v0.16b, v16.16b",
                "orr v0.16b, v0.16b, v23.16b", "orr v0.16b, v0.16b, v31.16b",
                "umov {t}, v0.d[0]", "orr {c}, {c}, {t}",
                "umov {t}, v0.d[1]", "orr {c}, {c}, {t}",
                p = in(reg) 0x5a5a_0f0f_3c3c_9696u64.rotate_left(round * 7),
                brk = const FP_TEST_BRK,
                c = out(reg) changed,
                t = out(reg) _,
                out("v0") _, out("v1") _, out("v7") _, out("v8") _, out("v15") _,
                out("v16") _, out("v23") _, out("v31") _,
            );
        }
        assert_eq!(changed, 0, "FP self-test: an exception changed the kernel's registers");
    }
}
