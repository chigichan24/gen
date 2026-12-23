//! Speech in a stream of sound: where an utterance begins and ends, and the
//! text it became, tidied. Pure (tests in `verify/`).

use alloc::string::String;
use alloc::vec::Vec;

/// Samples a second everywhere in gen: what the model's ears take.
pub const RATE: u32 = 16_000;

/// The unit loudness is judged in: 20 ms.
const FRAME: usize = RATE as usize / 50;
/// Loud frames that make a beginning (80 ms: a click is shorter).
const BEGIN: u32 = 4;
/// Quiet frames that make an end. People pause for half a second in the
/// middle of a sentence.
const END: usize = 45;
/// Of the quiet before and after the speech, what the model still hears.
const BEFORE: usize = 15;
const AFTER: usize = 10;
/// Frames to wait for a first word.
const PATIENCE: u32 = 7 * 50;
/// Loudness (root mean square, 1.0 is the most a sample can be) that is
/// never speech, and the most that is taken for a room's own noise.
const SILENCE: f32 = 0.004;
const NOISY: f32 = 0.02;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Nobody has spoken yet.
    Waiting,
    Speaking,
    /// The speaker has finished.
    Over,
    /// Nobody spoke for a long time.
    Nobody,
}

/// Finds one utterance in the sound pushed into it. It judges by the sound
/// alone, never by the clock, so a slow device hears the same.
pub struct Utterance {
    pub state: State,
    /// How loud the last frame was.
    pub level: f32,
    /// Less than a frame.
    rest: Vec<i16>,
    /// Quiet frames the model has not been given.
    held: Vec<i16>,
    floor: f32,
    loud: u32,
    waited: u32,
}

impl Utterance {
    pub fn new() -> Self {
        Utterance { state: State::Waiting, level: 0.0, rest: Vec::new(), held: Vec::new(), floor: NOISY, loud: 0, waited: 0 }
    }

    /// The next piece of sound; returns what of it the model should hear.
    /// Silence is held back until speech follows it.
    pub fn push(&mut self, sound: &[i16]) -> Vec<i16> {
        self.rest.extend_from_slice(sound);
        let rest = core::mem::take(&mut self.rest);
        let mut frames = rest.chunks_exact(FRAME);
        let mut out = Vec::new();
        for frame in &mut frames {
            match self.state {
                State::Waiting => self.wait(frame, &mut out),
                State::Speaking => self.follow(frame, &mut out),
                State::Over | State::Nobody => break,
            }
        }
        self.rest = frames.remainder().to_vec();
        out
    }

    /// The speaker said "that's all" by hand: what was held back.
    pub fn finish(&mut self) -> Vec<i16> {
        self.state = State::Over;
        let mut out = core::mem::take(&mut self.held);
        out.append(&mut self.rest);
        out
    }

    fn is_loud(&mut self, frame: &[i16]) -> bool {
        let sum: f32 = frame.iter().map(|&s| s as f32 * s as f32).sum();
        self.level = libm::sqrtf(sum / frame.len() as f32) / 32768.0;
        // The floor falls at once to a quieter room, and rises slowly.
        self.floor = if self.level < self.floor { self.level } else { self.floor * 1.004 }.clamp(SILENCE / 3.0, NOISY);
        self.level > self.floor * 3.0
    }

    fn wait(&mut self, frame: &[i16], out: &mut Vec<i16>) {
        self.loud = if self.is_loud(frame) { self.loud + 1 } else { self.loud.saturating_sub(1) };
        self.waited += 1;
        self.held.extend_from_slice(frame);
        if self.loud >= BEGIN {
            self.state = State::Speaking;
            out.append(&mut self.held);
        } else if self.waited >= PATIENCE {
            self.state = State::Nobody;
        } else if self.held.len() > BEFORE * FRAME {
            self.held.drain(..FRAME);
        }
    }

    fn follow(&mut self, frame: &[i16], out: &mut Vec<i16>) {
        let loud = self.is_loud(frame);
        self.held.extend_from_slice(frame);
        if loud {
            out.append(&mut self.held);
        } else if self.held.len() >= END * FRAME {
            self.state = State::Over;
            self.held.truncate(AFTER * FRAME);
            out.append(&mut self.held);
        }
    }
}

/// 16-bit little-endian samples; an odd byte at the end is dropped.
pub fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
}

/// What the model wrote down, as a person would type it: one line, and no
/// spaces between Japanese or Chinese words, which the model sometimes
/// separates.
pub fn tidy(text: &str) -> String {
    let text = text.trim().trim_matches(['"', '「', '」']);
    let mut out = String::new();
    let mut chars = text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).peekable();
    while let Some(c) = chars.next() {
        if c == ' ' {
            let next = chars.peek().copied().unwrap_or(' ');
            let before = out.chars().next_back().unwrap_or(' ');
            if next == ' ' || before == ' ' || without_spaces(before) || without_spaces(next) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// Kana, Han characters and their punctuation.
fn without_spaces(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ffef}')
}
