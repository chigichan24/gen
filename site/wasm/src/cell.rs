//! Cells, as in `kernel/src/cell.rs`, but without a CPU to drop to EL0.
//!
//! The kernel copies a Cell's machine code into the user window and runs it
//! natively at EL0; the MMU stops it from touching anything else. Here the
//! same bytes run in a small AArch64 interpreter that has only the user
//! window as memory. The layout of the window, the entry registers, the
//! Cell system calls, the error values and the fault report (exception
//! class, ELR, FAR) are the kernel's, so a Cell that works here works there,
//! and one that faults there faults here in the same way.
//!
//! The interpreter covers the A64 base integer instructions a Cell
//! normally needs. Floating point and SIMD are reported as undefined
//! instructions (exception class 0x0).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use serde_json::json;

use crate::function::{self, registry};
use crate::isolation::{self, CallStep, ARGS_AT, CODE_MAX, IO_SIZE, OUT_AT, STACK_TOP, USER_WINDOW, USER_WINDOW_SIZE};

pub mod sys {
    pub const EXIT: u64 = crate::isolation::SYS_EXIT;
    pub const LOG: u64 = crate::isolation::SYS_LOG;
    pub const CALL: u64 = crate::isolation::SYS_CALL;
}

pub use crate::isolation::{
    ERR_BAD_ARGUMENT, ERR_BAD_BUFFER, ERR_DENIED, ERR_NOT_FOUND, ERR_NOT_GRANTED, ERR_NO_SUCH_CALL, ERR_OUT_TOO_SMALL,
};

/// The kernel has no time limit yet; a browser tab needs one.
const STEP_LIMIT: u64 = 20_000_000;

#[derive(Debug)]
pub enum Outcome {
    Exited(u64),
    Faulted { class: u64, elr: u64, far: u64 },
    /// Only in the browser: the Cell ran past `STEP_LIMIT` instructions.
    RanTooLong,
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
            Outcome::RanTooLong => write!(f, "ran for more than {STEP_LIMIT} instructions and was stopped"),
        }
    }
}

// The window layout (CODE_MAX, ARGS_AT, OUT_AT, STACK_TOP) and the checks
// below come from kernel/src/isolation.rs, the file Kani model-checks.

static mut RUNNING: bool = false;
static mut GRANTS: Vec<String> = Vec::new();
/// The user window: the only memory a Cell can reach.
static mut WINDOW: Vec<u8> = Vec::new();
/// System calls of the current run, for the page's timeline.
static mut TRACE: Vec<serde_json::Value> = Vec::new();

fn window() -> &'static mut Vec<u8> {
    // SAFETY: single thread.
    unsafe {
        if WINDOW.is_empty() {
            WINDOW = alloc::vec![0; USER_WINDOW_SIZE as usize];
        }
        &mut WINDOW
    }
}

pub fn run(code: &[u8], grants: &[&str]) -> Outcome {
    run_with(code, grants, [0; 4])
}

pub fn run_function(code: &[u8], grants: &[String], args: &str) -> Result<String, CellError> {
    if args.len() as u64 > IO_SIZE {
        return Err(CellError::BadOutput(String::from("arguments too large")));
    }
    // SAFETY: single thread.
    unsafe {
        if RUNNING {
            return Err(CellError::Busy);
        }
    }
    let at = (ARGS_AT - USER_WINDOW) as usize;
    window()[at..at + args.len()].copy_from_slice(args.as_bytes());
    let grants: Vec<&str> = grants.iter().map(String::as_str).collect();
    result_of(run_with(code, &grants, [ARGS_AT, args.len() as u64, OUT_AT, IO_SIZE]))
}

/// Same as `run_proved` in kernel/src/cell.rs: integer arguments, no grants.
pub fn run_proved(code: &[u8], args: &[i64]) -> Result<String, CellError> {
    if args.len() as u64 * 8 > IO_SIZE {
        return Err(CellError::BadOutput(String::from("too many arguments")));
    }
    // SAFETY: single thread.
    unsafe {
        if RUNNING {
            return Err(CellError::Busy);
        }
    }
    let at = (ARGS_AT - USER_WINDOW) as usize;
    for (i, value) in args.iter().enumerate() {
        window()[at + 8 * i..at + 8 * i + 8].copy_from_slice(&value.to_le_bytes());
    }
    result_of(run_with(code, &[], [ARGS_AT, args.len() as u64, OUT_AT, IO_SIZE]))
}

fn result_of(outcome: Outcome) -> Result<String, CellError> {
    match outcome {
        Outcome::Exited(len) if len <= IO_SIZE => {
            let at = (OUT_AT - USER_WINDOW) as usize;
            let out = &window()[at..at + len as usize];
            let text = core::str::from_utf8(out).map_err(|_| CellError::BadOutput(String::from("result is not UTF-8")))?;
            match serde_json::from_str::<serde_json::Value>(text) {
                Ok(_) => Ok(String::from(text)),
                Err(e) => Err(CellError::BadOutput(format!("result is not JSON ({e}): {text}"))),
            }
        }
        Outcome::Exited(code) => Err(CellError::BadOutput(format!("exit code {code:#x} is not a result length"))),
        fault => Err(CellError::Fault(fault)),
    }
}

#[derive(Debug)]
pub enum CellError {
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
    assert!(code.len() as u64 <= CODE_MAX, "Cell too large");
    window()[..code.len()].copy_from_slice(code);
    // SAFETY: single thread; a nested run is refused with Busy above.
    unsafe {
        GRANTS = grants.iter().map(|g| String::from(*g)).collect();
        TRACE = Vec::new();
        RUNNING = true;
    }
    let mut cpu = Cpu::new(USER_WINDOW, STACK_TOP, args);
    let outcome = cpu.run();
    // SAFETY: single thread.
    let trace = unsafe {
        RUNNING = false;
        core::mem::take(&mut TRACE)
    };
    crate::web::event(
        &json!({
            "type": "cell",
            "bytes": code.len(),
            "grants": grants,
            "instructions": cpu.steps,
            "syscalls": trace,
            "outcome": format!("{outcome}"),
        })
        .to_string(),
    );
    outcome
}

fn user_bytes(ptr: u64, len: u64) -> Option<&'static mut [u8]> {
    let inside = isolation::user_range_ok(ptr, len);
    let at = ptr.wrapping_sub(USER_WINDOW) as usize;
    inside.then(|| &mut window()[at..at + len as usize])
}

fn user_str(ptr: u64, len: u64) -> Option<&'static str> {
    core::str::from_utf8(user_bytes(ptr, len)?).ok()
}

fn syscall(x: &[u64; 31]) -> Result<u64, Outcome> {
    let (nr, result) = match x[8] {
        sys::EXIT => {
            // SAFETY: single thread.
            unsafe { TRACE.push(json!({ "call": "exit", "detail": null, "result": format!("{}", x[0]) })) };
            return Err(Outcome::Exited(x[0]));
        }
        sys::LOG => ("log", log(x[0], x[1])),
        sys::CALL => ("call", call(x[0], x[1], x[2], x[3], x[4], x[5])),
        _ => ("unknown", ERR_NO_SUCH_CALL),
    };
    let detail = match x[8] {
        sys::LOG => user_str(x[0], x[1]).map(String::from),
        sys::CALL => user_str(x[0], x[1]).map(String::from),
        _ => None,
    };
    // SAFETY: single thread.
    unsafe { TRACE.push(json!({ "call": nr, "detail": detail, "result": error_name(result) })) };
    Ok(result)
}

fn error_name(value: u64) -> String {
    match value {
        ERR_BAD_BUFFER => String::from("ERR_BAD_BUFFER"),
        ERR_NO_SUCH_CALL => String::from("ERR_NO_SUCH_CALL"),
        ERR_NOT_GRANTED => String::from("ERR_NOT_GRANTED"),
        ERR_NOT_FOUND => String::from("ERR_NOT_FOUND"),
        ERR_BAD_ARGUMENT => String::from("ERR_BAD_ARGUMENT"),
        ERR_OUT_TOO_SMALL => String::from("ERR_OUT_TOO_SMALL"),
        ERR_DENIED => String::from("ERR_DENIED"),
        v => format!("{v}"),
    }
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
    let id = user_str(id_ptr, id_len).map(String::from);
    let args = user_str(args_ptr, args_len).map(String::from);
    let buffers_ok = args.is_some() && user_bytes(out_ptr, out_cap).is_some();
    // SAFETY: single thread; GRANTS is written only before the Cell starts.
    let grants = unsafe { &*(&raw const GRANTS) };
    // The same permission decision as the kernel: isolation::call_decision.
    match isolation::call_decision(id.as_deref(), buffers_ok, grants, None, out_cap) {
        CallStep::Invoke => {}
        CallStep::Return(value) => return value,
    }
    let (Some(id), Some(args)) = (id, args) else {
        return ERR_BAD_BUFFER;
    };
    match registry().call(&id, &args) {
        Ok(result) => match isolation::call_decision(Some(&id), true, grants, Some(result.len() as u64), out_cap) {
            CallStep::Return(len) if len <= out_cap => {
                let out = user_bytes(out_ptr, out_cap).unwrap();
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

// ------------------------------------------------------------ interpreter

/// Exception classes the kernel reports (ESR_EL1.EC).
const EC_UNKNOWN: u64 = 0x00;
const EC_INSTRUCTION_ABORT: u64 = 0x20;
const EC_PC_ALIGNMENT: u64 = 0x22;
const EC_DATA_ABORT: u64 = 0x24;

struct Cpu {
    x: [u64; 31],
    sp: u64,
    pc: u64,
    n: bool,
    z: bool,
    c: bool,
    v: bool,
    steps: u64,
    /// Exclusive monitor for ldxr/stxr.
    exclusive: Option<u64>,
}

type Step = Result<(), Outcome>;

fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}

fn sign_extend(value: u64, width: u32) -> u64 {
    let shift = 64 - width;
    (((value << shift) as i64) >> shift) as u64
}

fn mask(sf: bool) -> u64 {
    if sf { u64::MAX } else { 0xffff_ffff }
}

fn ones(n: u32) -> u64 {
    if n >= 64 { u64::MAX } else { (1u64 << n) - 1 }
}

fn ror(value: u64, amount: u32, width: u32) -> u64 {
    let amount = amount % width;
    let value = value & ones(width);
    if amount == 0 {
        return value;
    }
    ((value >> amount) | (value << (width - amount))) & ones(width)
}

fn replicate(value: u64, esize: u32, width: u32) -> u64 {
    let mut out = 0;
    let mut at = 0;
    while at < width {
        out |= (value & ones(esize)) << at;
        at += esize;
    }
    out
}

/// DecodeBitMasks from the Arm ARM: (wmask, tmask), or None if reserved.
fn decode_bit_masks(n: u32, imms: u32, immr: u32, immediate: bool, width: u32) -> Option<(u64, u64)> {
    let combined = (n << 6) | (!imms & 0x3f);
    if combined == 0 {
        return None;
    }
    let len = 31 - combined.leading_zeros();
    if len < 1 || (1 << len) > width {
        return None;
    }
    let levels = (1u32 << len) - 1;
    if immediate && (imms & levels) == levels {
        return None;
    }
    let s = imms & levels;
    let r = immr & levels;
    let d = s.wrapping_sub(r) & levels;
    let esize = 1u32 << len;
    let welem = ones(s + 1);
    let telem = ones(d + 1);
    Some((replicate(ror(welem, r, esize), esize, width), replicate(telem, esize, width)))
}

impl Cpu {
    fn new(entry: u64, sp: u64, args: [u64; 4]) -> Cpu {
        let mut x = [0; 31];
        x[..4].copy_from_slice(&args);
        Cpu { x, sp, pc: entry, n: false, z: false, c: false, v: false, steps: 0, exclusive: None }
    }

    fn run(&mut self) -> Outcome {
        loop {
            if self.steps >= STEP_LIMIT {
                return Outcome::RanTooLong;
            }
            self.steps += 1;
            if let Err(outcome) = self.step() {
                return outcome;
            }
        }
    }

    fn fault(&self, class: u64, far: u64) -> Outcome {
        Outcome::Faulted { class, elr: self.pc, far }
    }

    // Registers: number 31 is the zero register or sp, by instruction.
    fn r(&self, n: u32) -> u64 {
        if n == 31 { 0 } else { self.x[n as usize] }
    }
    fn rsp(&self, n: u32) -> u64 {
        if n == 31 { self.sp } else { self.x[n as usize] }
    }
    fn set(&mut self, n: u32, value: u64, sf: bool) {
        if n != 31 {
            self.x[n as usize] = value & mask(sf);
        }
    }
    fn set_sp(&mut self, n: u32, value: u64, sf: bool) {
        if n == 31 {
            self.sp = value & mask(sf);
        } else {
            self.x[n as usize] = value & mask(sf);
        }
    }

    fn load(&self, addr: u64, size: u64) -> Result<u64, Outcome> {
        let in_window = isolation::user_range_ok(addr, size);
        if !in_window {
            return Err(self.fault(EC_DATA_ABORT, addr));
        }
        let at = (addr - USER_WINDOW) as usize;
        let w = window();
        let mut value = 0u64;
        for i in 0..size as usize {
            value |= (w[at + i] as u64) << (8 * i);
        }
        Ok(value)
    }

    fn store(&self, addr: u64, size: u64, value: u64) -> Step {
        let in_window = isolation::user_range_ok(addr, size);
        if !in_window {
            return Err(self.fault(EC_DATA_ABORT, addr));
        }
        let at = (addr - USER_WINDOW) as usize;
        let w = window();
        for i in 0..size as usize {
            w[at + i] = (value >> (8 * i)) as u8;
        }
        Ok(())
    }

    fn condition(&self, cond: u32) -> bool {
        let result = match cond >> 1 {
            0 => self.z,
            1 => self.c,
            2 => self.n,
            3 => self.v,
            4 => self.c && !self.z,
            5 => self.n == self.v,
            6 => self.n == self.v && !self.z,
            _ => true,
        };
        if cond & 1 == 1 && cond != 0b1111 { !result } else { result }
    }

    /// AddWithCarry, setting flags when asked.
    fn add_with_carry(&mut self, a: u64, b: u64, carry: bool, sf: bool, set_flags: bool) -> u64 {
        let width = if sf { 64 } else { 32 };
        let (a, b) = (a & mask(sf), b & mask(sf));
        let unsigned = a as u128 + b as u128 + carry as u128;
        let result = (unsigned as u64) & mask(sf);
        if set_flags {
            let signed = sign_extend(a, width) as i64 as i128 + sign_extend(b, width) as i64 as i128 + carry as i128;
            self.n = (result >> (width - 1)) & 1 == 1;
            self.z = result == 0;
            self.c = unsigned >> width != 0;
            self.v = sign_extend(result, width) as i64 as i128 != signed;
        }
        result
    }

    fn shift(&self, value: u64, kind: u32, amount: u32, sf: bool) -> u64 {
        let width = if sf { 64 } else { 32 };
        let value = value & mask(sf);
        let amount = amount % width;
        match kind {
            0 => (value << amount) & mask(sf),
            1 => value >> amount,
            2 => (sign_extend(value, width) as i64 >> amount) as u64 & mask(sf),
            _ => ror(value, amount, width),
        }
    }

    fn extend(&self, value: u64, option: u32, amount: u32) -> u64 {
        let v = match option {
            0 => value & 0xff,
            1 => value & 0xffff,
            2 => value & 0xffff_ffff,
            3 => value,
            4 => sign_extend(value & 0xff, 8),
            5 => sign_extend(value & 0xffff, 16),
            6 => sign_extend(value & 0xffff_ffff, 32),
            _ => value,
        };
        v << amount
    }

    fn step(&mut self) -> Step {
        if self.pc & 3 != 0 {
            return Err(self.fault(EC_PC_ALIGNMENT, self.pc));
        }
        let i = match self.load(self.pc, 4) {
            Ok(word) => word as u32,
            Err(_) => return Err(self.fault(EC_INSTRUCTION_ABORT, self.pc)),
        };
        let pc = self.pc;
        self.pc = pc.wrapping_add(4);
        let result = match bits(i, 28, 25) {
            0b1000 | 0b1001 => self.data_immediate(i, pc),
            0b1010 | 0b1011 => self.branch(i, pc),
            0b0100 | 0b0110 | 0b1100 | 0b1110 => self.load_store(i, pc),
            0b0101 | 0b1101 => self.data_register(i),
            _ => Err(()),
        };
        match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(outcome)) => {
                // Faults report the instruction that caused them.
                Err(match outcome {
                    Outcome::Faulted { class, far, .. } => Outcome::Faulted { class, elr: pc, far },
                    other => other,
                })
            }
            Err(()) => {
                self.pc = pc;
                Err(self.fault(EC_UNKNOWN, 0))
            }
        }
    }

    fn data_immediate(&mut self, i: u32, pc: u64) -> Result<Step, ()> {
        let sf = bits(i, 31, 31) == 1;
        let rd = bits(i, 4, 0);
        let rn = bits(i, 9, 5);
        match bits(i, 25, 23) {
            0b000 | 0b001 => {
                // ADR / ADRP
                let imm = sign_extend(((bits(i, 23, 5) << 2) | bits(i, 30, 29)) as u64, 21);
                let value = if bits(i, 31, 31) == 1 {
                    (pc & !0xfff).wrapping_add(imm << 12)
                } else {
                    pc.wrapping_add(imm)
                };
                self.set(rd, value, true);
            }
            0b010 => {
                // ADD/SUB (immediate)
                let mut imm = bits(i, 21, 10) as u64;
                if bits(i, 22, 22) == 1 {
                    imm <<= 12;
                }
                let sub = bits(i, 30, 30) == 1;
                let flags = bits(i, 29, 29) == 1;
                let a = self.rsp(rn);
                let result = if sub {
                    self.add_with_carry(a, !imm, true, sf, flags)
                } else {
                    self.add_with_carry(a, imm, false, sf, flags)
                };
                if flags { self.set(rd, result, sf) } else { self.set_sp(rd, result, sf) }
            }
            0b100 => {
                // Logical (immediate)
                let width = if sf { 64 } else { 32 };
                let n = bits(i, 22, 22);
                if !sf && n == 1 {
                    return Err(());
                }
                let (imm, _) = decode_bit_masks(n, bits(i, 15, 10), bits(i, 21, 16), true, width).ok_or(())?;
                let a = self.r(rn) & mask(sf);
                match bits(i, 30, 29) {
                    0 => self.set_sp(rd, a & imm, sf),
                    1 => self.set_sp(rd, a | imm, sf),
                    2 => self.set_sp(rd, a ^ imm, sf),
                    _ => {
                        let result = a & imm;
                        self.set_nz(result, sf);
                        self.set(rd, result, sf);
                    }
                }
            }
            0b101 => {
                // Move wide
                let hw = bits(i, 22, 21);
                if !sf && hw > 1 {
                    return Err(());
                }
                let shift = hw * 16;
                let imm = (bits(i, 20, 5) as u64) << shift;
                match bits(i, 30, 29) {
                    0 => self.set(rd, !imm, sf),
                    2 => self.set(rd, imm, sf),
                    3 => {
                        let keep = self.r(rd) & !(0xffffu64 << shift);
                        self.set(rd, keep | imm, sf);
                    }
                    _ => return Err(()),
                }
            }
            0b110 => {
                // Bitfield: SBFM, BFM, UBFM
                let width = if sf { 64 } else { 32 };
                let n = bits(i, 22, 22);
                if (n == 1) != sf {
                    return Err(());
                }
                let immr = bits(i, 21, 16);
                let imms = bits(i, 15, 10);
                let (wmask, tmask) = decode_bit_masks(n, imms, immr, false, width).ok_or(())?;
                let src = self.r(rn) & mask(sf);
                let opc = bits(i, 30, 29);
                let (inzero, extend) = match opc {
                    0 => (true, true),
                    1 => (false, false),
                    2 => (true, false),
                    _ => return Err(()),
                };
                let dst = if inzero { 0 } else { self.r(rd) & mask(sf) };
                let bot = (dst & !wmask) | (ror(src, immr, width) & wmask);
                let top = if extend {
                    if (src >> imms) & 1 == 1 { mask(sf) } else { 0 }
                } else {
                    dst
                };
                self.set(rd, ((top & !tmask) | (bot & tmask)) & mask(sf), sf);
            }
            _ => {
                // EXTR
                let width = if sf { 64 } else { 32 };
                let lsb = bits(i, 15, 10);
                let rm = bits(i, 20, 16);
                let hi = self.r(rn) & mask(sf);
                let lo = self.r(rm) & mask(sf);
                let value = if lsb == 0 { lo } else { (lo >> lsb) | (hi << (width - lsb)) };
                self.set(rd, value, sf);
            }
        }
        Ok(Ok(()))
    }

    fn set_nz(&mut self, result: u64, sf: bool) {
        let width = if sf { 64 } else { 32 };
        self.n = (result >> (width - 1)) & 1 == 1;
        self.z = result & mask(sf) == 0;
        self.c = false;
        self.v = false;
    }

    fn branch(&mut self, i: u32, pc: u64) -> Result<Step, ()> {
        if bits(i, 30, 26) == 0b00101 {
            // B, BL
            let offset = sign_extend((bits(i, 25, 0) as u64) << 2, 28);
            if bits(i, 31, 31) == 1 {
                self.x[30] = pc + 4;
            }
            self.pc = pc.wrapping_add(offset);
        } else if bits(i, 30, 25) == 0b011010 {
            // CBZ, CBNZ
            let sf = bits(i, 31, 31) == 1;
            let value = self.r(bits(i, 4, 0)) & mask(sf);
            let nonzero = bits(i, 24, 24) == 1;
            if (value != 0) == nonzero {
                self.pc = pc.wrapping_add(sign_extend((bits(i, 23, 5) as u64) << 2, 21));
            }
        } else if bits(i, 30, 25) == 0b011011 {
            // TBZ, TBNZ
            let bit = (bits(i, 31, 31) << 5) | bits(i, 23, 19);
            let set = (self.r(bits(i, 4, 0)) >> bit) & 1 == 1;
            if set == (bits(i, 24, 24) == 1) {
                self.pc = pc.wrapping_add(sign_extend((bits(i, 18, 5) as u64) << 2, 16));
            }
        } else if bits(i, 31, 24) == 0b0101_0100 && bits(i, 4, 4) == 0 {
            // B.cond
            if self.condition(bits(i, 3, 0)) {
                self.pc = pc.wrapping_add(sign_extend((bits(i, 23, 5) as u64) << 2, 21));
            }
        } else if bits(i, 31, 21) == 0b1101_0100_000 && bits(i, 4, 0) == 1 {
            // SVC: the only way into the kernel.
            return Ok(match syscall(&self.x) {
                Ok(value) => {
                    self.x[0] = value;
                    Ok(())
                }
                Err(outcome) => Err(outcome),
            });
        } else if bits(i, 31, 25) == 0b1101011 {
            // BR, BLR, RET
            let target = self.r(bits(i, 9, 5));
            match bits(i, 24, 21) {
                0 | 2 => {}
                1 => self.x[30] = pc + 4,
                _ => return Err(()),
            }
            self.pc = target;
        } else if bits(i, 31, 22) == 0b1101_0101_00 {
            // System: hints (NOP, YIELD, ...) and barriers do nothing here.
            let crn = bits(i, 15, 12);
            if bits(i, 21, 19) == 0b000 && bits(i, 4, 0) == 31 && (crn == 2 || crn == 3) {
                return Ok(Ok(()));
            }
            return Err(());
        } else {
            return Err(());
        }
        Ok(Ok(()))
    }

    fn load_store(&mut self, i: u32, pc: u64) -> Result<Step, ()> {
        if bits(i, 26, 26) == 1 {
            return Err(()); // SIMD and floating point
        }
        let rt = bits(i, 4, 0);
        let rn = bits(i, 9, 5);
        // Load register (literal)
        if bits(i, 29, 27) == 0b011 && bits(i, 25, 24) == 0 {
            let addr = pc.wrapping_add(sign_extend((bits(i, 23, 5) as u64) << 2, 21));
            let value = match bits(i, 31, 30) {
                0 => self.load(addr, 4).map(|v| v),
                1 => self.load(addr, 8),
                2 => self.load(addr, 4).map(|v| sign_extend(v, 32)),
                _ => return Ok(Ok(())), // PRFM
            };
            return Ok(value.map(|v| self.set(rt, v, true)));
        }
        // Load/store exclusive and acquire/release
        if bits(i, 29, 24) == 0b001000 {
            let size = 1u64 << bits(i, 31, 30);
            let load = bits(i, 22, 22) == 1;
            let exclusive = bits(i, 23, 23) == 0;
            if bits(i, 21, 21) == 1 {
                return Err(()); // pairs
            }
            let addr = self.rsp(rn);
            if load {
                let value = match self.load(addr, size) {
                    Ok(v) => v,
                    Err(e) => return Ok(Err(e)),
                };
                if exclusive {
                    self.exclusive = Some(addr);
                }
                self.set(rt, value, true);
            } else {
                let value = self.r(rt);
                if exclusive {
                    let rs = bits(i, 20, 16);
                    if self.exclusive.take() == Some(addr) {
                        if let Err(e) = self.store(addr, size, value) {
                            return Ok(Err(e));
                        }
                        self.set(rs, 0, false);
                    } else {
                        self.set(rs, 1, false);
                    }
                } else if let Err(e) = self.store(addr, size, value) {
                    return Ok(Err(e));
                }
            }
            return Ok(Ok(()));
        }
        // Load/store pair
        if bits(i, 29, 27) == 0b101 {
            let opc = bits(i, 31, 30);
            let load = bits(i, 22, 22) == 1;
            let (size, signed) = match opc {
                0 => (4u64, false),
                1 if load => (4, true),
                2 => (8, false),
                _ => return Err(()),
            };
            let offset = sign_extend(bits(i, 21, 15) as u64, 7).wrapping_mul(size);
            let base = self.rsp(rn);
            let (addr, writeback) = match bits(i, 24, 23) {
                1 => (base, Some(base.wrapping_add(offset))),
                3 => (base.wrapping_add(offset), Some(base.wrapping_add(offset))),
                _ => (base.wrapping_add(offset), None),
            };
            let rt2 = bits(i, 14, 10);
            if load {
                let a = match self.load(addr, size) {
                    Ok(v) => v,
                    Err(e) => return Ok(Err(e)),
                };
                let b = match self.load(addr + size, size) {
                    Ok(v) => v,
                    Err(e) => return Ok(Err(e)),
                };
                let fix = |v: u64| if signed { sign_extend(v, 32) } else { v };
                self.set(rt, fix(a), true);
                self.set(rt2, fix(b), true);
            } else {
                let (a, b) = (self.r(rt), self.r(rt2));
                if let Err(e) = self.store(addr, size, a) {
                    return Ok(Err(e));
                }
                if let Err(e) = self.store(addr + size, size, b) {
                    return Ok(Err(e));
                }
            }
            if let Some(wb) = writeback {
                self.set_sp(rn, wb, true);
            }
            return Ok(Ok(()));
        }
        // Load/store register
        if bits(i, 29, 27) == 0b111 {
            let size_bits = bits(i, 31, 30);
            let size = 1u64 << size_bits;
            let opc = bits(i, 23, 22);
            let base = self.rsp(rn);
            let (addr, writeback) = if bits(i, 25, 24) == 0b01 {
                (base.wrapping_add((bits(i, 21, 10) as u64) << size_bits), None)
            } else if bits(i, 25, 24) == 0b00 && bits(i, 21, 21) == 0 {
                let imm = sign_extend(bits(i, 20, 12) as u64, 9);
                match bits(i, 11, 10) {
                    0 | 2 => (base.wrapping_add(imm), None),
                    1 => (base, Some(base.wrapping_add(imm))),
                    _ => (base.wrapping_add(imm), Some(base.wrapping_add(imm))),
                }
            } else if bits(i, 25, 24) == 0b00 && bits(i, 11, 10) == 0b10 {
                let option = bits(i, 15, 13);
                if option & 0b010 == 0 {
                    return Err(());
                }
                let amount = if bits(i, 12, 12) == 1 { size_bits } else { 0 };
                (base.wrapping_add(self.extend(self.r(bits(i, 20, 16)), option, amount)), None)
            } else {
                return Err(());
            };
            match opc {
                0 => {
                    if let Err(e) = self.store(addr, size, self.r(rt)) {
                        return Ok(Err(e));
                    }
                }
                1 => match self.load(addr, size) {
                    Ok(v) => self.set(rt, v, true),
                    Err(e) => return Ok(Err(e)),
                },
                _ if size_bits == 3 => return Ok(Ok(())), // PRFM
                _ if size_bits == 2 && opc == 3 => return Err(()),
                _ => match self.load(addr, size) {
                    // LDRSB/LDRSH/LDRSW: opc 2 extends to 64 bits, 3 to 32.
                    Ok(v) => self.set(rt, sign_extend(v, 8 * size as u32), opc == 2),
                    Err(e) => return Ok(Err(e)),
                },
            }
            if let Some(wb) = writeback {
                self.set_sp(rn, wb, true);
            }
            return Ok(Ok(()));
        }
        Err(())
    }

    fn data_register(&mut self, i: u32) -> Result<Step, ()> {
        let sf = bits(i, 31, 31) == 1;
        let width = if sf { 64 } else { 32 };
        let rd = bits(i, 4, 0);
        let rn = bits(i, 9, 5);
        let rm = bits(i, 20, 16);
        if bits(i, 28, 24) == 0b01010 {
            // Logical (shifted register)
            let mut b = self.shift(self.r(rm), bits(i, 23, 22), bits(i, 15, 10), sf);
            if bits(i, 21, 21) == 1 {
                b = !b & mask(sf);
            }
            let a = self.r(rn) & mask(sf);
            let result = match bits(i, 30, 29) {
                0 => a & b,
                1 => a | b,
                2 => a ^ b,
                _ => {
                    self.set_nz(a & b, sf);
                    a & b
                }
            };
            self.set(rd, result, sf);
        } else if bits(i, 28, 24) == 0b01011 {
            // Add/subtract (shifted or extended register)
            let sub = bits(i, 30, 30) == 1;
            let flags = bits(i, 29, 29) == 1;
            let extended = bits(i, 21, 21) == 1;
            let (a, b) = if extended {
                let amount = bits(i, 12, 10);
                if amount > 4 {
                    return Err(());
                }
                (self.rsp(rn), self.extend(self.r(rm), bits(i, 15, 13), amount))
            } else {
                if bits(i, 23, 22) == 3 {
                    return Err(());
                }
                (self.r(rn), self.shift(self.r(rm), bits(i, 23, 22), bits(i, 15, 10), sf))
            };
            let result = if sub {
                self.add_with_carry(a, !b, true, sf, flags)
            } else {
                self.add_with_carry(a, b, false, sf, flags)
            };
            if extended && !flags { self.set_sp(rd, result, sf) } else { self.set(rd, result, sf) }
        } else if bits(i, 28, 24) == 0b11011 {
            // Data processing (3 source)
            let a = self.r(bits(i, 14, 10));
            let (n, m) = (self.r(rn), self.r(rm));
            let minus = bits(i, 15, 15) == 1;
            let value = match bits(i, 23, 21) {
                0 => {
                    let product = n.wrapping_mul(m);
                    if minus { a.wrapping_sub(product) } else { a.wrapping_add(product) }
                }
                1 => {
                    let product = (sign_extend(n & 0xffff_ffff, 32) as i64).wrapping_mul(sign_extend(m & 0xffff_ffff, 32) as i64) as u64;
                    if minus { a.wrapping_sub(product) } else { a.wrapping_add(product) }
                }
                5 => {
                    let product = (n & 0xffff_ffff).wrapping_mul(m & 0xffff_ffff);
                    if minus { a.wrapping_sub(product) } else { a.wrapping_add(product) }
                }
                2 => ((n as i64 as i128 * m as i64 as i128) >> 64) as u64,
                6 => ((n as u128 * m as u128) >> 64) as u64,
                _ => return Err(()),
            };
            self.set(rd, value, sf);
        } else if bits(i, 28, 21) == 0b1101_0000 {
            // ADC, SBC (and their flag-setting forms)
            let sub = bits(i, 30, 30) == 1;
            let flags = bits(i, 29, 29) == 1;
            let b = if sub { !self.r(rm) } else { self.r(rm) };
            let result = self.add_with_carry(self.r(rn), b, self.c, sf, flags);
            self.set(rd, result, sf);
        } else if bits(i, 28, 21) == 0b1101_0010 {
            // CCMN, CCMP
            let b = if bits(i, 11, 11) == 1 { bits(i, 20, 16) as u64 } else { self.r(rm) };
            if self.condition(bits(i, 15, 12)) {
                let a = self.r(rn);
                if bits(i, 30, 30) == 1 {
                    self.add_with_carry(a, !b, true, sf, true);
                } else {
                    self.add_with_carry(a, b, false, sf, true);
                }
            } else {
                let nzcv = bits(i, 3, 0);
                self.n = nzcv & 8 != 0;
                self.z = nzcv & 4 != 0;
                self.c = nzcv & 2 != 0;
                self.v = nzcv & 1 != 0;
            }
        } else if bits(i, 28, 21) == 0b1101_0100 {
            // CSEL, CSINC, CSINV, CSNEG
            let value = if self.condition(bits(i, 15, 12)) {
                self.r(rn)
            } else {
                let m = self.r(rm);
                match (bits(i, 30, 30), bits(i, 11, 10)) {
                    (0, 0) => m,
                    (0, 1) => m.wrapping_add(1),
                    (1, 0) => !m,
                    (1, 1) => m.wrapping_neg(),
                    _ => return Err(()),
                }
            };
            self.set(rd, value, sf);
        } else if bits(i, 28, 21) == 0b1101_0110 {
            let a = self.r(rn) & mask(sf);
            if bits(i, 30, 30) == 0 {
                // Data processing (2 source)
                let b = self.r(rm) & mask(sf);
                let value = match bits(i, 15, 10) {
                    0b000010 => a.checked_div(b).unwrap_or(0),
                    0b000011 => {
                        if b == 0 {
                            0
                        } else {
                            let (x, y) = (sign_extend(a, width) as i64, sign_extend(b, width) as i64);
                            x.wrapping_div(y) as u64
                        }
                    }
                    0b001000 => self.shift(a, 0, (b % width as u64) as u32, sf),
                    0b001001 => self.shift(a, 1, (b % width as u64) as u32, sf),
                    0b001010 => self.shift(a, 2, (b % width as u64) as u32, sf),
                    0b001011 => self.shift(a, 3, (b % width as u64) as u32, sf),
                    _ => return Err(()),
                };
                self.set(rd, value, sf);
            } else {
                // Data processing (1 source)
                let value = match bits(i, 15, 10) {
                    0 => {
                        let r = a.reverse_bits();
                        if sf { r } else { r >> 32 }
                    }
                    1 => {
                        let mut out = 0;
                        for k in (0..width).step_by(16) {
                            let half = (a >> k) & 0xffff;
                            out |= (((half & 0xff) << 8) | (half >> 8)) << k;
                        }
                        out
                    }
                    2 if !sf => (a as u32).swap_bytes() as u64,
                    2 => {
                        let lo = (a as u32).swap_bytes() as u64;
                        let hi = ((a >> 32) as u32).swap_bytes() as u64;
                        lo | (hi << 32)
                    }
                    3 if sf => a.swap_bytes(),
                    4 => {
                        if sf { a.leading_zeros() as u64 } else { (a as u32).leading_zeros() as u64 }
                    }
                    5 => {
                        let s = sign_extend(a, width);
                        let flipped = if (s as i64) < 0 { !s } else { s };
                        (flipped.leading_zeros() - 1 - (64 - width)) as u64
                    }
                    _ => return Err(()),
                };
                self.set(rd, value, sf);
            }
        } else {
            return Err(());
        }
        Ok(Ok(()))
    }
}
