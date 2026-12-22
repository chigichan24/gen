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
use core::sync::atomic::{AtomicBool, Ordering};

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
    session: Session<'static>,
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

    /// The host's debug bridge and the radio must not wait for a reply
    /// that takes many seconds.
    fn between(&self) {
        crate::debug_bridge::service();
        #[cfg(feature = "board-pixel8")]
        crate::zuma_wifi::idle();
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
const DIGEST: [u8; 32] = [
    0xec, 0x4c, 0x23, 0x15, 0x51, 0xa1, 0xa5, 0x54, 0x93, 0xb8, 0xd4, 0xdc, 0x16, 0x73, 0x96, 0x7c,
    0xfc, 0xc1, 0xc7, 0xdc, 0x42, 0xf9, 0x11, 0x93, 0xd1, 0x6f, 0x5e, 0xdb, 0x7d, 0x1b, 0x84, 0x15,
];
const HEADER: usize = 4096;
/// Where the model starts, after its header.
const DATA_AT: usize = 1 << 20;
const PIECE: usize = 64 << 20;
/// At the end of a partition that also holds something else.
#[cfg(feature = "board-pixel8")]
const AREA: u64 = 4 << 30;

/// Copy the model from the board's storage to the start of `ram`, if it is
/// there: on the Pixel 8 the last 4 GiB of userdata (an Android guest's
/// disk, if any, is at its start), on QEMU a disk of its own.
fn load(ram: &mut [u8]) -> Option<Result<(), String>> {
    #[cfg(feature = "board-pixel8")]
    let (mut disk, start) = {
        let disk = match crate::ufs::Partition::find("userdata") {
            Ok(d) => d,
            Err(e) => return Some(Err(e)),
        };
        let start = (disk.sectors() * SECTOR as u64).checked_sub(AREA)? >> 20 << 20;
        (disk, start / SECTOR as u64)
    };
    #[cfg(not(feature = "board-pixel8"))]
    let (mut disk, start) = (crate::blk::Disk::model()?, 0);

    let header = match disk.read(start, HEADER / SECTOR) {
        Ok(h) => h,
        Err(e) => return Some(Err(String::from(e))),
    };
    if &header[..8] != b"GENMODEL" {
        return None;
    }
    Some(copy(&mut disk, start, &header, ram))
}

fn copy(disk: &mut dyn Storage, start: u64, header: &[u8], ram: &mut [u8]) -> Result<(), String> {
    if Sha256::digest(header)[..] != DIGEST {
        return Err(String::from("the model on the disk is not the one this gen was built for"));
    }
    let size = u64::from_le_bytes(header[8..16].try_into().unwrap()) as usize;
    if size > ram.len() || size.div_ceil(PIECE) * 32 + 16 > HEADER {
        return Err(format!("a model of {} MB does not fit", size >> 20));
    }
    let ram = &mut ram[..size];
    let begin = crate::timer::ticks();
    let mut sector = start + (DATA_AT / SECTOR) as u64;
    for part in ram.chunks_mut(1 << 20) {
        let bytes = disk.read(sector, part.len().div_ceil(SECTOR))?;
        part.copy_from_slice(&bytes[..part.len()]);
        sector += (part.len().div_ceil(SECTOR)) as u64;
    }
    crate::println!("gen: model: {} MB read in {} s", size >> 20, seconds_since(begin));
    let begin = crate::timer::ticks();
    let good = AtomicBool::new(true);
    let ram = &*ram;
    gen_llm::pool::share(&Cores, size.div_ceil(PIECE), 1, |pieces| {
        for i in pieces {
            let piece = &ram[i * PIECE..size.min((i + 1) * PIECE)];
            if Sha256::digest(piece)[..] != header[16 + i * 32..48 + i * 32] {
                good.store(false, Ordering::Relaxed);
            }
        }
    });
    if !good.load(Ordering::Relaxed) {
        return Err(String::from("the weights on the disk are damaged: their SHA-256 is wrong"));
    }
    crate::println!("gen: model: the weights are the ones gen expects ({} s to check)", seconds_since(begin));
    Ok(())
}

/// The model on this device, ready to run; `None` if there is none.
///
/// # Safety
/// Nothing else uses high guest RAM, now or later: no guest was booted.
pub unsafe fn find(high_gibs: u64) -> Option<Result<Session<'static>, String>> {
    let size = (high_gibs * BLOCK_1G) as usize;
    if size == 0 {
        return None;
    }
    let start = GUEST_HIGH_START as *mut u8;
    // SAFETY: `mmu::init` mapped it, and the caller gives it to us.
    let ram: &'static mut [u8] = unsafe { core::slice::from_raw_parts_mut(start, size) };
    // QEMU can put a file straight into RAM (tools/qemu.py --local-model).
    let there = crate::board::CAN_EXIT && &ram[..4] == b"GGUF";
    if !there && let Err(e) = load(ram)? {
        return Some(Err(e));
    }
    Some(open(ram))
}

/// The model at the start of `ram`, working in what is left of it.
fn open(ram: &'static mut [u8]) -> Result<Session<'static>, String> {
    let end = Gguf::parse(ram)?.end.next_multiple_of(4096);
    if end > ram.len() {
        return Err(String::from("no memory is left beside the weights"));
    }
    let (weights, memory) = ram.split_at_mut(end);
    let cpu = cpu();
    crate::println!("gen: model: {} MB of weights, {} MB beside them, {cpu:?}, {} cores", end >> 20, memory.len() >> 20, Cores.cores());
    let file = Gguf::parse(weights)?;
    crate::println!("gen: model: {}", file.text("general.name").unwrap_or("unnamed"));
    Session::open(&file, memory, CONTEXT, cpu)
}

impl Local {
    pub fn new(session: Session<'static>, host: Option<Box<dyn ModelBackend>>) -> Local {
        Local { session, host }
    }

    /// Read the system prompt now, so the first request does not wait for it.
    pub fn warm(&mut self, functions: &str) {
        let start = crate::timer::ticks();
        match self.session.warm(&Cores, &sketch::system_prompt(functions)) {
            Ok(read) => crate::println!("gen: model: read its instructions ({read} tokens) in {} s", seconds_since(start)),
            Err(e) => crate::println!("gen: model: {e}"),
        }
    }

    fn reply(&mut self, system: &str, messages: &[Message], limit: usize, each: &mut dyn FnMut(&str) -> bool) -> Result<String, String> {
        let turns: Vec<(&str, String)> = messages.iter().map(|m| (m.role, shortened(&if m.role == "user" { sketch::told(&m.content) } else { m.content.clone() }))).collect();
        // The oldest turns go first when the conversation gets too long.
        let mut from = 0;
        let prompt = loop {
            let prompt = self.session.prompt(system, turns[from..].iter().map(|(r, t)| (*r, t.as_str())));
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
        let (text, stop, cost) = self.session.reply(&Cores, &prompt, limit, |text| {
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
        if system == anticipate::SYSTEM_PROMPT {
            return self.reply(system, messages, MAX_REPLY, &mut |_| true);
        }
        match &mut self.host {
            Some(host) => host.complete(system, messages),
            None => Err(String::from("the model on this device does not write Cells, and no other is connected")),
        }
    }

    fn dialect(&self) -> Dialect {
        Dialect::Sketch
    }

    fn screen(&mut self, system: &str, messages: &[Message], partial: &mut dyn FnMut(&str)) -> Result<String, String> {
        self.reply(system, messages, MAX_REPLY, &mut |text| {
            partial(text);
            !sketch::complete(text)
        })
    }
}
