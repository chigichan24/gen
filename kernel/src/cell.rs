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
use crate::isolation::{self, CallStep, ARGS_AT, CODE_MAX, IO_SIZE, OUT_AT, STACK_TOP, Trap};
use crate::mmu::USER_WINDOW;

/// Cell system call numbers. This list is the whole kernel surface a Cell sees.
pub mod sys {
    /// exit(code) -> never returns
    pub const EXIT: u64 = crate::isolation::SYS_EXIT;
    /// log(ptr, len) -> 0, or an error if the buffer is outside the Cell
    pub const LOG: u64 = crate::isolation::SYS_LOG;
    /// call(id_ptr, id_len, args_ptr, args_len, out_ptr, out_cap)
    ///   -> bytes of JSON written to out, or an error
    pub const CALL: u64 = crate::isolation::SYS_CALL;
}

pub use crate::isolation::{
    ERR_BAD_ARGUMENT, ERR_BAD_BUFFER, ERR_DENIED, ERR_NOT_FOUND, ERR_NO_SUCH_CALL,
};

/// How a Cell finished.
#[derive(Debug)]
pub enum Outcome {
    Exited(u64),
    /// The Cell broke a rule. These details are what the Generator will get
    /// back to repair the Cell.
    Faulted { class: u64, elr: u64, far: u64 },
    /// The Cell used its CPU budget (`isolation::CELL_BUDGET_TICKS`) and was
    /// stopped at this address.
    RanTooLong { ticks: u64, elr: u64 },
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
            Outcome::RanTooLong { ticks, elr } => write!(
                f,
                "ran for {} ms without exiting and was stopped at offset {:#x} into the Cell",
                ticks * 1000 / crate::timer::TICK_HZ,
                elr.wrapping_sub(USER_WINDOW)
            ),
        }
    }
}

// The user window layout while a Cell runs is in `isolation` (CODE_MAX,
// ARGS_AT, OUT_AT, STACK_TOP), where Kani checks that the areas fit.
static mut RUNNING: bool = false;
// The tick the running Cell started on, and how many ticks it may use.
static mut STARTED: u64 = 0;
static mut BUDGET: u64 = isolation::CELL_BUDGET_TICKS;
// Set when the running Cell was stopped for using its budget.
static mut TIMED_OUT: Option<u64> = None;

// enter_user(entry, user_sp, a0..a3) saves the kernel's callee-saved registers and
// stack, then drops to EL0. leave_user(value) is the way back: it restores
// that state and makes enter_user return `value`.
global_asm!(
    r#"
.section .text
.global enter_user
enter_user:
    sub     sp, sp, #(22 * 8)
    // d8..d15 belong to the caller, and a Cell's system calls run Rust.
    stp     d8, d9,   [sp, #(14 * 8)]
    stp     d10, d11, [sp, #(16 * 8)]
    stp     d12, d13, [sp, #(18 * 8)]
    stp     d14, d15, [sp, #(20 * 8)]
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
    ldp     d8, d9,   [sp, #(14 * 8)]
    ldp     d10, d11, [sp, #(16 * 8)]
    ldp     d12, d13, [sp, #(18 * 8)]
    ldp     d14, d15, [sp, #(20 * 8)]
    add     sp, sp, #(22 * 8)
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
    run_with(code, grants, &[], [0; 4])
}

/// Run a Cell that implements a Function. It starts with
/// x0 = args pointer, x1 = args length, x2 = result buffer, x3 = its size,
/// writes JSON to the buffer, and exits with the JSON's length.
pub fn run_function(code: &[u8], grants: &[String], args: &str) -> Result<String, CellError> {
    if args.len() as u64 > IO_SIZE {
        return Err(CellError::BadOutput(String::from("arguments too large")));
    }
    // SAFETY: single core; RUNNING is only written around a Cell run.
    if unsafe { RUNNING } {
        return Err(CellError::Busy);
    }
    let grants: Vec<&str> = grants.iter().map(String::as_str).collect();
    result_of(run_with(code, &grants, args.as_bytes(), [ARGS_AT, args.len() as u64, OUT_AT, IO_SIZE]))
}

/// Run a proof-carrying Cell (compiled by `tools/pcc.py`). It starts with
/// x0 = its integer arguments (i64, in parameter order), x1 = how many,
/// x2 = result buffer, x3 = its size, and has no grants.
pub fn run_proved(code: &[u8], args: &[i64]) -> Result<String, CellError> {
    if args.len() as u64 * 8 > IO_SIZE {
        return Err(CellError::BadOutput(String::from("too many arguments")));
    }
    // SAFETY: single core; RUNNING is only written around a Cell run.
    if unsafe { RUNNING } {
        return Err(CellError::Busy);
    }
    let bytes: Vec<u8> = args.iter().flat_map(|v| v.to_le_bytes()).collect();
    result_of(run_with(code, &[], &bytes, [ARGS_AT, args.len() as u64, OUT_AT, IO_SIZE]))
}

/// A Function Cell exits with the length of the JSON it wrote.
fn result_of(outcome: Outcome) -> Result<String, CellError> {
    match outcome {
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

/// `run` with a CPU budget other than the default, in timer ticks.
pub fn run_with_budget(code: &[u8], grants: &[&str], ticks: u64) -> Outcome {
    // SAFETY: no Cell is running; `run_with` resets the budget afterwards.
    unsafe { BUDGET = ticks };
    run(code, grants)
}

/// A timer interrupt arrived while the Cell ran (called after the interrupt
/// is handled). Stop the Cell if it has used its budget.
pub fn on_interrupt_from_el0(frame: &TrapFrame) {
    // SAFETY: single core; the Cell is suspended in this exception.
    unsafe {
        if RUNNING && isolation::over_budget(STARTED, crate::timer::ticks(), BUDGET) {
            TIMED_OUT = Some(frame.elr);
            leave_user(FAULTED);
        }
    }
}

fn run_with(code: &[u8], grants: &[&str], input: &[u8], args: [u64; 4]) -> Outcome {
    assert!(code.len() as u64 <= CODE_MAX, "Cell too large");
    assert!(input.len() as u64 <= IO_SIZE, "Cell arguments too large");
    // SAFETY: the user window is mapped, writable by the kernel, and no
    // Cell is running, so nothing else uses it.
    unsafe {
        let window = core::slice::from_raw_parts_mut(USER_WINDOW as *mut u8, isolation::USER_WINDOW_SIZE as usize);
        isolation::fresh_window(window, code, (ARGS_AT - USER_WINDOW) as usize, input);
        sync_icache(USER_WINDOW, code.len() as u64);
        LAST_FAULT = None;
        TIMED_OUT = None;
        GRANTS = grants.iter().map(|g| String::from(*g)).collect();
        STARTED = crate::timer::ticks();
        RUNNING = true;
        let value = enter_user(USER_WINDOW, STACK_TOP, args[0], args[1], args[2], args[3]);
        RUNNING = false;
        let budget = BUDGET;
        BUDGET = isolation::CELL_BUDGET_TICKS;
        match (LAST_FAULT, TIMED_OUT) {
            (Some((class, elr, far)), _) if value == FAULTED => Outcome::Faulted { class, elr, far },
            (_, Some(elr)) if value == FAULTED => Outcome::RanTooLong { ticks: budget, elr },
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
    let number = match isolation::classify(esr, frame.x[8]) {
        Trap::Syscall(number) => number,
        // Not an SVC: the Cell faulted. Stop it and keep the details.
        // SAFETY: single core, and the Cell is not running any more.
        Trap::Fault { class } => unsafe {
            LAST_FAULT = Some((class, frame.elr, far));
            leave_user(FAULTED);
        },
    };

    let args = &frame.x;
    frame.x[0] = match number {
        sys::EXIT => unsafe { leave_user(args[0]) },
        sys::LOG => log(args[0], args[1]),
        sys::CALL => call(args[0], args[1], args[2], args[3], args[4], args[5]),
        _ => ERR_NO_SUCH_CALL,
    };
}

/// Borrow a buffer from the Cell, if it lies entirely inside the user window.
fn user_bytes(ptr: u64, len: u64) -> Option<&'static mut [u8]> {
    let inside = isolation::user_range_ok(ptr, len);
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
    let id = user_str(id_ptr, id_len);
    let (args, out) = (user_str(args_ptr, args_len), user_bytes(out_ptr, out_cap));
    // SAFETY: GRANTS is only written by `run` before the Cell starts.
    let grants = unsafe { &*(&raw const GRANTS) };
    // The permission decision is `isolation::call_decision`, which Kani
    // checks never lets an ungranted call through.
    let buffers_ok = args.is_some() && out.is_some();
    match isolation::call_decision(id, buffers_ok, grants, None, out_cap) {
        CallStep::Invoke => {}
        CallStep::Return(value) => return value,
    }
    let (Some(id), Some(args), Some(out)) = (id, args, out) else {
        return ERR_BAD_BUFFER;
    };
    match registry().call(id, args) {
        Ok(result) => match isolation::call_decision(Some(id), true, grants, Some(result.len() as u64), out_cap) {
            CallStep::Return(len) if len <= out_cap => {
                out[..result.len()].copy_from_slice(result.as_bytes());
                len
            }
            CallStep::Return(err) => err,
            CallStep::Invoke => ERR_BAD_ARGUMENT,
        },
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
        Err(function::Error::App { code, message }) => {
            crate::println!("gen: {id} failed in its app ({code}): {message}");
            ERR_BAD_ARGUMENT
        }
        Err(function::Error::Denied { package }) => {
            crate::println!("gen: a Cell called {id}, but the user has not allowed {package}");
            ERR_DENIED
        }
    }
}
