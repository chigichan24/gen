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

use gen_llm::quant::Cpu;
use gen_llm::{Gguf, Pool, Session};

use crate::isolation::{BLOCK_1G, GUEST_HIGH_START};
use crate::model::{Dialect, Message, ModelBackend};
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

/// The model that is in high RAM, ready to run; `None` if there is none.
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
    if &ram[..4] != b"GGUF" {
        return None;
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
        let turns: Vec<(&str, String)> = messages.iter().map(|m| (m.role, shortened(&m.content))).collect();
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
