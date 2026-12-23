//! The Pixel 8's audio processor (the AoC, "always-on compute"), as far as
//! gen needs it: the phone's microphones are wired to it and to nothing
//! else, so gen starts it with its own firmware and takes the sound from a
//! ring in shared memory. docs/voice.md describes the way there.
//!
//! The firmware is the phone owner's own file (`aoc.bin` in the vendor
//! partition): the host hands it over (`tools/aoc_file.py`) and it stays in
//! memory only. The phone's security chip (GSA) checks its signature and
//! locks it before it runs, and starts it only when asked through Trusty
//! (`trusty.rs`).
//!
//! What it can reach: gen fills the processor's memory unit from the map in
//! the firmware's signed header: its own 48 MiB and a few device blocks,
//! and none of gen's memory.
//!
//! What must not be done, from the reports of those who did it: read the
//! memory unit's registers by the older version's map, read the processor's
//! own registers, or read its image after the GSA has locked it. Each
//! resets the phone. A start that failed needs a restart of the phone. gen
//! sends no command about the speakers at all.
//!
//! Facts from linux-omamobile and linux-omarchy-mobile (the same chip in
//! the Pixel 8 Pro) and the phone's device tree; the code is gen's own.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use sha2::{Digest, Sha256};

use crate::aoc_proto::{self as proto, Command, Image, Memory, Service, Slower, HEADER, HZ};
use crate::println;
use crate::trusty::Trusty;
use crate::zuma::{counter, delay_us, frequency, wait_for};

type Result<T> = core::result::Result<T, String>;

/// The memory the bootloader keeps free for it.
const MEMORY: u64 = 0x9400_0000;
const MEMORY_SIZE: u32 = 0x300_0000;
/// This phone's board, by its device tree (shiba, "SB3").
const BOARD: u32 = 0x4_0302;
const BOARD_REVISION: u32 = 0x1_0000;

const CHIP_ID: usize = 0x1000_0000;
/// Ask for the block's power, and see that it is there.
const REQUEST: usize = 0x154B_0000;
const GRANTED: usize = REQUEST + 0x40;
/// Tags on its accesses, which nothing behind looks at.
const TAGS: usize = 0x1906_0000;
const GUARD: usize = 0x190C_0000;
const UNIT: usize = 0x1909_0000;
/// One for each of its cores that talks to gen, with 16 doorbells each.
const MAILBOXES: [usize; 3] = [0x1520_0000, 0x1522_0000, 0x1524_0000];

const GSA: usize = 0x1649_0000;
const GSA_GUARD: usize = 0x1647_0000;
const GSA_LOAD_AOC: u32 = 90;
const GSA_AOC: u32 = 91;
const GSA_AWAKE: u32 = 150;
const GSA_ASLEEP: u32 = 151;
/// The service in Trusty that asks the GSA about the AoC.
const GSA_SERVICE: &str = "com.android.trusty.gsa.hwmgr.aoc";
const GET_STATE: u32 = 0;
const RUN: u32 = 1;

// In the bootloader's reserved region, above what the storage driver and
// the S2MPU use (zuma_s2mpu.rs): device memory to gen, so the memory unit
// and the GSA see what is written without cache maintenance.
const LEVEL1: usize = 0xFA40_0000;
const LEVEL2: usize = LEVEL1 + 4 * proto::LEVEL1;
const LEVEL2_TABLES: usize = 8;
const SIGNATURE: usize = LEVEL2 + LEVEL2_TABLES * 4096;

fn r32(addr: usize) -> u32 {
    // SAFETY: registers named above or the bootloader's region, in the
    // device GiBs gen maps; aligned 32-bit accesses.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// The firmware file is not here, or not all of it.
    Empty,
    Loaded,
    /// Its memory unit is set.
    Mapped,
    /// The GSA has checked and locked the firmware.
    Checked,
    Running,
    /// Something failed that only a restart of the phone puts right.
    Broken,
}

struct Aoc {
    stage: Stage,
    /// The start of the file: its header and the first 64 KiB of the image.
    head: Vec<u8>,
    size: usize,
    sum: String,
    image: Option<Image>,
    trusty: Option<Trusty>,
    services: Vec<Service>,
    count: u8,
    listening: Option<Listening>,
    /// Doorbells heard.
    rung: u32,
}

/// What comes in while a microphone is on. The ring holds half a second,
/// and gen may be busy for longer: whenever it looks up, the sound moves
/// from the ring to here.
struct Listening {
    ring: Service,
    slower: Slower,
    heard: Vec<i16>,
    /// 48 kHz samples that nobody took in time.
    lost: u32,
    looked: u64,
    /// The longest time between two looks.
    longest: u64,
}

static mut AOC: Aoc = Aoc {
    stage: Stage::Empty,
    head: Vec::new(),
    size: 0,
    sum: String::new(),
    image: None,
    trusty: None,
    services: Vec::new(),
    count: 0,
    listening: None,
    rung: 0,
};

fn aoc() -> &'static mut Aoc {
    // SAFETY: only the main loop's core uses it, and no caller holds it
    // across a call that asks for it again.
    unsafe { &mut *(&raw mut AOC) }
}

// ------------------------------------------------------------ the file

const HEAD: usize = HEADER + 0x1_0000;

/// `aoc load BYTES`: the firmware file on its way into the AoC's memory.
pub struct Load {
    size: usize,
    got: usize,
    /// Bytes that do not fill a word yet.
    rest: Vec<u8>,
    sum: Sha256,
}

impl Load {
    pub fn new(bytes: u64) -> Option<Load> {
        let a = aoc();
        let room = (HEAD as u64..=HEADER as u64 + MEMORY_SIZE as u64).contains(&bytes);
        if !room || bytes % 8 != 0 || !matches!(a.stage, Stage::Empty | Stage::Loaded) {
            return None;
        }
        a.stage = Stage::Empty;
        a.head = Vec::with_capacity(HEAD);
        a.image = None;
        a.size = bytes as usize;
        Some(Load { size: bytes as usize, got: 0, rest: Vec::new(), sum: Sha256::new() })
    }
}

impl crate::adb_proto::Stream for Load {
    fn next(&mut self, _max: usize) -> Option<Vec<u8>> {
        if self.got == self.size { None } else { Some(Vec::new()) }
    }

    fn write(&mut self, data: &[u8]) {
        let a = aoc();
        // The GSA may lock the memory only after the whole file is there.
        if a.stage != Stage::Empty || self.got == self.size {
            return;
        }
        let data = &data[..data.len().min(self.size - self.got)];
        self.sum.update(data);
        let wanted = HEAD - a.head.len();
        a.head.extend_from_slice(&data[..data.len().min(wanted)]);
        // The header goes to the GSA by itself; the image to its place.
        let skip = HEADER.saturating_sub(self.got).min(data.len());
        let to = (self.got + skip).saturating_sub(HEADER) - self.rest.len();
        self.got += data.len();
        self.rest.extend_from_slice(&data[skip..]);
        let words = self.rest.len() / 8;
        if words > 0 {
            crate::mmu::with_device_view(MEMORY + to as u64, 8 * words, |p| {
                let p = p.cast_mut().cast::<u64>();
                for (i, c) in self.rest.chunks_exact(8).enumerate() {
                    let word = c.iter().rev().fold(0, |w, b| w << 8 | *b as u64);
                    // SAFETY: inside the AoC's memory, by the check in
                    // `new`; `to` is a multiple of 8.
                    unsafe { p.add(i).write_volatile(word) };
                }
            });
            self.rest.drain(..8 * words);
        }
        if self.got == self.size {
            dsb();
            a.sum = self.sum.finalize_reset().iter().map(|b| format!("{b:02x}")).collect();
            match check(&a.head, a.size) {
                Ok(image) => {
                    println!("aoc: firmware {}, {} bytes", image.version, a.size);
                    a.image = Some(image);
                    a.stage = Stage::Loaded;
                }
                Err(e) => println!("aoc: {e}"),
            }
        }
    }
}

/// Is it firmware gen can run and talk to?
fn check(head: &[u8], size: usize) -> Result<Image> {
    let image = proto::image(head)?;
    if image.load as u64 != MEMORY || image.shared as usize + HEADER < size || image.shared >= MEMORY_SIZE {
        return Err(format!("the image is for {:#x}, with {:#x} bytes of its own", image.load, image.shared));
    }
    let (at, len) = (HEADER + image.commands.0 as usize, image.commands.1 as usize);
    let known = head.get(at..at + len).ok_or("the image's table of commands is somewhere else")?;
    let mut all = proto::start(0, 0);
    all.push(proto::stop());
    match all.iter().find(|c| !c.known(known)) {
        Some(c) => Err(format!("this firmware does not have gen's command {}", c.id)),
        None => Ok(image),
    }
}

// ------------------------------------------------------------- the GSA

/// Ask the GSA through its mailbox.
fn gsa(command: u32, args: &[u32], ms: u64) -> Result<Vec<u32>> {
    const ANSWERED: u32 = 1;
    w32(GSA + 0x80, command);
    w32(GSA + 0x84, args.len() as u32);
    for (i, a) in args.iter().enumerate() {
        w32(GSA + 0x88 + 4 * i, *a);
    }
    w32(GSA + 0x24, ANSWERED); // forget an old answer
    w32(GSA + 0x28, r32(GSA + 0x28) & !ANSWERED); // and show the next
    dsb();
    w32(GSA + 0x40, 1);
    let done = wait_for(1000 * ms, || r32(GSA + 0x30) & ANSWERED != 0);
    w32(GSA + 0x28, r32(GSA + 0x28) | ANSWERED);
    if !done {
        return Err(format!("the GSA does not answer command {command}"));
    }
    let (said, error, count) = (r32(GSA + 0x80), r32(GSA + 0x84), r32(GSA + 0x88));
    let answer = (0..count.min(13) as usize).map(|i| r32(GSA + 0x8C + 4 * i)).collect();
    w32(GSA + 0x24, ANSWERED);
    if said != command | 1 << 31 || error != 0 {
        return Err(format!("the GSA answers command {command} with {said:#x}, error {error}"));
    }
    Ok(answer)
}

fn state_name(s: u32) -> String {
    match s {
        0 => "not loaded".to_string(),
        1 => "loaded".to_string(),
        2 => "running".to_string(),
        s => format!("in state {s}"),
    }
}

impl Aoc {
    /// Ask the GSA through Trusty, which is the only way it starts the AoC.
    fn through_trusty(&mut self, command: u32) -> Result<u32> {
        if self.trusty.is_none() {
            self.trusty = Some(Trusty::open()?);
        }
        let trusty = self.trusty.as_mut().ok_or("no Trusty")?;
        let question: Vec<u8> = [1u32, command].iter().flat_map(|w| w.to_le_bytes()).collect();
        let answer = trusty.ask(GSA_SERVICE, &question)?;
        let word = |i: usize| answer.get(4 * i..4 * i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        match (word(0), word(1), word(2)) {
            (Some(0x8000_0001), Some(0), Some(state)) => Ok(state),
            _ => Err(format!("trusty: the GSA's service answers {answer:02x?}")),
        }
    }

    // ------------------------------------------------- one step after another

    /// Power, and a memory unit that lets it reach what its firmware's
    /// signed header names.
    fn map(&mut self) -> Result<String> {
        let image = self.image.as_ref().filter(|_| self.stage == Stage::Loaded).ok_or("load the firmware first")?;
        for w in &image.windows {
            println!("aoc: {:#010x} is {:#x}, {:#x} bytes", w.from, w.to, w.size);
            // A signed header is still Google's word only: hold it to the
            // AoC's own memory, the reserved one behind it, and devices.
            let end = w.to + w.size as u64;
            let own = w.to >= MEMORY && end <= MEMORY + MEMORY_SIZE as u64;
            let shared = w.to >= 0x9700_0000 && end <= 0x9740_0000;
            if !(own || shared || end <= 0x4100_0000) {
                return Err(format!("the firmware wants {:#x}, which is neither its own nor a device", w.to));
            }
        }
        let (first, second) = proto::tables(&image.windows, LEVEL2 as u64)?;
        if second.len() > LEVEL2_TABLES {
            return Err(String::from("the firmware's map needs too many tables"));
        }
        let state = gsa(GSA_AOC, &[GET_STATE], 1000)?;
        if state.first() != Some(&0) {
            return Err(format!("the AoC is {} already; restart the phone", state_name(*state.first().unwrap_or(&99))));
        }
        w32(REQUEST, 1);
        if !wait_for(2_000_000, || r32(GRANTED) != 0) {
            return Err(String::from("the AoC's block gets no power"));
        }
        for i in 0..proto::LEVEL1 {
            w32(LEVEL1 + 4 * i, 0);
        }
        for (i, e) in &first {
            w32(LEVEL1 + 4 * i, *e);
        }
        for (t, table) in second.iter().enumerate() {
            table.iter().enumerate().for_each(|(i, e)| w32(LEVEL2 + 4096 * t + 4 * i, *e));
        }
        dsb();
        println!("aoc: tags");
        for stream in (0..=32).filter(|s| *s != 31) {
            w32(TAGS + 0x4000 + 4 * stream, 1 << 31);
            w32(TAGS + 0x4200 + 4 * stream, 1 << 31);
        }
        println!("aoc: memory unit, version {:#x}", r32(UNIT + 0x34));
        set_unit();
        // Only now the guard behind the unit, which refuses everything.
        println!("aoc: guard {:#x}", r32(GUARD));
        w32(GUARD, 0);
        dsb();
        self.stage = Stage::Mapped;
        Ok(format!("aoc: memory unit on (control {:#x}, status {:#x})", r32(UNIT), r32(UNIT + 8)))
    }

    /// The GSA checks the signature and locks the image.
    fn verify(&mut self) -> Result<String> {
        if self.stage != Stage::Mapped {
            return Err(String::from("`aoc map` first"));
        }
        for (i, c) in self.head[..HEADER].chunks_exact(4).enumerate() {
            w32(SIGNATURE + 4 * i, u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        }
        dsb();
        self.stage = Stage::Broken;
        gsa(GSA_AWAKE, &[], 1000)?;
        // The GSA's own guard, open while it reads.
        let guard = r32(GSA_GUARD);
        w32(GSA_GUARD, 0);
        dsb();
        let loaded = gsa(GSA_LOAD_AOC, &[SIGNATURE as u32, 0, MEMORY as u32, 0], 10_000);
        w32(GSA_GUARD, guard);
        dsb();
        let slept = gsa(GSA_ASLEEP, &[], 1000);
        loaded?;
        slept?;
        self.stage = Stage::Checked;
        Ok(format!("aoc: the GSA has checked the firmware (its guard was {guard:#x})"))
    }

    fn start(&mut self) -> Result<String> {
        if self.stage != Stage::Checked {
            return Err(String::from("`aoc verify` first"));
        }
        // Trusty first: if it does not talk, nothing is lost.
        let state = self.through_trusty(GET_STATE)?;
        println!("aoc: {} according to Trusty", state_name(state));
        let revision = r32(CHIP_ID + 0x10);
        let phone = proto::Phone {
            board: BOARD,
            board_revision: BOARD_REVISION,
            chip_product: r32(CHIP_ID) & 0xFFFF_F000,
            chip_revision: (revision >> 20 & 0xF) << 4 | revision >> 16 & 0xF,
            chip_type: (r32(CHIP_ID) | revision >> 20 & 0xF) & 0xFF,
            memory: MEMORY as u32,
            memory_size: MEMORY_SIZE,
            seed: counter() as u32,
        };
        self.shared(|m| {
            for (i, w) in proto::parameters(&phone).into_iter().enumerate() {
                m.write(4 * i as u32, w);
            }
            m.barrier();
        })?;
        self.stage = Stage::Broken;
        let begun = counter();
        let state = self.through_trusty(RUN)?;
        println!("aoc: {} after the start", state_name(state));
        let mut up = false;
        while !up && counter() - begun < 5 * frequency() {
            up = self.shared(|m| m.read(0) == proto::RUNNING)?;
            self.answer();
            delay_us(1000);
        }
        if !up {
            return Err(format!("the firmware does not come up (its first word is {:#x})", self.shared(|m| m.read(0))?));
        }
        let ms = (counter() - begun) * 1000 / frequency();
        let (version, services) = self.shared(|m| proto::services(m))??;
        self.services = services;
        self.stage = Stage::Running;
        Ok(format!("aoc: running after {ms} ms, version {version}, {} services", self.services.len()))
    }

    /// Every step that is left.
    fn up(&mut self) -> Result<String> {
        let mut said = Vec::new();
        loop {
            said.push(match self.stage {
                Stage::Empty => return Err(String::from("the firmware file is missing (tools/aoc_file.py)")),
                Stage::Loaded => self.map()?,
                Stage::Mapped => self.verify()?,
                Stage::Checked => self.start()?,
                Stage::Running => return Ok(said.join("\n")),
                Stage::Broken => return Err(String::from("an earlier start failed; restart the phone")),
            });
            if let Some(line) = said.last() {
                println!("{line}");
            }
        }
    }

    // ------------------------------------------------------ shared memory

    /// Run `f` on the memory shared with the AoC, which begins behind the
    /// locked image.
    fn shared<R>(&self, f: impl FnOnce(&mut View) -> R) -> Result<R> {
        let start = self.image.as_ref().filter(|_| !matches!(self.stage, Stage::Empty)).ok_or("no firmware")?.shared;
        let size = MEMORY_SIZE - start;
        Ok(crate::mmu::with_device_view(MEMORY + start as u64, size as usize, |p| f(&mut View { at: p.cast_mut().cast(), size })))
    }

    /// See to the doorbells the AoC has rung. gen looks at the memory
    /// itself, so they carry no news; but the AoC waits for them.
    fn answer(&mut self) {
        for m in MAILBOXES {
            let rung = r32(m + 0x4C);
            if rung != 0 {
                w32(m + 0x44, rung);
                self.rung = self.rung.wrapping_add(1);
            }
        }
    }

    fn ring(&self, bell: u32) {
        let (m, bit) = (MAILBOXES[(bell / 16) as usize % 3], 1 << (bell % 16));
        wait_for(2_000, || r32(m + 0x2C) & bit == 0);
        dsb();
        w32(m + 0x20, bit);
    }

    fn service(&self, name: &str) -> Result<Service> {
        self.services.iter().find(|s| s.name == name).cloned().ok_or_else(|| format!("the firmware has no {name}"))
    }

    fn command(&mut self, c: &Command) -> Result<Vec<u8>> {
        let s = self.service(proto::CONTROL)?;
        self.count = self.count.wrapping_add(1);
        let bytes = c.bytes(self.count);
        let sent = self.shared(|m| {
            while s.up.receive(m).is_some() {}
            s.down.send(m, &bytes)
        })?;
        if !sent {
            return Err(format!("the AoC does not take command {}", c.id));
        }
        self.ring(s.doorbell);
        let end = counter() + frequency();
        loop {
            self.answer();
            if let Some(answer) = self.shared(|m| s.up.receive(m))? {
                println!("aoc: command {}: {answer:02x?}", c.id);
                proto::done(c.id, &answer)?;
                return Ok(answer);
            }
            if counter() > end {
                return Err(format!("the AoC does not answer command {}", c.id));
            }
            delay_us(100);
        }
    }

    fn state(&self) -> String {
        let mut out = format!(
            "aoc: {:?}, power asked {} given {}, {}\n",
            self.stage,
            r32(REQUEST),
            r32(GRANTED),
            match gsa(GSA_AOC, &[GET_STATE], 1000) {
                Ok(s) => format!("{} according to the GSA", state_name(*s.first().unwrap_or(&99))),
                Err(e) => e,
            }
        );
        if self.stage != Stage::Empty {
            out.push_str(&format!("firmware {} {}\n", self.size, self.sum));
        }
        if self.stage == Stage::Running {
            out.push_str(&format!("microphone {}, doorbells {}\n", if self.listening.is_some() { "on" } else { "off" }, self.rung));
        }
        out
    }

    fn list(&self) -> Result<String> {
        self.shared(|m| {
            let line = |s: &Service| {
                let kind = if s.ring { "ring" } else { "queue" };
                format!("{} ({kind}, bell {})\n  up   {}\n  down {}\n", s.name, s.doorbell, s.up.state(m), s.down.state(m))
            };
            self.services.iter().map(line).collect()
        })
    }
}

/// The memory unit: gen's table, for each stream the AoC's accesses carry.
fn set_unit() {
    const STREAMS: [u32; 29] = [
        0x02, 0x03, 0x04, 0x05, 0x06, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28,
        0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38,
    ];
    const STREAM: u32 = 0x10B;
    w32(UNIT + 0x8404, (LEVEL1 >> 12) as u32);
    // Tables read uncached, permissions checked, the highest priority.
    let how = r32(UNIT + 0x8408) & !(0xF << 16 | 0xF << 7);
    w32(UNIT + 0x8408, how | 2 << 16 | 1 << 2 | 1 << 11 | 15 << 7);
    w32(UNIT + 0x2FFC, 0);
    r32(UNIT + 0x2FFC);
    w32(UNIT + 0x2000, STREAM);
    for (i, s) in STREAMS.iter().enumerate() {
        let at = UNIT + 0x2000 + 0x10 * (i + 1);
        w32(at, STREAM | if i == 0 { 1 << 24 } else { 0 });
        w32(at + 4, 0x301);
        w32(at + 8, *s);
        w32(at + 12, 0x3F);
    }
    w32(UNIT + 0x8000, r32(UNIT + 0x8000) | 1);
    w32(UNIT + 0x8010, 1);
    dsb();
}

struct View {
    at: *mut u32,
    size: u32,
}

impl Memory for View {
    fn size(&self) -> u32 {
        self.size
    }

    fn read(&self, at: u32) -> u32 {
        if at % 4 != 0 || at >= self.size {
            return 0;
        }
        // SAFETY: inside the view, aligned.
        unsafe { self.at.add(at as usize / 4).read_volatile() }
    }

    fn write(&mut self, at: u32, value: u32) {
        if at % 4 == 0 && at < self.size {
            // SAFETY: as for `read`.
            unsafe { self.at.add(at as usize / 4).write_volatile(value) }
        }
    }

    fn barrier(&self) {
        dsb();
    }
}

// ------------------------------------------------------ the microphones

/// The one at the bottom, next to the mouth.
const BOTTOM: u8 = 0;
/// What Android asks for when it listens for speech, in dB.
const GAIN: i32 = 22;

/// Can gen listen?
pub fn ready() -> bool {
    aoc().stage == Stage::Running
}

/// The most sound gen keeps when nobody takes it: 10 s.
const KEPT: usize = 160_000;
/// The most one read brings: half a second.
const PIECE: usize = 8000;
/// The least: 20 ms.
const LEAST: usize = 320;

impl Aoc {
    /// Take what the ring has.
    fn look(&mut self) -> Result<()> {
        self.answer();
        let Some(mut l) = self.listening.take() else { return Ok(()) };
        let taken = self.shared(|m| l.ring.up.take(m, HZ as usize / 2));
        let now = counter();
        l.longest = l.longest.max(now - l.looked);
        l.looked = now;
        if let Ok((sound, lost)) = &taken {
            l.lost = l.lost.saturating_add(*lost);
            let new = l.slower.push(sound);
            if l.heard.len() + new.len() <= KEPT {
                l.heard.extend(new);
            } else {
                l.lost = l.lost.saturating_add(sound.len() as u32);
            }
        }
        self.listening = Some(l);
        taken.map(|_| ())
    }
}

/// A microphone that is on. Dropping it turns it off.
pub struct Microphone(());

impl Microphone {
    pub fn on(which: u8, gain: i32) -> Result<Microphone> {
        let a = aoc();
        if a.stage != Stage::Running {
            return Err(String::from("the audio processor is not running"));
        }
        if a.listening.is_some() {
            return Err(String::from("the microphone is on already"));
        }
        let ring = a.service(proto::SOUND)?;
        if !ring.ring || ring.up.size == 0 {
            return Err(String::from("the firmware's sound is not a ring"));
        }
        // From here on it may be on, whatever comes back.
        let microphone = Microphone(());
        for c in proto::start(which, gain) {
            a.command(&c)?;
        }
        a.shared(|m| ring.up.empty(m))?;
        a.listening = Some(Listening { ring, slower: Slower::new(), heard: Vec::new(), lost: 0, looked: counter(), longest: 0 });
        Ok(microphone)
    }

    /// The sound since the last read, 16 kHz: at least 20 ms, at most half
    /// a second.
    pub fn read(&mut self) -> Result<Vec<i16>> {
        let a = aoc();
        let end = counter() + 2 * frequency();
        loop {
            a.look()?;
            let heard = &mut a.listening.as_mut().ok_or("the microphone is off")?.heard;
            if heard.len() >= LEAST {
                return Ok(heard.drain(..heard.len().min(PIECE)).collect());
            }
            if counter() > end {
                return Err(String::from("no sound comes from the microphone"));
            }
            delay_us(2000);
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        let a = aoc();
        let how = a.listening.take().map_or(String::new(), |l| {
            let ms = |n: u64| n * 1000 / frequency();
            format!(", {} ms of sound lost, {} ms at most between two looks", l.lost / (HZ / 1000), ms(l.longest))
        });
        match a.command(&proto::stop()) {
            Ok(_) => println!("aoc: microphone off{how}"),
            Err(e) => println!("aoc: could not turn the microphone off: {e}"),
        }
    }
}

/// Called whenever gen is idle, and between the steps of long work.
pub fn idle() {
    let a = aoc();
    if a.stage == Stage::Running {
        let _ = a.look();
    }
}

/// `aoc record MS [MIC [GAIN]]`: sound for the host to look at.
pub fn record(args: &[&str]) -> Result<Vec<u8>> {
    let number = |i: usize, or: i32| args.get(i).map_or(Some(or), |a| a.parse::<i32>().ok()).ok_or("numbers, please");
    let ms = number(0, 1000)?.clamp(20, 10_000) as usize;
    let mut m = Microphone::on(number(1, BOTTOM as i32)?.clamp(0, 3) as u8, number(2, GAIN)?)?;
    let mut out = Vec::with_capacity(ms * 32 + 1000);
    while out.len() < ms * 32 {
        out.extend(m.read()?.into_iter().flat_map(i16::to_le_bytes));
    }
    Ok(out)
}

/// For `mic.rs`: the microphone gen listens with.
pub fn listen() -> Result<Microphone> {
    Microphone::on(BOTTOM, GAIN)
}

/// `aoc state|trusty|map|verify|start|up|services`.
pub fn command(args: &[&str]) -> String {
    let a = aoc();
    let result = match args {
        ["state"] => Ok(a.state()),
        ["trusty"] => crate::trusty::version(),
        ["trusty", "gsa"] => a.through_trusty(GET_STATE).map(|s| format!("aoc: {} according to Trusty", state_name(s))),
        ["map"] => a.map(),
        ["verify"] => a.verify(),
        ["start"] => a.start(),
        ["up"] => a.up(),
        ["services"] => a.list(),
        _ => return String::from("aoc load BYTES | state | trusty [gsa] | map | verify | start | up | services | record MS [MIC [GAIN]]"),
    };
    let text = result.unwrap_or_else(|e| format!("aoc: {e}"));
    if args != ["services"] {
        println!("{text}");
    }
    text
}
