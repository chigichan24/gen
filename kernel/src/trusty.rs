//! Trusty, the small operating system the Pixel 8 runs in its secure world,
//! as far as gen needs it: one connection at a time to one of its services.
//! gen uses it to have the audio processor started (`zuma_aoc.rs`), which
//! the phone's security chip (GSA) does only when asked through Trusty.
//!
//! How it goes (facts from Google's drivers/trusty, as linux-omarchy-mobile
//! carries it; the code is gen's own): memory is shared by FF-A calls, which
//! give each piece a number; messages go through two virtio rings in shared
//! memory, whose descriptors name buffers by that number; and Trusty runs
//! only while a core of ours is inside a call to it, so waiting for an
//! answer means calling it with nothing to do. One of its programs may
//! belong to one core and runs only when *that* core calls, so gen calls
//! from every core.
//!
//! Trusty sees only what is shared here: static pages of gen's that hold
//! nothing else. They stay shared until a restart.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;

use crate::println;
use crate::zuma::{counter, delay_us, frequency};

type Result<T> = core::result::Result<T, String>;

const PAGE: usize = 4096;

// Calls to the secure world. Fast ones return at once; standard ones may
// come back early and want to be continued.
const API_VERSION: u32 = 0xBC00_000B;
const VERSION_TEXT: u32 = 0xBC00_000A;
const RESTART_LAST: u32 = 0x3C00_0000;
const RESTART_FIQ: u32 = 0x3C00_0002;
const NOP: u32 = 0x3C00_0003;
const NEXT_INTERRUPT: u32 = 0xBC00_0003;
const DESCRIBE: u32 = 0x3200_0014;
const START: u32 = 0x3200_0015;
const RESET: u32 = 0x3200_0017;
const KICK: u32 = 0x3200_0019;

const FFA_ERROR: u32 = 0x8400_0060;
const FFA_SUCCESS: u32 = 0x8400_0061;
const FFA_VERSION: u32 = 0x8400_0063;
const FFA_FEATURES: u32 = 0x8400_0064;
const FFA_ID_GET: u32 = 0x8400_0069;
const FFA_RXTX_MAP: u32 = 0xC400_0066;
const FFA_MEM_SHARE: u32 = 0x8400_0073;
/// Trusty's own name in FF-A.
const TRUSTY: u16 = 0x8000;

const INTERRUPTED: i32 = -3;
const BUSY: i32 = -5;
const FIQ_INTERRUPTED: i32 = -12;
const CPU_IDLE: i32 = -13;
const NOP_INTERRUPTED: i32 = -14;
const NOP_DONE: i32 = -15;

/// The version gen speaks: memory by number (5).
const API: u32 = 5;

const RX_BUFFERS: usize = 8;

#[repr(C, align(4096))]
struct Page([u8; PAGE]);

/// Everything shared with the secure world.
#[repr(C, align(4096))]
struct Shared {
    /// For FF-A's own messages.
    tx: Page,
    rx: Page,
    /// Trusty's devices, as it describes them.
    devices: Page,
    rings: [[Page; RING_PAGES]; 2],
    incoming: [Page; RX_BUFFERS],
    outgoing: Page,
}

/// Room for a ring of 128 (Trusty has 32).
const RING_PAGES: usize = 3;

const ZERO: Page = Page([0; PAGE]);
static mut SHARED: Shared = Shared {
    tx: ZERO,
    rx: ZERO,
    devices: ZERO,
    rings: [const { [ZERO; RING_PAGES] }; 2],
    incoming: [ZERO; RX_BUFFERS],
    outgoing: ZERO,
};

fn smc(x: [u64; 4]) -> [u64; 4] {
    let (r0, r1, r2, r3): (u64, u64, u64, u64);
    // SAFETY: calls to Trusty and FF-A as named in this file; they reach
    // only the pages shared below. A callee may change x0 to x17.
    unsafe {
        asm!(
            "smc #0",
            inout("x0") x[0] => r0,
            inout("x1") x[1] => r1,
            inout("x2") x[2] => r2,
            inout("x3") x[3] => r3,
            inout("x4") 0u64 => _, inout("x5") 0u64 => _, inout("x6") 0u64 => _, inout("x7") 0u64 => _,
            out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _,
            out("x13") _, out("x14") _, out("x15") _, out("x16") _, out("x17") _,
        );
    }
    [r0, r1, r2, r3]
}

/// One entry into Trusty, with interrupts held back meanwhile as it asks.
fn enter(f: u32, args: [u32; 3]) -> i32 {
    let daif: u64;
    // SAFETY: saves the interrupt mask and masks IRQ and FIQ.
    unsafe { asm!("mrs {}, daif", "msr daifset, #3", out(reg) daif) };
    let mut r = smc([f as u64, args[0] as u64, args[1] as u64, args[2] as u64])[0] as i32;
    while r == FIQ_INTERRUPTED {
        r = smc([RESTART_FIQ as u64, 0, 0, 0])[0] as i32;
    }
    // SAFETY: restores the interrupt mask saved above.
    unsafe { asm!("msr daif, {}", in(reg) daif) };
    r
}

/// A standard call, to its end.
fn call(f: u32, args: [u32; 3]) -> Result<i32> {
    let end = counter() + 5 * frequency();
    let mut r = enter(f, args);
    let mut begun = r != BUSY;
    loop {
        match r {
            BUSY if !begun => {
                delay_us(1000);
                r = enter(f, args);
                begun = r != BUSY;
            }
            CPU_IDLE | BUSY => {
                delay_us(100);
                enter(NOP, [0; 3]);
                r = enter(RESTART_LAST, [0; 3]);
            }
            INTERRUPTED => r = enter(RESTART_LAST, [0; 3]),
            _ => return Ok(r),
        }
        if counter() > end {
            return Err(format!("trusty: call {f:#x} does not end ({r})"));
        }
    }
}

/// Let Trusty run until it has nothing to do.
fn run(args: [u32; 3]) -> Result<()> {
    let mut r = enter(NOP, args);
    for _ in 0..100_000 {
        match r {
            NOP_INTERRUPTED => r = enter(NOP, [0; 3]),
            NOP_DONE => return Ok(()),
            BUSY => {
                delay_us(100);
                r = enter(NOP, args);
            }
            _ => return Err(format!("trusty: running it says {r}")),
        }
    }
    Err(String::from("trusty: never idle"))
}

/// One core's visit to Trusty: let it run what belongs to this core. Runs
/// on any core, so no heap and no printing. Returns the last answer.
extern "C" fn visit(_: u64) -> u64 {
    let end = counter() + frequency() / 100;
    let mut r = enter(NOP, [0; 3]);
    while matches!(r, NOP_INTERRUPTED | BUSY) && counter() < end {
        r = enter(NOP, [0; 3]);
    }
    r as u64
}

/// The interrupts Trusty wants handed on, by kind: for each core, shared,
/// and doorbells to make a core call it.
fn interrupts() -> String {
    let list = |kind: u64| {
        let mut out = Vec::new();
        let mut next = 0;
        while out.len() < 32 {
            let irq = smc([NEXT_INTERRUPT as u64, next, kind, 0])[0] as i32;
            if irq < 0 {
                break;
            }
            out.push(irq);
            next = irq as u64 + 1;
        }
        out
    };
    format!("interrupts for each core {:?}, shared {:?}, doorbells {:?}", list(1), list(0), list(2))
}

fn dsb() {
    // SAFETY: a barrier only.
    unsafe { asm!("dsb sy", options(nostack)) };
}

fn read<T: Copy>(at: usize) -> T {
    // SAFETY: callers pass aligned places inside `SHARED`.
    unsafe { (at as *const T).read_volatile() }
}

fn write<T: Copy>(at: usize, v: T) {
    // SAFETY: as for `read`.
    unsafe { (at as *mut T).write_volatile(v) }
}

fn page(p: *const Page) -> usize {
    p as usize
}

macro_rules! shared {
    ($($field:tt)*) => {
        // SAFETY: only an address is taken.
        page(unsafe { &raw const SHARED.$($field)* } as *const Page)
    };
}

/// Trusty's version, and whether it is there at all. Changes nothing.
pub fn version() -> Result<String> {
    let api = smc([API_VERSION as u64, API as u64, 0, 0])[0] as i32;
    if api != API as i32 {
        return Err(format!("trusty: speaks version {api} of its calls, gen {API}"));
    }
    let len = smc([VERSION_TEXT as u64, u32::MAX as u64, 0, 0])[0] as i32;
    let text: String = (0..len.clamp(0, 256))
        .map(|i| smc([VERSION_TEXT as u64, i as u64, 0, 0])[0] as u8)
        .map(|b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' })
        .collect();
    let ffa = smc([FFA_VERSION as u64, 0x1_0000, 0, 0])[0];
    let share = smc([FFA_FEATURES as u64, FFA_MEM_SHARE as u64, 0, 0])[0] as u32;
    Ok(format!("trusty: {text}, calls {api}, FF-A {ffa:#x}, sharing {}, {}", if share == FFA_SUCCESS { "yes" } else { "no" }, interrupts()))
}

fn ffa(what: &str, x: [u64; 4]) -> Result<[u64; 4]> {
    let r = smc(x);
    if r[0] as u32 == FFA_SUCCESS {
        return Ok(r);
    }
    let error = if r[0] as u32 == FFA_ERROR { r[2] as i32 } else { r[0] as i32 };
    Err(format!("trusty: {what} failed ({error})"))
}

/// Which piece a message names: a number from FF-A.
type Id = u64;

struct Ring {
    at: usize,
    num: usize,
    /// Where the other side's part begins.
    used: usize,
    notify: u32,
    /// How many of its answers have been seen.
    seen: u16,
}

impl Ring {
    fn describe(&self, i: usize, id: Id, len: u32, flags: u16) {
        let d = self.at + 16 * i;
        write(d, id);
        write(d + 8, len);
        write(d + 12, flags);
        write(d + 14, 0u16);
    }

    /// Hand descriptor `i` over.
    fn offer(&self, i: usize) {
        let available = self.at + 16 * self.num;
        let index: u16 = read(available + 2);
        write(available + 4 + 2 * (index as usize % self.num), i as u16);
        dsb();
        write(available + 2, index.wrapping_add(1));
        dsb();
    }

    /// A descriptor that came back, and how many bytes are in it.
    fn back(&mut self) -> Option<(usize, usize)> {
        let index: u16 = read(self.used + 2);
        if index == self.seen {
            return None;
        }
        dsb();
        let e = self.used + 4 + 8 * (self.seen as usize % self.num);
        self.seen = self.seen.wrapping_add(1);
        Some((read::<u32>(e) as usize, read::<u32>(e + 4) as usize))
    }
}

pub struct Trusty {
    device: u32,
    rx: Ring,
    tx: Ring,
    online: bool,
    next: u32,
}

const CONTROL: u32 = 53;
const HEADER: usize = 16;

/// A message as it came.
struct Message {
    from: u32,
    to: u32,
    body: Vec<u8>,
}

fn word(b: &[u8], i: usize) -> u32 {
    b.get(4 * i..4 * i + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

impl Trusty {
    /// Set up the shared memory and Trusty's message device. Once only.
    pub fn open() -> Result<Trusty> {
        println!("{}", version()?);
        println!("trusty: {} more cores up", crate::smp::start_rest());
        let me = ffa("asking for gen's name", [FFA_ID_GET as u64, 0, 0, 0])?[2] as u16;
        ffa("giving it the message pages", [FFA_RXTX_MAP as u64, shared!(tx) as u64, shared!(rx) as u64, 1])?;
        let devices = shared!(devices);
        let table = share(me, devices, 1, true)?;
        let (low, high) = (table as u32, (table >> 32) as u32);
        let size = call(DESCRIBE, [low, high, PAGE as u32])?;
        if size <= 0 || size as usize > PAGE {
            return Err(format!("trusty: describing its devices says {size}"));
        }
        // A remoteproc resource table: version, count, two spare words,
        // then where each resource is.
        let (version, count): (u32, u32) = (read(devices), read(devices + 4));
        if version != 1 || count > 16 {
            return Err(format!("trusty: {count} devices in a table of version {version}"));
        }
        let mut found = None;
        for i in 0..count as usize {
            let at = read::<u32>(devices + 16 + 4 * i) as usize;
            if at % 4 != 0 || at + 32 + 40 + 40 > PAGE {
                return Err(format!("trusty: a device described at {at:#x}"));
            }
            let d = devices + at;
            let (kind, id): (u32, u32) = (read(d), read(d + 4));
            println!("trusty: device {i}: kind {kind}, id {id}");
            if kind == 3 && id == 13 && read::<u8>(d + 25) == 2 {
                found = Some(d + 4);
            }
        }
        let d = found.ok_or("trusty: no message device")?;
        // id, notify id, its features, ours, size of the configuration,
        // status, number of rings, two spare bytes; then the rings.
        let device: u32 = read(d + 4);
        let config = d + 24 + 2 * 20;
        let (most, name): (u32, [u8; 32]) = (read(config), read(config + 8));
        println!("trusty: messages of up to {most} bytes, device {:?}", String::from_utf8_lossy(&name).trim_end_matches('\0'));
        println!("trusty: reset says {}", call(RESET, [device, 0, 0])?);
        let mut rings = Vec::new();
        for (i, at) in [shared!(rings[0]), shared!(rings[1])].into_iter().enumerate() {
            let r = d + 24 + 20 * i;
            let (align, num, notify): (u32, u32, u32) = (read(r + 4), read(r + 8), read(r + 12));
            let (align, num) = (align as usize, num as usize);
            if !num.is_power_of_two() || !align.is_power_of_two() || align > PAGE || num < RX_BUFFERS {
                return Err(format!("trusty: a ring of {num} aligned to {align}"));
            }
            let used = (16 * num + 6 + 2 * num).next_multiple_of(align);
            let bytes = (used + 6 + 8 * num).next_multiple_of(PAGE);
            if bytes > RING_PAGES * PAGE {
                return Err(format!("trusty: a ring of {num} is too long"));
            }
            let id = share(me, at, bytes / PAGE, true)?;
            write(r, id as u32);
            write(r + 16, (id >> 32) as u32);
            rings.push(Ring { at, num, used: at + used, notify, seen: 0 });
        }
        let tx = rings.pop().ok_or("trusty: no ring")?;
        let rx = rings.pop().ok_or("trusty: no ring")?;
        for i in 0..RX_BUFFERS {
            rx.describe(i, share(me, incoming(i), 1, true)?, PAGE as u32, 2);
            rx.offer(i);
        }
        tx.describe(0, share(me, shared!(outgoing), 1, false)?, 0, 0);
        write(d + 12, 0u32); // no features
        write(d + 20, 7u8); // seen, driven, ready
        dsb();
        let r = call(START, [low, high, size as u32])?;
        if r != 0 {
            return Err(format!("trusty: starting the message device says {r}"));
        }
        let mut trusty = Trusty { device, rx, tx, online: false, next: 1024 };
        trusty.kick(false)?;
        let end = counter() + 5 * frequency();
        while !trusty.online {
            if let Some(m) = trusty.message(end)? {
                trusty.control(&m);
            }
        }
        println!("trusty: online");
        Ok(trusty)
    }

    fn kick(&self, tx: bool) -> Result<()> {
        run([KICK, self.device, if tx { self.tx.notify } else { self.rx.notify }])
    }

    /// The next message from Trusty; an error if none comes before `end`.
    fn message(&mut self, end: u64) -> Result<Option<Message>> {
        let Some((i, len)) = self.rx.back() else {
            if counter() > end {
                return Err(String::from("trusty: no answer"));
            }
            crate::smp::run_on_all(visit, 0);
            delay_us(200);
            return Ok(None);
        };
        if i >= RX_BUFFERS {
            return Err(format!("trusty: returned buffer {i}, which it was never given"));
        }
        // Copied first: Trusty could still change the page.
        let at = incoming(i);
        let bytes: Vec<u8> = (0..len.min(PAGE)).map(|k| read(at + k)).collect();
        self.rx.offer(i);
        self.kick(false)?;
        if bytes.len() < HEADER {
            return Ok(None);
        }
        let size = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
        if bytes.len() != HEADER + size {
            return Err(format!("trusty: a message of {} bytes says {size}", bytes.len()));
        }
        Ok(Some(Message { from: word(&bytes, 0), to: word(&bytes, 1), body: bytes[HEADER..].to_vec() }))
    }

    fn control(&mut self, m: &Message) {
        if m.to == CONTROL && word(&m.body, 0) == 1 {
            self.online = true;
        }
    }

    fn send(&mut self, from: u32, to: u32, body: &[u8]) -> Result<()> {
        if body.len() > PAGE - HEADER {
            return Err(String::from("trusty: too long a message"));
        }
        let at = shared!(outgoing);
        write(at, from);
        write(at + 4, to);
        write(at + 8, 0u32);
        write(at + 12, body.len() as u16);
        write(at + 14, 0u16);
        body.iter().enumerate().for_each(|(i, &b)| write(at + HEADER + i, b));
        write(self.tx.at + 8, (HEADER + body.len()) as u32);
        self.tx.offer(0);
        self.kick(true)?;
        // One buffer, so wait for it to come back.
        let end = counter() + frequency();
        while self.tx.back().is_none() {
            if counter() > end {
                return Err(String::from("trusty: does not take the message"));
            }
            crate::smp::run_on_all(visit, 0);
            delay_us(100);
        }
        Ok(())
    }

    /// Ask `service` one thing over a connection of its own.
    pub fn ask(&mut self, service: &str, question: &[u8]) -> Result<Vec<u8>> {
        let me = self.next;
        self.next += 1;
        let mut connect = Vec::from([3, 0, 0, 0, 0, 1, 0, 0]);
        connect.extend(service.as_bytes());
        connect.resize(8 + 256, 0);
        self.send(me, CONTROL, &connect)?;
        let end = counter() + 5 * frequency();
        let remote = loop {
            let Some(m) = self.message(end)? else { continue };
            // An answer about us: who, status, their address.
            if m.to == CONTROL && word(&m.body, 0) == 4 && word(&m.body, 2) == me {
                match word(&m.body, 3) {
                    0 => break word(&m.body, 4),
                    status => return Err(format!("trusty: {service} refuses ({})", status as i32)),
                }
            }
        };
        self.send(me, remote, question)?;
        let end = counter() + 10 * frequency();
        let answer = loop {
            let Some(m) = self.message(end)? else { continue };
            // Trusty leaves the sender at 0; `me` is this connection's own.
            if m.to == me {
                break m.body;
            }
            if m.to == CONTROL && word(&m.body, 0) == 5 && word(&m.body, 2) == me {
                return Err(format!("trusty: {service} hung up"));
            }
            println!("trusty: a message from {} to {} nobody waits for: {:02x?}", m.from, m.to, &m.body[..m.body.len().min(32)]);
        };
        let mut over = Vec::from([5, 0, 0, 0, 4, 0, 0, 0]);
        over.extend(remote.to_le_bytes());
        self.send(me, CONTROL, &over)?;
        Ok(answer)
    }
}

fn incoming(i: usize) -> usize {
    shared!(incoming) + i * PAGE
}

/// Share whole pages of `SHARED` with Trusty.
fn share(me: u16, at: usize, pages: usize, writable: bool) -> Result<Id> {
    let m = shared!(tx);
    for i in (0..80).step_by(8) {
        write(m + i, 0u64);
    }
    // The region: from whom, normal cached memory, one receiver.
    write(m, me);
    write(m + 2, 0x2Fu8);
    write(m + 28, 1u32);
    // The receiver, what it may do, and where the pages are listed.
    write(m + 32, TRUSTY);
    write(m + 34, if writable { 2u8 } else { 1u8 });
    write(m + 36, 48u32);
    // The list: pages in all, one range.
    write(m + 48, pages as u32);
    write(m + 52, 1u32);
    write(m + 64, at as u64);
    write(m + 72, pages as u32);
    dsb();
    let r = ffa("sharing memory", [FFA_MEM_SHARE as u64, 80, 80, 0])?;
    Ok((r[2] & 0xFFFF_FFFF) | r[3] << 32)
}
