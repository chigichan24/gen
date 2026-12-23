//! The microphone: sound from a *sound source* over its own line link, with
//! the `gen-mic/1` protocol (docs/voice.md): on QEMU the console on a
//! three-port bus (`tools/qemu.py --mic`), on the Pixel 8 the debug
//! bridge's `localabstract:gen-mic` stream. The sources are the gen-mic
//! package's (github.com/gen-mobile/gen-mic). Once the Pixel 8's audio
//! processor runs (`zuma_aoc.rs`), its own microphone takes their place.
//!
//!   gen:    {"type": "hello", "protocol": "gen-mic/1"}
//!   source: {"type": "hello", "protocol": "gen-mic/1", "source": name}
//!   gen:    {"type": "start", "rate": 16000}
//!   source: {"type": "started"}
//!   gen:    {"type": "read"}
//!   source: {"type": "sound", "format": "s16le", "data": base64, "over": false}
//!   gen:    {"type": "stop"}
//!   source: {"type": "stopped"}
//!   source: {"type": "error", "error": text}
//!
//! Every line carries the request's `id`. The microphone is on only between
//! `start` and `stop`, which is as long as an `Open` lives, and only
//! `voice.rs` opens it, after the user tapped gen's own button. It is not a
//! Function: neither the model nor a Cell can ask for sound.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use serde_json::{json, Value};

use crate::model::{HostLink, LineLink};
use crate::speech::{self, RATE};
use crate::timer::TICK_HZ;

const PROTOCOL: &str = "gen-mic/1";
const ANSWER_TICKS: u64 = 2 * TICK_HZ;
/// A computer's microphone can take a few seconds to start, and may ask its
/// user first.
const START_TICKS: u64 = 15 * TICK_HZ;
/// The most one `read` may bring: 2 s.
const MOST: usize = 2 * RATE as usize;

static mut LINK: Option<Rc<RefCell<HostLink>>> = None;

fn link() -> Option<Rc<RefCell<HostLink>>> {
    // SAFETY: only the boot core runs kernel code, never re-entrantly.
    unsafe { (*(&raw const LINK)).clone() }
}

/// Find the link to a sound source: QEMU's console, else the debug bridge's
/// stream. Nothing is asked of the source yet.
pub fn init() {
    let console: Box<dyn LineLink> = match crate::console::Console::init_mic() {
        Some(console) => Box::new(console),
        None => match crate::debug_bridge::mic_link() {
            Some(stream) => Box::new(stream),
            None => return,
        },
    };
    crate::println!("gen: mic: waiting for a sound source ({PROTOCOL})");
    // SAFETY: as in `link`; set once at boot.
    unsafe { *(&raw mut LINK) = Some(HostLink::over(console)) };
}

/// Is there a microphone: the phone's own, or a sound source's?
pub fn present() -> bool {
    #[cfg(feature = "board-pixel8")]
    if crate::zuma_aoc::ready() {
        return true;
    }
    link().is_some_and(|l| l.borrow().connected())
}

/// The microphone while it is on. Dropping it turns it off.
pub enum Open {
    Source(Source),
    #[cfg(feature = "board-pixel8")]
    Phone(crate::zuma_aoc::Microphone),
}

impl Open {
    pub fn start() -> Result<Open, String> {
        #[cfg(feature = "board-pixel8")]
        if crate::zuma_aoc::ready() {
            let phone = crate::zuma_aoc::listen()?;
            crate::println!("gen: mic: on (the phone's own)");
            return Ok(Open::Phone(phone));
        }
        Source::start().map(Open::Source)
    }

    /// The sound since the last read, and whether it was the last.
    pub fn read(&mut self) -> Result<(Vec<i16>, bool), String> {
        match self {
            Open::Source(source) => source.read(),
            #[cfg(feature = "board-pixel8")]
            Open::Phone(phone) => Ok((phone.read()?, false)),
        }
    }
}

/// A sound source's microphone while it is on.
pub struct Source(Rc<RefCell<HostLink>>);

impl Source {
    fn start() -> Result<Source, String> {
        let link = link().ok_or("this device has no microphone")?;
        let ask = |request: Value, ticks| link.borrow_mut().request_within(request, Some(ticks));
        let hello = ask(json!({ "type": "hello", "protocol": PROTOCOL }), ANSWER_TICKS)?;
        if hello["protocol"] != PROTOCOL {
            return Err(String::from("the microphone speaks another protocol"));
        }
        // From here on it may be on, whatever it answers.
        let source = Source(link.clone());
        ask(json!({ "type": "start", "rate": RATE }), START_TICKS)?;
        crate::println!("gen: mic: on ({})", hello["source"].as_str().unwrap_or("unnamed"));
        Ok(source)
    }

    fn read(&mut self) -> Result<(Vec<i16>, bool), String> {
        let reply = self.0.borrow_mut().request_within(json!({ "type": "read" }), Some(ANSWER_TICKS))?;
        if reply["type"] != "sound" || reply["format"] != "s16le" {
            return Err(String::from("the microphone sent something other than sound"));
        }
        let bytes = crate::photo::decode_base64(reply["data"].as_str().unwrap_or(""))
            .map_err(|e| format!("the sound is damaged: {e}"))?;
        let samples = speech::samples(&bytes);
        if samples.len() > MOST {
            return Err(String::from("the microphone sent too much at once"));
        }
        Ok((samples, reply["over"] == true))
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        match self.0.borrow_mut().request_within(json!({ "type": "stop" }), Some(ANSWER_TICKS)) {
            Ok(_) => crate::println!("gen: mic: off"),
            Err(e) => crate::println!("gen: mic: could not turn it off: {e}"),
        }
    }
}
