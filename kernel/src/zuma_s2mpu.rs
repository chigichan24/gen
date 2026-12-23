//! The S2MPU in front of the Pixel 8's PCIe port and storage controller
//! (HSI2): gen sets it so that the Wi-Fi chip reaches its own pool of
//! memory and nothing else, before it lets the chip reach memory at all.
//!
//! The unit is off when gen starts, and then it lets everything through.
//! What the tables allow is decided in `s2mpu.rs`, where it is proved; this
//! file writes them to the hardware and reads them back. The order of the
//! steps follows Google's hypervisor driver (`pkvm-s2mpu/common/hyp/
//! s2mpu.c`, version 9).
//!
//! The storage controller sits behind the same unit and gen's tables hold
//! for both, so once the chip is confined the storage is shut out until a
//! restart. An Android guest needs the storage: `confine` refuses while
//! there is a guest, and a guest cannot open its disk afterwards.
//!
//! `test` uses that: a storage read is a device's write to memory, at an
//! address gen picks, before the chip has run anything.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::s2mpu::{Fault, Plan, GIBS, FIXED_GIBS, TABLE_WORDS};
use crate::zuma::{delay_us, wait_for};

const BASE: usize = 0x131F_0000;
const CTRL0: usize = BASE;
const TABLE_WALK: usize = BASE + 0x10;
const IRQ_ENABLE_SET: usize = BASE + 0x20;
const IRQ_CLEAR: usize = BASE + 0x2C;
const PROTECT_SET: usize = BASE + 0x50;
const PROTECT_CLEAR: usize = BASE + 0x54;
/// The two above only take writes; which streams are checked reads here.
const PROTECTED: usize = BASE + 0x58;
const VERSION: usize = BASE + 0x60;
const STATUS: usize = BASE + 0x68;
const ERROR_RESPONSE_SET: usize = BASE + 0x70;
const CONTEXTS: usize = BASE + 0x100;
const CONTEXT_STREAMS: usize = BASE + 0x104;
const INVALIDATE_ALL: usize = BASE + 0x1000;
const BARRIER: usize = BASE + 0x102C;
const BARRIER_DONE: usize = BASE + 0x1030;
const FAULTS: usize = BASE + 0x2000;

const STREAMS: usize = 8;
const ALL: u32 = 0xFF;
/// Context n serves stream n, all valid.
const CONTEXTS_ONE_TO_ONE: u32 = 0xFEDC_BA98;

const fn gib_entry(stream: usize, gib: u64) -> usize {
    BASE + 0x4000 + stream * 0x200 + gib as usize * 8
}

// Memory in the bootloader's reserved region (abl@f8800000, 32 MiB), which
// nothing uses once gen runs but the USB controller (from 0xf8f2_4000) and
// the storage driver (0xfa00_0000 to 0xfa20_0000): device memory to gen, so
// the CPU and the devices agree on it without cache maintenance.
pub const POOL: usize = 0xF980_0000;
pub const POOL_SIZE: usize = 0x80_0000;
const TABLE: usize = 0xFA20_0000;
/// A page outside the pool, for showing that a device cannot reach it.
pub const CANARY: usize = 0xFA30_0000;

const PLAN: Plan = Plan::new(POOL as u64, (POOL + POOL_SIZE) as u64, TABLE as u64).expect("a pool the unit can confine");
const _: () = assert!(!PLAN.contains(CANARY as u64) && CANARY >= TABLE + TABLE_WORDS * 4);

// For `test`: the storage driver's lists, with and without its data buffer.
const STORAGE: Plan = Plan::new(crate::ufs::UCD as u64, (crate::ufs::BUFFER + crate::ufs::BUFFER_SIZE) as u64, TABLE as u64).expect("a plan");
const STORAGE_LISTS: Plan = Plan::new(crate::ufs::UCD as u64, crate::ufs::BUFFER as u64, TABLE as u64).expect("a plan");

const OPEN: u8 = 0;
const CONFINED: u8 = 1;
/// `test` ran, or setting up failed: neither the chip nor the storage gets
/// to memory again before a restart.
const SPENT: u8 = 2;
static STATE: AtomicU8 = AtomicU8::new(OPEN);

/// Is the storage shut out of memory?
pub fn confined() -> bool {
    STATE.load(Ordering::Relaxed) != OPEN
}

/// May the chip have bus mastering? The hardware is asked again, not only
/// gen's own note of it.
pub fn pool_only() -> bool {
    STATE.load(Ordering::Relaxed) == CONFINED && verify(&PLAN).is_ok()
}

fn r32(addr: usize) -> u32 {
    // SAFETY: S2MPU registers or the bootloader's region, both in a device
    // GiB of gen's map; aligned 32-bit accesses.
    unsafe { (addr as *const u32).read_volatile() }
}

fn w32(addr: usize, v: u32) {
    // SAFETY: as for `r32`.
    unsafe { (addr as *mut u32).write_volatile(v) }
}

fn dsb() {
    // SAFETY: a barrier only.
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

/// Drop what the unit has cached and wait for accesses under way.
fn invalidate() -> Result<(), String> {
    dsb();
    w32(INVALIDATE_ALL, 1);
    let mut done = false;
    for _ in 0..5 {
        w32(BARRIER, 1);
        done = wait_for(1_000, || r32(BARRIER_DONE) & 1 != 0);
        if done {
            break;
        }
    }
    if !done || !wait_for(10_000, || r32(STATUS) & 0b11 == 0) {
        return Err(format!("the unit does not finish invalidating (status {:#x})", r32(STATUS)));
    }
    Ok(())
}

/// Set the unit to `plan` for every stream and turn it on. The devices
/// behind it must be quiet: while the entries change it lets everything
/// through, or nothing.
fn apply(plan: &Plan) -> Result<(), String> {
    let version = r32(VERSION);
    if version >> 24 != 0x90 || r32(CONTEXTS) & 0xF != STREAMS as u32 {
        return Err(format!("not the unit gen knows: version {version:#x}, {} contexts", r32(CONTEXTS) & 0xF));
    }
    for i in 0..TABLE_WORDS {
        w32(plan.table() as usize + 4 * i, plan.word(i));
    }
    dsb();
    w32(CONTEXT_STREAMS, CONTEXTS_ONE_TO_ONE);
    for stream in 0..STREAMS {
        for gib in (0..GIBS).filter(|g| !FIXED_GIBS.contains(g)) {
            let (table, attr) = plan.gib_entry(gib);
            w32(gib_entry(stream, gib), table);
            w32(gib_entry(stream, gib) + 4, attr);
        }
    }
    invalidate()?;
    w32(ERROR_RESPONSE_SET, ALL); // a denied access gets an error answer
    w32(IRQ_CLEAR, ALL);
    w32(IRQ_ENABLE_SET, ALL); // so that faults are recorded; no handler
    w32(CTRL0, 0);
    w32(TABLE_WALK, 0);
    w32(PROTECT_SET, ALL);
    dsb();
    invalidate()?;
    verify(plan)
}

/// Does the hardware hold `plan`: on for every stream, every entry and
/// every table word?
fn verify(plan: &Plan) -> Result<(), String> {
    let on = r32(PROTECTED);
    if on & ALL != ALL || r32(CONTEXT_STREAMS) != CONTEXTS_ONE_TO_ONE {
        return Err(format!("not on for every stream ({on:#x}, contexts {:#x})", r32(CONTEXT_STREAMS)));
    }
    for stream in 0..STREAMS {
        for gib in 0..GIBS {
            let (table, attr) = plan.gib_entry(gib);
            let (t, a) = (r32(gib_entry(stream, gib)), r32(gib_entry(stream, gib) + 4));
            if a != attr || (attr != 0 && t != table) {
                return Err(format!("stream {stream} GiB {gib}: {t:#x} {a:#x}, not {table:#x} {attr:#x}"));
            }
        }
    }
    match (0..TABLE_WORDS).find(|&i| r32(plan.table() as usize + 4 * i) != plan.word(i)) {
        Some(i) => Err(format!("table word {i} did not keep its value")),
        None => Ok(()),
    }
}

/// The first denied access since the last call, if any.
pub fn take_fault() -> Option<(usize, Fault)> {
    let streams = r32(FAULTS) & ALL;
    if streams == 0 {
        return None;
    }
    let stream = streams.trailing_zeros() as usize;
    let at = FAULTS + 4 + 0x20 * stream;
    let fault = Fault::new(r32(at), r32(at + 4), r32(at + 12));
    w32(IRQ_CLEAR, 1 << stream);
    dsb();
    Some((stream, fault))
}

fn fault_text(fault: Option<(usize, Fault)>) -> String {
    match fault {
        Some((stream, f)) => format!(
            "denied: {} at {:#x}, stream {stream}, kind {}",
            if f.write { "write" } else { "read" },
            f.pa,
            f.kind
        ),
        None => String::from("no denied access"),
    }
}

/// Confine the chip to the pool, for good.
pub fn confine() -> Result<String, String> {
    match STATE.load(Ordering::Relaxed) {
        CONFINED => return Ok(String::from("s2mpu: already confined")),
        SPENT => return Err(String::from("the test ran or an earlier try failed; restart the phone first")),
        _ => {}
    }
    if crate::guest::with_guest(|_| ()).is_some() {
        return Err(String::from("a guest is running, and it needs the storage behind the same unit"));
    }
    if crate::local_model::reading() {
        return Err(String::from("gen is reading its model from the storage behind the same unit; try again in a moment"));
    }
    STATE.store(SPENT, Ordering::Relaxed);
    crate::ufs::shut_out();
    for i in (0..POOL_SIZE).step_by(4) {
        w32(POOL + i, 0);
    }
    apply(&PLAN)?;
    STATE.store(CONFINED, Ordering::Relaxed);
    Ok(format!("s2mpu: devices reach {POOL:#x}..{:#x} and nothing else", POOL + POOL_SIZE))
}

/// Two storage reads of block 0, one allowed and one not. The storage must
/// be up (`ufs init`); reading is all that is asked of it.
fn test() -> Result<String, String> {
    if confined() {
        return Err(String::from("restart the phone first"));
    }
    if crate::guest::with_guest(|_| ()).is_some() {
        return Err(String::from("a guest is running"));
    }
    if !crate::ufs::ready() {
        return Err(String::from("run `ufs init` first"));
    }
    const PATTERN: u32 = 0x6765_6E21;
    let buffer = crate::ufs::BUFFER;
    let fill = || (0..crate::ufs::BLOCK).step_by(4).for_each(|i| w32(buffer + i, PATTERN));
    let changed = || (0..crate::ufs::BLOCK).step_by(4).filter(|&i| r32(buffer + i) != PATTERN).count();
    STATE.store(SPENT, Ordering::Relaxed);

    fill();
    apply(&STORAGE)?;
    let result = crate::ufs::read(0, 0, 1);
    delay_us(1_000);
    let mut out = format!("allowed: read {result:?}, {} of 1024 words changed, {}", changed(), fault_text(take_fault()));
    let allowed = result.is_ok() && changed() > 0;

    if allowed {
        fill();
        w32(PROTECT_CLEAR, ALL);
        apply(&STORAGE_LISTS)?;
        let result = crate::ufs::read(0, 0, 1);
        delay_us(1_000);
        let fault = take_fault();
        out.push_str(&format!("\nnot allowed: read {result:?}, {} of 1024 words changed, {}", changed(), fault_text(fault)));
        let named = fault.is_some_and(|(_, f)| f.write && f.pa & !0xFFF == buffer as u64);
        out.push_str(if changed() == 0 && named { "\nthe unit confines" } else { "\nTHE UNIT DOES NOT CONFINE" });
    } else {
        out.push_str("\nthe allowed read did not work, so this shows nothing");
    }
    crate::ufs::shut_out();
    Ok(out)
}

fn state() -> String {
    format!(
        "on for streams {:#04x}, gen: {}\n{}",
        r32(PROTECTED) & ALL,
        match STATE.load(Ordering::Relaxed) {
            OPEN => "not set up",
            CONFINED if pool_only() => "confined to the pool (read back)",
            CONFINED => "set up, but the hardware differs",
            _ => "tested or failed, restart",
        },
        fault_text(take_fault())
    )
}

/// `s2mpu state | test | confine`.
pub fn command(args: &[&str]) -> String {
    let result = match args {
        ["state"] => Ok(state()),
        ["test"] => test(),
        ["confine"] => confine(),
        _ => return String::from("s2mpu state | test | confine"),
    };
    let text = result.unwrap_or_else(|e| format!("s2mpu: {e}"));
    crate::println!("{text}");
    text
}
