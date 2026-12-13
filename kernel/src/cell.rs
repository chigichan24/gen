//! Cells: the only place generated code runs.
//!
//! A Cell is native AArch64 code copied into the user window and run at EL0.
//! It reaches the kernel only through `svc #0` with a Cell system call number
//! in x8 and arguments in x0..x5. The result comes back in x0.
//!
//! For now one Cell runs at a time, to completion: `run` returns when the
//! Cell exits or faults.

use core::arch::{asm, global_asm};

use alloc::string::String;
use alloc::vec::Vec;

use crate::exceptions::TrapFrame;
use crate::function::{self, registry};
use crate::mmu::{USER_WINDOW, USER_WINDOW_SIZE};

/// Cell system call numbers. This list is the whole kernel surface a Cell sees.
pub mod sys {
    /// exit(code) -> never returns
    pub const EXIT: u64 = 0;
    /// log(ptr, len) -> 0, or an error if the buffer is outside the Cell
    pub const LOG: u64 = 1;
    /// call(id_ptr, id_len, args_ptr, args_len, out_ptr, out_cap)
    ///   -> bytes of JSON written to out, or an error
    pub const CALL: u64 = 2;
}

pub const ERR_BAD_BUFFER: u64 = u64::MAX;
pub const ERR_NO_SUCH_CALL: u64 = u64::MAX - 1;
/// The Function is not in this Cell's grants.
pub const ERR_NOT_GRANTED: u64 = u64::MAX - 2;
/// No such Function. Step 6 turns this into a function fault.
pub const ERR_NOT_FOUND: u64 = u64::MAX - 3;
pub const ERR_BAD_ARGUMENT: u64 = u64::MAX - 4;
pub const ERR_OUT_TOO_SMALL: u64 = u64::MAX - 5;

/// How a Cell finished.
#[derive(Debug)]
pub enum Outcome {
    Exited(u64),
    /// The Cell broke a rule. These details are what the Generator will get
    /// back to repair the Cell.
    Faulted { class: u64, elr: u64, far: u64 },
}

impl core::fmt::Display for Outcome {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Outcome::Exited(code) => write!(f, "exited with {code}"),
            Outcome::Faulted { class, elr, far } => write!(
                f,
                "faulted: exception class {class:#x} at {elr:#x} (offset {:#x} into the Cell), address {far:#x}",
                elr.wrapping_sub(USER_WINDOW)
            ),
        }
    }
}

// User window layout while a Cell runs:
//   [0, 1 MiB)            code
//   [1 MiB, +64 KiB)      arguments (JSON) for a Cell that implements a Function
//   [+64 KiB, +64 KiB)    result buffer
//   ... stack, growing down from the top of the window
const CODE_MAX: usize = 1024 * 1024;
const ARGS_AT: u64 = USER_WINDOW + CODE_MAX as u64;
const IO_SIZE: u64 = 64 * 1024;
const OUT_AT: u64 = ARGS_AT + IO_SIZE;
const STACK_TOP: u64 = USER_WINDOW + USER_WINDOW_SIZE;
static mut RUNNING: bool = false;

// enter_user(entry, user_sp, a0..a3) saves the kernel's callee-saved registers and
// stack, then drops to EL0. leave_user(value) is the way back: it restores
// that state and makes enter_user return `value`.
global_asm!(
    r#"
.section .text
.global enter_user
enter_user:
    sub     sp, sp, #(14 * 8)
    stp     x19, x20, [sp, #(0 * 8)]
    stp     x21, x22, [sp, #(2 * 8)]
    stp     x23, x24, [sp, #(4 * 8)]
    stp     x25, x26, [sp, #(6 * 8)]
    stp     x27, x28, [sp, #(8 * 8)]
    stp     x29, x30, [sp, #(10 * 8)]
    mrs     x9, daif                // leave_user runs inside an exception,
    str     x9, [sp, #(12 * 8)]     // where IRQs are masked: restore later
    adrp    x9, KERNEL_SP
    mov     x10, sp
    str     x10, [x9, :lo12:KERNEL_SP]
    msr     elr_el1, x0
    msr     sp_el0, x1
    msr     spsr_el1, xzr       // EL0t with interrupts unmasked
    mov     x0, x2              // the Cell's four arguments
    mov     x1, x3
    mov     x2, x4
    mov     x3, x5
    // Clear everything else so no kernel value leaks into the Cell.
    mov     x4, xzr
    mov     x5, xzr
    mov     x6, xzr
    mov     x7, xzr
    mov     x8, xzr
    mov     x9, xzr
    mov     x10, xzr
    mov     x11, xzr
    mov     x12, xzr
    mov     x13, xzr
    mov     x14, xzr
    mov     x15, xzr
    mov     x16, xzr
    mov     x17, xzr
    mov     x18, xzr
    mov     x19, xzr
    mov     x20, xzr
    mov     x21, xzr
    mov     x22, xzr
    mov     x23, xzr
    mov     x24, xzr
    mov     x25, xzr
    mov     x26, xzr
    mov     x27, xzr
    mov     x28, xzr
    mov     x29, xzr
    mov     x30, xzr
    eret

.global leave_user
leave_user:
    adrp    x9, KERNEL_SP
    ldr     x10, [x9, :lo12:KERNEL_SP]
    mov     sp, x10
    ldp     x19, x20, [sp, #(0 * 8)]
    ldp     x21, x22, [sp, #(2 * 8)]
    ldp     x23, x24, [sp, #(4 * 8)]
    ldp     x25, x26, [sp, #(6 * 8)]
    ldp     x27, x28, [sp, #(8 * 8)]
    ldp     x29, x30, [sp, #(10 * 8)]
    ldr     x9, [sp, #(12 * 8)]
    msr     daif, x9
    add     sp, sp, #(14 * 8)
    ret
"#
);

#[unsafe(no_mangle)]
static mut KERNEL_SP: u64 = 0;

unsafe extern "C" {
    fn enter_user(entry: u64, user_sp: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> u64;
    fn leave_user(value: u64) -> !;
}

// `leave_user` can only return a u64, so the outcome waits here.
static mut LAST_FAULT: Option<(u64, u64, u64)> = None;
// The Functions the running Cell may call: its catalog.
static mut GRANTS: Vec<String> = Vec::new();
const FAULTED: u64 = u64::MAX;

/// Copy `code` into the user window and run it at EL0 until it finishes.
/// The Cell may call only the Functions named in `grants`.
pub fn run(code: &[u8], grants: &[&str]) -> Outcome {
    run_with(code, grants, [0; 4])
}

/// Run a Cell that implements a Function. It starts with
/// x0 = args pointer, x1 = args length, x2 = result buffer, x3 = its size,
/// writes JSON to the buffer, and exits with the JSON's length.
pub fn run_function(code: &[u8], grants: &[String], args: &str) -> Result<String, CellError> {
    if args.len() as u64 > IO_SIZE {
        return Err(CellError::BadOutput(String::from("arguments too large")));
    }
    // SAFETY: the user window is mapped and no Cell is running.
    unsafe {
        if RUNNING {
            return Err(CellError::Busy);
        }
        core::ptr::copy_nonoverlapping(args.as_ptr(), ARGS_AT as *mut u8, args.len());
    }
    let grants: Vec<&str> = grants.iter().map(String::as_str).collect();
    match run_with(code, &grants, [ARGS_AT, args.len() as u64, OUT_AT, IO_SIZE]) {
        Outcome::Exited(len) if len <= IO_SIZE => {
            // SAFETY: the Cell has finished; the buffer is in the user window.
            let out = unsafe { core::slice::from_raw_parts(OUT_AT as *const u8, len as usize) };
            let text = core::str::from_utf8(out).map_err(|_| CellError::BadOutput(String::from("result is not UTF-8")))?;
            match serde_json::from_str::<serde_json::Value>(text) {
                Ok(_) => Ok(String::from(text)),
                Err(e) => Err(CellError::BadOutput(alloc::format!("result is not JSON ({e}): {text}"))),
            }
        }
        Outcome::Exited(code) => Err(CellError::BadOutput(alloc::format!("exit code {code:#x} is not a result length"))),
        fault => Err(CellError::Fault(fault)),
    }
}

#[derive(Debug)]
pub enum CellError {
    /// A Cell is already running (Cells do not nest yet).
    Busy,
    Fault(Outcome),
    BadOutput(String),
}

impl core::fmt::Display for CellError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CellError::Busy => write!(f, "another Cell is running"),
            CellError::Fault(outcome) => write!(f, "{outcome}"),
            CellError::BadOutput(why) => write!(f, "{why}"),
        }
    }
}

fn run_with(code: &[u8], grants: &[&str], args: [u64; 4]) -> Outcome {
    assert!(code.len() <= CODE_MAX, "Cell too large");
    let dst = USER_WINDOW as *mut u8;
    // SAFETY: the user window is mapped, writable by the kernel, and no
    // Cell is running, so nothing else uses it.
    unsafe {
        core::ptr::copy_nonoverlapping(code.as_ptr(), dst, code.len());
        sync_icache(USER_WINDOW, code.len() as u64);
        LAST_FAULT = None;
        GRANTS = grants.iter().map(|g| String::from(*g)).collect();
        RUNNING = true;
        let value = enter_user(USER_WINDOW, STACK_TOP, args[0], args[1], args[2], args[3]);
        RUNNING = false;
        match LAST_FAULT {
            Some((class, elr, far)) if value == FAULTED => Outcome::Faulted { class, elr, far },
            _ => Outcome::Exited(value),
        }
    }
}

/// New code was written through the data cache; make the CPU fetch it.
unsafe fn sync_icache(start: u64, len: u64) {
    let mut line = start & !63;
    while line < start + len {
        // SAFETY: cleans cache lines of memory we just wrote.
        unsafe { asm!("dc cvau, {}", in(reg) line) };
        line += 64;
    }
    // SAFETY: barriers and a full I-cache invalidate are always allowed at EL1.
    unsafe { asm!("dsb ish", "ic iallu", "dsb ish", "isb") };
}

/// Synchronous exception from EL0: a system call or a fault.
pub fn handle_from_el0(frame: &mut TrapFrame, esr: u64, far: u64) {
    let class = (esr >> 26) & 0x3f;
    if class != 0x15 {
        // Not an SVC: the Cell faulted. Stop it and keep the details.
        // SAFETY: single core, and the Cell is not running any more.
        unsafe {
            LAST_FAULT = Some((class, frame.elr, far));
            leave_user(FAULTED);
        }
    }

    let args = &frame.x;
    frame.x[0] = match args[8] {
        sys::EXIT => unsafe { leave_user(args[0]) },
        sys::LOG => log(args[0], args[1]),
        sys::CALL => call(args[0], args[1], args[2], args[3], args[4], args[5]),
        _ => ERR_NO_SUCH_CALL,
    };
}

/// Borrow a buffer from the Cell, if it lies entirely inside the user window.
fn user_bytes(ptr: u64, len: u64) -> Option<&'static mut [u8]> {
    let inside = ptr >= USER_WINDOW
        && len <= USER_WINDOW_SIZE
        && ptr.checked_add(len).is_some_and(|end| end <= USER_WINDOW + USER_WINDOW_SIZE);
    // SAFETY: the range was checked to lie inside the user window, which
    // only the running Cell and this call use.
    inside.then(|| unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len as usize) })
}

fn user_str(ptr: u64, len: u64) -> Option<&'static str> {
    core::str::from_utf8(user_bytes(ptr, len)?).ok()
}

fn log(ptr: u64, len: u64) -> u64 {
    match user_str(ptr, len) {
        Some(text) => {
            crate::println!("cell: {text}");
            0
        }
        None => ERR_BAD_BUFFER,
    }
}

fn call(id_ptr: u64, id_len: u64, args_ptr: u64, args_len: u64, out_ptr: u64, out_cap: u64) -> u64 {
    let (Some(id), Some(args), Some(out)) = (
        user_str(id_ptr, id_len),
        user_str(args_ptr, args_len),
        user_bytes(out_ptr, out_cap),
    ) else {
        return ERR_BAD_BUFFER;
    };
    // SAFETY: GRANTS is only written by `run` before the Cell starts.
    let granted = unsafe { (*(&raw const GRANTS)).iter().any(|g| g == id) };
    if !granted {
        return ERR_NOT_GRANTED;
    }
    match registry().call(id, args) {
        Ok(result) if result.len() <= out.len() => {
            out[..result.len()].copy_from_slice(result.as_bytes());
            result.len() as u64
        }
        Ok(_) => ERR_OUT_TOO_SMALL,
        Err(function::Error::NotFound) => ERR_NOT_FOUND,
        Err(function::Error::InvalidArgument(why)) => {
            crate::println!("gen: {id} rejected its arguments: {why}");
            ERR_BAD_ARGUMENT
        }
        Err(function::Error::Disabled) => ERR_NOT_FOUND,
        Err(function::Error::Cell(why)) => {
            crate::println!("gen: {id} failed: {why}");
            ERR_BAD_ARGUMENT
        }
    }
}
