//! Talking to gen (docs/voice.md).
//!
//! Where there is a microphone and a model that can hear, the bottom of the
//! screen belongs to gen: a button to talk, on every screen, whoever drew
//! the rest. A tap turns the microphone on and the button red; the end of
//! the sentence, or a second tap, turns it off. What was said becomes the
//! user's Intent like a typed line, except that speech never answers gen's
//! own prompts: those take a tap (permission.rs), because a voice may be
//! anybody's.
//!
//! The model listens while the user speaks, so little is left to do at the
//! end. The sound is not kept: it is gone when the words are there.

use alloc::string::String;

use crate::a2ui::{ACCENT, BACKGROUND, BORDER, INK, ON_ACCENT, QUIET};
use crate::debug_bridge;
use crate::font::Lang;
use crate::generator::Generator;
use crate::gfx::{measure, Canvas, Style};
use crate::gpu::Gpu;
use crate::input::Input;
use crate::mic;
use crate::smp;
use crate::speech::{self, State, Utterance};
use crate::timer::{self, TICK_HZ};

/// The height of gen's part of the screen.
pub const BAR: u32 = 72;
const RECORDING: u32 = 0xd92d20;
const RADIUS: i32 = 26;

/// What the bar shows.
pub enum Bar<'a> {
    /// The button.
    Ready,
    /// The microphone is about to be on.
    Opening,
    /// The microphone is on: how loud it is.
    On(f32),
    /// The microphone is off; a line about what goes on.
    Busy(&'a str),
}

/// What came of it.
pub enum Outcome {
    Said(String),
    /// The user tapped somewhere else, or said nothing.
    Nothing,
}

/// Is `y` in the bar of a screen `height` tall?
pub fn hit(y: u32, height: u32) -> bool {
    y >= height - BAR
}

/// Listen to one utterance; the screen above the bar stays as it is.
pub fn listen(gpu: &mut Gpu, input: &mut Option<Input>, generator: &mut Generator) -> Result<Outcome, String> {
    let ja = generator.japanese();
    show(gpu, &Bar::Opening, ja);
    let mut mic = mic::Open::start()?;
    let result = follow(&mut mic, gpu, input, generator, ja);
    // Off before anything else happens.
    drop(mic);
    match result? {
        End::Spoken => {}
        End::Cancelled => return Ok(Outcome::Nothing),
        End::Silent => {
            show(gpu, &Bar::Busy(if ja { "聞こえませんでした" } else { "I heard nothing" }), ja);
            let end = timer::ticks() + 3 * TICK_HZ / 2;
            while timer::ticks() < end && tapped(input).is_none() {
                core::hint::spin_loop();
            }
            return Ok(Outcome::Nothing);
        }
    }
    show(gpu, &Bar::Busy("..."), ja);
    let text = generator.heard(&mut |text| show(gpu, &Bar::Busy(&speech::tidy(text)), ja))?;
    let text = speech::tidy(&text);
    crate::println!("gen: voice: heard {text:?}");
    Ok(if text.is_empty() { Outcome::Nothing } else { Outcome::Said(text) })
}

/// How listening ended.
enum End {
    Spoken,
    Cancelled,
    Silent,
}

/// Give the model what the microphone brings until the utterance is over.
fn follow(mic: &mut mic::Open, gpu: &mut Gpu, input: &mut Option<Input>, generator: &mut Generator, ja: bool) -> Result<End, String> {
    generator.listen()?;
    let mut utterance = Utterance::new();
    // For the log: is the voice loud enough, and gen quick enough?
    let (mut loudest, mut samples, mut busy) = (0f32, 0, 0);
    let end = loop {
        show(gpu, &Bar::On(utterance.level), ja);
        let (sound, last) = mic.read()?;
        let mut speech = utterance.push(&sound);
        loudest = loudest.max(utterance.level);
        samples += sound.len();
        let tap = tapped(input);
        if tap.is_some_and(|y| !hit(y, gpu.height)) {
            crate::println!("gen: voice: cancelled");
            break End::Cancelled;
        }
        let spoke = utterance.state != State::Waiting && utterance.state != State::Nobody;
        if utterance.state == State::Speaking && (tap.is_some() || last) {
            speech.extend(utterance.finish());
        }
        let begun = smp::counter();
        let room = speech.is_empty() || generator.hear(&speech)?;
        busy += smp::counter() - begun;
        match utterance.state {
            State::Over => break End::Spoken,
            State::Speaking if !room => break End::Spoken,
            State::Nobody => break End::Silent,
            _ if tap.is_some() || last => break if spoke { End::Spoken } else { End::Silent },
            _ => {}
        }
    };
    let ms = busy * 1000 / smp::frequency();
    crate::println!("gen: voice: {} ms of sound, loudest {loudest:.4}, the model took {ms} ms", samples * 1000 / speech::RATE as usize);
    Ok(end)
}

/// How far down the user tapped, if they did. Other events from the bridge
/// wait until gen has finished listening.
fn tapped(input: &mut Option<Input>) -> Option<u32> {
    debug_bridge::service();
    input.as_mut().and_then(Input::poll).or_else(debug_bridge::next_tap).map(|(_, y)| y)
}

fn show(gpu: &mut Gpu, bar: &Bar, ja: bool) {
    let (width, height) = (gpu.width, gpu.height);
    draw(&mut Canvas { pixels: gpu.pixels(), width, height }, bar, ja);
    gpu.present();
}

pub fn draw(c: &mut Canvas, bar: &Bar, ja: bool) {
    let (w, top) = (c.width, c.height - BAR);
    c.fill(0, top, w, BAR, BACKGROUND);
    c.fill(0, top, w, 1, BORDER);
    let (x, y) = ((w / 2) as i32, (top + BAR / 2) as i32);
    let t = |ja_text: &'static str, en: &'static str| if ja { ja_text } else { en };
    match bar {
        Bar::Ready => {
            disc(c, x, y, RADIUS, ACCENT);
            microphone(c, x, y);
        }
        Bar::Opening => {
            disc(c, x, y, RADIUS, QUIET);
            microphone(c, x, y);
        }
        Bar::On(level) => {
            // Loudness as people hear it: every step is twice as loud.
            let steps = (libm::log2f(level.max(0.002) / 0.002) * 1.2) as i32;
            for i in 0..8 {
                let high = 6 + 3 * i as u32;
                let color = if i < steps { RECORDING } else { BORDER };
                for x in [x + RADIUS + 12 + 9 * i, x - RADIUS - 16 - 9 * i] {
                    c.fill(x as u32, y as u32 - high / 2, 4, high, color);
                }
            }
            disc(c, x, y, RADIUS, RECORDING);
            c.fill(x as u32 - 8, y as u32 - 8, 16, 16, ON_ACCENT);
            let style = Style { px: 13, lang: Lang::DEFAULT };
            c.text(12, top + 8, t("聞いています", "Listening"), style, RECORDING, w);
        }
        Bar::Busy(text) => line(c, text, top + BAR / 2 - 10),
    }
}

/// One line in the middle; of a long text its end.
fn line(c: &mut Canvas, text: &str, y: u32) {
    let style = Style { px: 16, lang: Lang::DEFAULT };
    let room = c.width as f32 - 32.0;
    let mut shown = text;
    while measure(shown, style) > room {
        let Some(first) = shown.chars().next() else { break };
        shown = &shown[first.len_utf8()..];
    }
    let x = 16 + ((room - measure(shown, style)).max(0.0) / 2.0) as u32;
    c.text(x, y, shown, style, INK, c.width - 8);
}

/// A disc whose edge is smooth.
fn disc(c: &mut Canvas, x: i32, y: i32, r: i32, color: u32) {
    for dy in -r - 1..=r + 1 {
        for dx in -r - 1..=r + 1 {
            let inside = (r as f32 + 0.5 - libm::sqrtf((dx * dx + dy * dy) as f32)).clamp(0.0, 1.0);
            let pixel = &mut c.pixels[((y + dy) as u32 * c.width + (x + dx) as u32) as usize];
            let mix = |shift: u32| {
                let (old, new) = ((*pixel >> shift & 0xff) as f32, (color >> shift & 0xff) as f32);
                ((old + (new - old) * inside + 0.5) as u32) << shift
            };
            *pixel = mix(16) | mix(8) | mix(0);
        }
    }
}

fn microphone(c: &mut Canvas, x: i32, y: i32) {
    // The cup, then the head in front of it, the stem and the foot.
    disc(c, x, y - 1, 10, ON_ACCENT);
    let behind = c.pixels[((y + RADIUS - 4) as u32 * c.width + x as u32) as usize];
    disc(c, x, y - 1, 8, behind);
    c.fill(x as u32 - 11, y as u32 - 12, 23, 11, behind);
    disc(c, x, y - 9, 5, ON_ACCENT);
    c.fill(x as u32 - 5, y as u32 - 9, 11, 8, ON_ACCENT);
    disc(c, x, y - 1, 5, ON_ACCENT);
    c.fill(x as u32 - 1, y as u32 + 9, 3, 5, ON_ACCENT);
    c.fill(x as u32 - 6, y as u32 + 13, 13, 2, ON_ACCENT);
}
