//! The model on the device: gen's own cores run it (the `gen-llm` crate,
//! docs/llm.md), and nothing the user says leaves the phone for it.
//!
//! Its weights take 2.6 GB, so they live in the RAM that otherwise goes to
//! a guest (`isolation::GUEST_HIGH_START`): gen runs either an Android
//! guest or its own model for now, not both. The rest of that RAM holds
//! the model's tables and cache.
//!
//! It writes screens as sketches (sketch.rs), proposes Intents, and calls
//! Functions. It is not asked to write Cells or proofs, which are beyond a
//! model of this size: those go to the host's model when one is connected,
//! and otherwise a missing Function has to come from a registry.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gen_llm::quant::Cpu;
use gen_llm::{Gguf, Pool, Session};
use sha2::{Digest, Sha256};

use crate::isolation::{BLOCK_1G, GUEST_HIGH_START};
use crate::model::{Dialect, Message, ModelBackend};
use crate::overlay::{Storage, SECTOR};
use crate::{anticipate, sketch, smp};

/// Tokens the model keeps in mind: the system prompt, the conversation and
/// its reply.
const CONTEXT: usize = 4096;
const MAX_REPLY: usize = 500;
/// The most one message may take; a web page is cut to this.
const MAX_MESSAGE_CHARS: usize = 4000;

pub struct Local {
    stage: Stage,
    /// Held while the model gets ready.
    #[cfg(feature = "board-pixel8")]
    fast: Option<crate::zuma::Fast>,
    /// For what this model is not asked to do.
    host: Option<Box<dyn ModelBackend>>,
}

/// gen's cores: this one and the workers.
struct Cores;

impl Pool for Cores {
    fn cores(&self) -> usize {
        1 + smp::up()
    }

    fn run(&self, job: &(dyn Fn(usize) + Sync)) {
        smp::run_everywhere(job)
    }

    /// The host's debug bridge and the radio must not wait for a reply that
    /// takes many seconds: they get a look every few milliseconds.
    fn between(&self) {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let now = smp::counter();
        if now.wrapping_sub(LAST.load(Ordering::Relaxed)) < smp::frequency() / 200 {
            return;
        }
        crate::debug_bridge::service();
        #[cfg(feature = "board-pixel8")]
        crate::zuma_wifi::idle();
        #[cfg(feature = "board-pixel8")]
        crate::zuma_aoc::idle();
        LAST.store(smp::counter(), Ordering::Relaxed);
    }
}

/// What this core can do, from its ID registers.
fn cpu() -> Cpu {
    let (isar0, isar1): (u64, u64);
    // SAFETY: reading ID registers has no side effects.
    unsafe { asm!("mrs {}, id_aa64isar0_el1", "mrs {}, id_aa64isar1_el1", out(reg) isar0, out(reg) isar1) };
    Cpu { dotprod: (isar0 >> 44) & 0xf != 0, i8mm: (isar1 >> 52) & 0xf != 0 }
}

/// The SHA-256 of the header `tools/model_image.py` writes before the model,
/// which holds the SHA-256 of every part of it: gen runs these weights and
/// no others from a disk.
const DIGESTS: [[u8; 32]; 2] = [
    // The model with its ears (tools/ears.py).
    [
        0x04, 0xc3, 0xfe, 0x57, 0xd3, 0x22, 0x77, 0x4b, 0x91, 0x00, 0xb4, 0xf3, 0x68, 0x1c, 0x8a, 0x7b,
        0x4d, 0xb9, 0xb3, 0x94, 0x03, 0x36, 0x8e, 0x5a, 0xf2, 0x90, 0x38, 0x87, 0x22, 0x4e, 0x3e, 0x80,
    ],
    // The model alone, which takes no speech.
    [
        0xec, 0x4c, 0x23, 0x15, 0x51, 0xa1, 0xa5, 0x54, 0x93, 0xb8, 0xd4, 0xdc, 0x16, 0x73, 0x96, 0x7c,
        0xfc, 0xc1, 0xc7, 0xdc, 0x42, 0xf9, 0x11, 0x93, 0xd1, 0x6f, 0x5e, 0xdb, 0x7d, 0x1b, 0x84, 0x15,
    ],
];
const HEADER: usize = 4096;
/// Where the model starts, after its header.
const DATA_AT: usize = 1 << 20;
const PIECE: usize = 64 << 20;
/// Tokens of the system prompt to read between two looks at the shell.
const WARM_STEP: usize = 32;
/// At the end of a partition that also holds something else.
#[cfg(feature = "board-pixel8")]
const AREA: u64 = 4 << 30;

/// How far the model is. Reading, checking and warming up take many
/// seconds, so they happen in short steps while the shell is idle: the
/// screen, touch and the debug bridge work from the start. (USB hosts give
/// up on a device that does not answer.)
enum Stage {
    /// `gen.model=later`: until `adb shell model load`.
    Later(&'static mut [u8]),
    /// Look whether the storage has the model.
    Look(&'static mut [u8]),
    Read { source: Source, ram: &'static mut [u8], at: usize, since: u64 },
    Check { source: Source, ram: &'static mut [u8], piece: usize, since: u64 },
    Warm { session: Session<'static>, system: String, since: u64 },
    Ready(Session<'static>),
    /// This device has no model gen can use.
    Without,
}

/// The model on the board's storage.
struct Source {
    disk: Box<dyn Storage>,
    /// The first sector of the model's area.
    start: u64,
    header: Vec<u8>,
    size: usize,
}

/// Set by `adb shell model load`.
static WANTED: AtomicBool = AtomicBool::new(false);
/// The storage is in use for the model (the Wi-Fi chip's confinement would
/// shut it out).
static READING: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "board-pixel8")]
pub fn reading() -> bool {
    READING.load(Ordering::Relaxed)
}

/// `adb shell model load`.
pub fn want() {
    WANTED.store(true, Ordering::Relaxed);
}

impl Source {
    /// The model's area: on the Pixel 8 the last 4 GiB of userdata (an
    /// Android guest's disk, if any, is at its start), on QEMU a disk of its
    /// own. `None` if no model is there.
    fn find(room: usize) -> Result<Option<Source>, String> {
        #[cfg(feature = "board-pixel8")]
        let (mut disk, start) = {
            let disk = crate::ufs::Partition::find("userdata")?;
            let Some(start) = (disk.sectors() * SECTOR as u64).checked_sub(AREA) else { return Ok(None) };
            (disk, (start >> 20 << 20) / SECTOR as u64)
        };
        #[cfg(not(feature = "board-pixel8"))]
        let (mut disk, start) = match crate::blk::Disk::model() {
            Some(disk) => (disk, 0),
            None => return Ok(None),
        };
        let header = disk.read(start, HEADER / SECTOR)?;
        if &header[..8] != b"GENMODEL" {
            return Ok(None);
        }
        if !DIGESTS.iter().any(|known| Sha256::digest(&header)[..] == known[..]) {
            return Err(String::from("the model on the disk is not the one this gen was built for"));
        }
        let size = u64::from_le_bytes(header[8..16].try_into().unwrap()) as usize;
        if size > room || size.div_ceil(PIECE) * 32 + 16 > HEADER {
            return Err(format!("a model of {} MB does not fit", size >> 20));
        }
        Ok(Some(Source { disk: Box::new(disk), start, header, size }))
    }

    /// Read a few MB of the file from `at` on; returns where it got to.
    fn read(&mut self, ram: &mut [u8], at: usize) -> Result<usize, String> {
        let end = self.size.min(at + (4 << 20));
        for from in (at..end).step_by(1 << 20) {
            let part = &mut ram[from..end.min(from + (1 << 20))];
            let bytes = self.disk.read(self.start + ((DATA_AT + from) / SECTOR) as u64, part.len().div_ceil(SECTOR))?;
            part.copy_from_slice(&bytes[..part.len()]);
        }
        Ok(end)
    }

    /// Check a piece per core, from `first` on; returns the next one.
    fn check(&self, ram: &[u8], first: usize) -> Result<usize, String> {
        let end = self.size.div_ceil(PIECE).min(first + Cores.cores());
        let good = AtomicBool::new(true);
        let (header, size) = (&self.header[..], self.size);
        gen_llm::pool::share(&Cores, end - first, 1, |pieces| {
            for i in pieces.map(|i| first + i) {
                let piece = &ram[i * PIECE..size.min((i + 1) * PIECE)];
                if Sha256::digest(piece)[..] != header[16 + i * 32..48 + i * 32] {
                    good.store(false, Ordering::Relaxed);
                }
            }
        });
        if good.load(Ordering::Relaxed) { Ok(end) } else { Err(String::from("the weights on the disk are damaged: their SHA-256 is wrong")) }
    }
}

impl Stage {
    /// A short piece of the work that is left.
    fn step(self) -> Result<Stage, String> {
        Ok(match self {
            Stage::Later(ram) if WANTED.load(Ordering::Relaxed) => Stage::Look(ram),
            Stage::Look(ram) => {
                // QEMU can put a file straight into RAM (tools/qemu.py --local-model).
                if crate::board::CAN_EXIT && &ram[..4] == b"GGUF" {
                    return Stage::open(ram);
                }
                crate::println!("gen: model: looking for one on the storage");
                match Source::find(ram.len())? {
                    Some(source) => Stage::Read { source, ram, at: 0, since: crate::timer::ticks() },
                    None => {
                        crate::println!("gen: model: none on this device");
                        Stage::Without
                    }
                }
            }
            Stage::Read { mut source, ram, at, since } => {
                let at = source.read(ram, at)?;
                if at < source.size {
                    return Ok(Stage::Read { source, ram, at, since });
                }
                crate::println!("gen: model: {} MB read in {} s", at >> 20, seconds_since(since));
                Stage::Check { source, ram, piece: 0, since: crate::timer::ticks() }
            }
            Stage::Check { source, ram, piece, since } => {
                let piece = source.check(ram, piece)?;
                if piece * PIECE < source.size {
                    return Ok(Stage::Check { source, ram, piece, since });
                }
                crate::println!("gen: model: the weights are the ones gen expects ({} s to check)", seconds_since(since));
                Stage::open(ram)?
            }
            Stage::Warm { mut session, system, since } => {
                if session.warm_some(&Cores, &system, WARM_STEP)? {
                    return Ok(Stage::Warm { session, system, since });
                }
                if session.has_ears() {
                    session.listen(&Cores)?;
                }
                crate::println!("gen: model: ready; read its instructions in {} s ({} MB of heap in use)", seconds_since(since), crate::heap::used() >> 20);
                Stage::Ready(session)
            }
            other => other,
        })
    }

    fn open(ram: &'static mut [u8]) -> Result<Stage, String> {
        let session = open(ram)?;
        let system = sketch::system_prompt(&crate::generator::function_list());
        Ok(Stage::Warm { session, system, since: crate::timer::ticks() })
    }

    /// Is there something to do now?
    fn busy(&self) -> bool {
        match self {
            Stage::Later(_) => WANTED.load(Ordering::Relaxed),
            Stage::Ready(_) | Stage::Without => false,
            _ => true,
        }
    }
}

/// The model at the start of `ram`, working in what is left of it.
fn open(ram: &'static mut [u8]) -> Result<Session<'static>, String> {
    let end = Gguf::parse(ram)?.end.next_multiple_of(4096);
    if end > ram.len() {
        return Err(String::from("no memory is left beside the weights"));
    }
    // The ears are a file of their own right behind it (tools/ears.py).
    let ears_end = match Gguf::parse(&ram[end..]) {
        Ok(ears) => (end + ears.end).next_multiple_of(4096),
        Err(_) => end,
    };
    if ears_end > ram.len() {
        return Err(String::from("no memory is left beside the weights"));
    }
    let (weights, memory) = ram.split_at_mut(ears_end);
    let weights: &'static [u8] = weights;
    let (weights, ears) = weights.split_at(end);
    let cpu = cpu();
    crate::println!("gen: model: {} MB of weights, {} MB beside them, {cpu:?}, {} cores", end >> 20, memory.len() >> 20, Cores.cores());
    let file = Gguf::parse(weights)?;
    crate::println!("gen: model: {}", file.text("general.name").unwrap_or("unnamed"));
    let mut session = Session::open(&file, memory, CONTEXT, cpu)?;
    if ears.is_empty() {
        crate::println!("gen: model: it has no ears; gen takes no speech");
    } else {
        session.open_ears(&Gguf::parse(ears)?)?;
        crate::println!("gen: model: and {} MB of ears", ears.len() >> 20);
    }
    Ok(session)
}

impl Local {
    /// The model on this device, if it can have one; it is not loaded yet.
    ///
    /// # Safety
    /// Nothing else uses high guest RAM, now or later: no guest was booted.
    pub unsafe fn find(high_gibs: u64, host: &mut Option<Box<dyn ModelBackend>>) -> Option<Local> {
        let size = (high_gibs * BLOCK_1G) as usize;
        if size == 0 {
            return None;
        }
        let start = GUEST_HIGH_START as *mut u8;
        // SAFETY: `mmu::init` mapped it, and the caller gives it to us.
        let ram: &'static mut [u8] = unsafe { core::slice::from_raw_parts_mut(start, size) };
        #[cfg(not(feature = "board-pixel8"))]
        if &ram[..4] != b"GGUF" && !crate::blk::Disk::has_model() {
            return None;
        }
        let later = crate::guest::args().get("model") == Some("later");
        Some(Local { stage: if later { Stage::Later(ram) } else { Stage::Look(ram) }, host: host.take(),
            #[cfg(feature = "board-pixel8")]
            fast: None,
        })
    }

    fn step(&mut self) {
        #[cfg(feature = "board-pixel8")]
        if self.fast.is_none() && self.stage.busy() {
            self.fast = crate::zuma::Fast::start();
        }
        self.stage = core::mem::replace(&mut self.stage, Stage::Without).step().unwrap_or_else(|e| {
            crate::println!("gen: model: cannot use the one on this device: {e}");
            Stage::Without
        });
        READING.store(matches!(self.stage, Stage::Read { .. }), Ordering::Relaxed);
        #[cfg(feature = "board-pixel8")]
        if !self.stage.busy() {
            self.fast = None;
        }
    }

    /// The model, once it is loaded; `None` if there is none.
    fn session(&mut self) -> Option<&mut Session<'static>> {
        // What is left of the warm-up is part of the request.
        while self.stage.busy() && !matches!(self.stage, Stage::Warm { .. }) {
            self.step();
            Cores.between();
        }
        match &mut self.stage {
            Stage::Warm { session, .. } | Stage::Ready(session) => Some(session),
            _ => None,
        }
    }

    fn reply(&mut self, system: &str, messages: &[Message], limit: usize, each: &mut dyn FnMut(&str) -> bool) -> Result<String, String> {
        let turns: Vec<(&str, String)> = messages.iter().map(|m| (m.role, shortened(&if m.role == "user" { sketch::told(&m.content) } else { m.content.clone() }))).collect();
        #[cfg(feature = "board-pixel8")]
        let _fast = if self.fast.is_none() { crate::zuma::Fast::start() } else { None };
        let session = self.session().ok_or("no model on this device")?;
        // The oldest turns go first when the conversation gets too long.
        let mut from = 0;
        let prompt = loop {
            let prompt = session.prompt(system, turns[from..].iter().map(|(r, t)| (*r, t.as_str())));
            if prompt.len() + limit <= CONTEXT {
                break prompt;
            }
            from += 2;
            if from >= turns.len() {
                return Err(String::from("the request is too long for the model on this device"));
            }
        };
        let start = crate::timer::ticks();
        let mut first = None;
        let (text, stop, cost) = session.reply(&Cores, &prompt, limit, |text| {
            first.get_or_insert_with(|| seconds_since(start));
            each(text)
        })?;
        crate::println!(
            "gen: model: {} tokens read ({} known), first word after {} s; {} written, {} s in all ({stop:?})",
            cost.read, cost.reused, first.unwrap_or_default(), cost.written, seconds_since(start)
        );
        Ok(text)
    }
}

fn seconds_since(ticks: u64) -> String {
    let t = (crate::timer::ticks() - ticks) * 10 / crate::timer::TICK_HZ;
    format!("{}.{}", t / 10, t % 10)
}

/// `text`, without its middle if it is very long.
fn shortened(text: &str) -> String {
    let count = text.chars().count();
    if count <= MAX_MESSAGE_CHARS {
        return text.to_string();
    }
    let part = MAX_MESSAGE_CHARS / 2;
    let head: String = text.chars().take(part).collect();
    let tail: String = text.chars().skip(count - part).collect();
    format!("{head} [...] {tail}")
}

impl ModelBackend for Local {
    fn complete(&mut self, system: &str, messages: &[Message]) -> Result<String, String> {
        if system == anticipate::SYSTEM_PROMPT && self.session().is_some() {
            return self.reply(system, messages, MAX_REPLY, &mut |_| true);
        }
        match &mut self.host {
            Some(host) => host.complete(system, messages),
            None => Err(String::from("the model on this device does not write Cells, and no other is connected")),
        }
    }

    fn dialect(&mut self) -> Dialect {
        if self.session().is_some() { Dialect::Sketch } else { Dialect::A2ui }
    }

    fn screen(&mut self, system: &str, messages: &[Message], partial: &mut dyn FnMut(&str)) -> Result<String, String> {
        if self.session().is_none() {
            return self.complete(system, messages);
        }
        self.reply(system, messages, MAX_REPLY, &mut |text| {
            partial(text);
            !sketch::complete(text)
        })
    }

    /// With a model on the device the user's voice stays on it: the host's
    /// is asked only when there is none.
    fn can_hear(&mut self) -> bool {
        match &self.stage {
            Stage::Ready(session) => session.has_ears(),
            Stage::Without => self.host.as_mut().is_some_and(|h| h.can_hear()),
            _ => false,
        }
    }

    fn listen(&mut self) -> Result<(), String> {
        let Stage::Ready(session) = &mut self.stage else {
            return self.host.as_mut().ok_or("no model on this device")?.listen();
        };
        #[cfg(feature = "board-pixel8")]
        {
            self.fast = crate::zuma::Fast::start();
        }
        session.listen(&Cores)
    }

    fn hear(&mut self, samples: &[i16]) -> Result<bool, String> {
        match &mut self.stage {
            Stage::Ready(session) => session.hear(&Cores, samples),
            _ => self.host.as_mut().ok_or("no model on this device")?.hear(samples),
        }
    }

    fn heard(&mut self, partial: &mut dyn FnMut(&str)) -> Result<String, String> {
        let Stage::Ready(session) = &mut self.stage else {
            return self.host.as_mut().ok_or("no model on this device")?.heard(partial);
        };
        let start = crate::timer::ticks();
        let text = session.heard(&Cores, partial);
        crate::println!("gen: model: wrote down the speech in {} s after its end", seconds_since(start));
        text
    }

    fn idle(&mut self) -> bool {
        // For about 200 ms: a tap waits no longer than that.
        let since = crate::timer::ticks();
        while self.stage.busy() && crate::timer::ticks() < since + 2 {
            self.step();
        }
        // After an utterance, also one the user broke off.
        #[cfg(feature = "board-pixel8")]
        if !self.stage.busy() {
            self.fast = None;
        }
        self.stage.busy()
    }
}
