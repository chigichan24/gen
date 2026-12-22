//! Wi-Fi as the user sees it: gen's own screen to pick a network and type
//! its password (docs/wifi.md).
//!
//! The screen is drawn here, not by A2UI, and it runs its own loop, so
//! neither the model nor a Cell sees the networks around the user, or the
//! password. The password lives in memory while gen joins with it, and is
//! not stored: after a restart gen asks again.
//!
//! The names of networks are chosen by strangers and shown as text only.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use gen_wifi::rsn::{Akm, Choice, Network};

use crate::a2ui::{ACCENT, BACKGROUND, BORDER, INK, ON_ACCENT, QUIET};
use crate::font::Lang;
use crate::gfx::{measure, wrap, Canvas, Style};
use crate::gpu::Gpu;
use crate::input::{Input, PRIVATE};
use crate::keyboard::{Action, Keyboard, Layer, Outcome};

/// The event of a button that opens this screen.
pub const OPEN: &str = "gen.wifi";

/// A network the radio heard.
#[derive(Clone)]
#[allow(dead_code)] // the driver to come reads the access point's address
pub struct Found {
    pub ssid: Vec<u8>,
    pub access_point: [u8; 6],
    pub channel: u16,
    /// In dBm: -40 is next to it, -85 barely there.
    pub signal: i8,
    /// The body of its RSN element, if it has one.
    pub rsn: Option<Vec<u8>>,
}

pub trait Radio {
    /// Listen for networks.
    fn scan(&mut self) -> Result<Vec<Found>, String>;
    /// The ways to join it can do.
    fn ways(&self) -> &[Akm];
    /// Join, and only say yes once both sides proved that they know the
    /// password.
    fn join(&mut self, network: &Found, choice: &Choice, password: &[u8]) -> Result<(), String>;
    /// Is it still on the network it joined last?
    fn connected(&self) -> bool {
        true
    }
}

struct State {
    radio: Box<dyn Radio>,
    joined: Option<Vec<u8>>,
}

static mut STATE: Option<State> = None;

fn state() -> Option<&'static mut State> {
    // SAFETY: one core, and only the kernel's main flow comes here, never
    // re-entrantly: `open` is the only one to hold it.
    unsafe { (*(&raw mut STATE)).as_mut() }
}

/// Give gen a radio.
#[cfg_attr(not(feature = "test-wifi"), allow(dead_code))]
pub fn attach(radio: Box<dyn Radio>) {
    // SAFETY: as in `state`; at boot.
    unsafe { *(&raw mut STATE) = Some(State { radio, joined: None }) };
}

pub fn available() -> bool {
    state().is_some()
}

/// A network's name for the screen. What cannot be seen, or changes the
/// direction of text, shows as a box.
fn name(ssid: &[u8]) -> String {
    let odd = |c: char| {
        c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    String::from_utf8_lossy(ssid).chars().map(|c| if odd(c) { '□' } else { c }).collect()
}

/// One entry per name, the strongest first. An access point in reach of
/// itself on two bands is one network to a person; one that announces the
/// same name with other protection is not.
fn tidy(mut found: Vec<Found>) -> Vec<Found> {
    found.retain(|f| !f.ssid.is_empty() && f.ssid.iter().any(|b| *b != 0));
    found.sort_by_key(|f| core::cmp::Reverse(f.signal));
    let mut out: Vec<Found> = Vec::new();
    for f in found {
        if !out.iter().any(|o| o.ssid == f.ssid && o.rsn == f.rsn) {
            out.push(f);
        }
    }
    out
}

const MARGIN: u32 = 16;
const ROW: u32 = 52;
const LIST_TOP: u32 = 76;

/// The screen, with what it needs to draw and to wait for a tap.
struct Screen<'a> {
    gpu: &'a mut Gpu,
    input: &'a mut Option<Input>,
    ja: bool,
}

impl Screen<'_> {
    fn t(&self, ja: &'static str, en: &'static str) -> &'static str {
        if self.ja { ja } else { en }
    }

    fn draw(&mut self, f: impl FnOnce(&mut Canvas)) {
        let (width, height) = (self.gpu.width, self.gpu.height);
        let mut canvas = Canvas { pixels: self.gpu.pixels(), width, height };
        canvas.fill(0, 0, width, height, BACKGROUND);
        f(&mut canvas);
        self.gpu.present();
    }

    fn tap(&mut self) -> (u32, u32) {
        loop {
            crate::guest::idle();
            crate::debug_bridge::service();
            if let Some(tap) = self.input.as_mut().and_then(Input::poll) {
                return tap;
            }
            // Taps over the cable count as the user's own (debug_bridge.rs).
            if let Some(crate::debug_bridge::Event::Tap(x, y)) = crate::debug_bridge::next_event() {
                return (x, y);
            }
        }
    }

    /// A title and a few lines; with a button, wait for it.
    fn say(&mut self, title: &str, text: &str, button: Option<&str>) {
        let (w, h) = (self.gpu.width, self.gpu.height);
        self.draw(|c| {
            c.text(MARGIN, 24, title, style(24), INK, w - MARGIN);
            for (i, line) in wrap(text, w - 2 * MARGIN, style(16)).iter().enumerate() {
                c.text(MARGIN, LIST_TOP + i as u32 * 22, line, style(16), INK, w - MARGIN);
            }
            if let Some(label) = button {
                c.fill(MARGIN, h - 64, w - 2 * MARGIN, 44, ACCENT);
                centre(c, label, MARGIN, h - 64, w - 2 * MARGIN, 44, 16, ON_ACCENT);
            }
        });
        while button.is_some() && self.tap().1 < h - 72 {}
    }
}

fn style(px: u32) -> Style {
    Style { px, lang: Lang::DEFAULT }
}

fn centre(c: &mut Canvas, text: &str, x: u32, y: u32, w: u32, h: u32, px: u32, color: u32) {
    let tw = measure(text, style(px)) as u32;
    c.text(x + w.saturating_sub(tw) / 2, y + h.saturating_sub(px) / 2, text, style(px), color, x + w);
}

/// Show the networks, and join the one the user picks. Returns when the
/// user is done.
pub fn open(gpu: &mut Gpu, input: &mut Option<Input>, ja: bool) {
    let Some(state) = state() else { return };
    let mut screen = Screen { gpu, input, ja };
    let ok = screen.t("戻る", "Back");
    loop {
        screen.say("Wi-Fi", screen.t("ネットワークを探しています…", "Looking for networks..."), None);
        let networks = match state.radio.scan() {
            Ok(found) => tidy(found),
            Err(e) => {
                crate::println!("gen: wifi: scan: {e}");
                return screen.say(screen.t("Wi-Fi を使えません", "Wi-Fi does not work"), &e, Some(ok));
            }
        };
        crate::println!("gen: wifi: {} networks in reach", networks.len());
        match pick(&mut screen, &networks, state) {
            Pick::Again => continue,
            Pick::Leave => return,
            Pick::Network(i) => {
                let network = &networks[i];
                let shown = name(&network.ssid);
                let choice = match way(network, &*state.radio) {
                    Ok(choice) => choice,
                    Err(e) => {
                        screen.say(&shown, e, Some(ok));
                        continue;
                    }
                };
                let Some(password) = ask(&mut screen, &shown) else { continue };
                screen.say(&shown, screen.t("つないでいます…", "Connecting..."), None);
                let joined = state.radio.join(network, &choice, password.as_bytes());
                drop(password);
                match joined {
                    Ok(()) => {
                        crate::println!("gen: wifi: joined a network ({:?})", choice.akm);
                        state.joined = Some(network.ssid.clone());
                        return screen.say(&shown, screen.t("つながりました。", "Connected."), Some(ok));
                    }
                    Err(e) => {
                        crate::println!("gen: wifi: could not join: {e}");
                        state.joined = None;
                        screen.say(&shown, &format!("{}\n{e}", screen.t("つながりませんでした。", "Could not connect.")), Some(ok));
                    }
                }
            }
        }
    }
}

fn way(network: &Found, radio: &dyn Radio) -> Result<Choice, &'static str> {
    Network::parse(network.rsn.as_deref()).and_then(|n| n.choose(radio.ways())).map_err(|e| e.0)
}

enum Pick {
    Network(usize),
    Again,
    Leave,
}

/// Show the networks, a page at a time, until the user decides.
fn pick(screen: &mut Screen, networks: &[Found], state: &State) -> Pick {
    let rows = ((screen.gpu.height - 72 - LIST_TOP) / ROW) as usize;
    let mut first = 0;
    loop {
        let page = &networks[first..networks.len().min(first + rows)];
        match pick_on(screen, page, state, networks.len() > rows) {
            Some(Pick::Network(i)) => return Pick::Network(first + i),
            Some(other) => return other,
            // The next page; after the last, the first.
            None => first = if first + rows < networks.len() { first + rows } else { 0 },
        }
    }
}

/// One page. `None`: the user wants the next, if there are `more`.
fn pick_on(screen: &mut Screen, shown: &[Found], state: &State, more: bool) -> Option<Pick> {
    let (w, h) = (screen.gpu.width, screen.gpu.height);
    let bottom = h - 72;
    let mut buttons = Vec::from([screen.t("戻る", "Back"), screen.t("もう一度探す", "Search again")]);
    if more {
        buttons.push(screen.t("次へ", "Next"));
    }
    let (now, unsafe_, unknown, none) = (
        screen.t("接続中", "Connected"),
        screen.t("保護が弱いためつなげません", "Not protected well enough"),
        screen.t("gen がまだ対応していない方式です", "Needs a way to join that gen does not have yet"),
        screen.t("ネットワークが見つかりません。", "No networks found."),
    );
    let count = buttons.len() as u32;
    let wide = (w - (count + 1) * MARGIN) / count;
    screen.draw(|c| {
        c.text(MARGIN, 24, "Wi-Fi", style(24), INK, w - MARGIN);
        if shown.is_empty() {
            c.text(MARGIN, LIST_TOP, none, style(16), INK, w - MARGIN);
        }
        for (i, n) in shown.iter().enumerate() {
            let y = LIST_TOP + i as u32 * ROW;
            let usable = way(n, &*state.radio).is_ok();
            c.text(MARGIN, y + 6, &name(&n.ssid), style(16), if usable { INK } else { QUIET }, w - MARGIN - 40);
            let note = if state.joined.as_ref() == Some(&n.ssid) && state.radio.connected() {
                now
            } else if usable {
                if n.channel > 14 { "5 / 6 GHz" } else { "2.4 GHz" }
            } else if Network::parse(n.rsn.as_deref()).is_ok() {
                unknown
            } else {
                unsafe_
            };
            c.text(MARGIN, y + 28, note, style(12), QUIET, w - MARGIN - 40);
            // Four bars, 12 dB each.
            for bar in 0..4u32 {
                let on = n.signal as i32 >= -82 + 12 * bar as i32;
                let bh = 6 + 5 * bar;
                c.fill(w - MARGIN - 30 + bar * 8, y + 32 - bh, 5, bh, if on { ACCENT } else { BORDER });
            }
            c.fill(MARGIN, y + ROW - 1, w - 2 * MARGIN, 1, BORDER);
        }
        for (i, label) in buttons.iter().enumerate() {
            let x = MARGIN + i as u32 * (wide + MARGIN);
            c.outline(x, h - 64, wide, 44, ACCENT);
            centre(c, label, x, h - 64, wide, 44, 16, ACCENT);
        }
    });
    loop {
        let (x, y) = screen.tap();
        if y >= bottom {
            return match x * count / w {
                0 => Some(Pick::Leave),
                1 => Some(Pick::Again),
                _ => None,
            };
        }
        if let Some(i) = y.checked_sub(LIST_TOP).map(|y| (y / ROW) as usize).filter(|i| *i < shown.len()) {
            return Some(Pick::Network(i));
        }
    }
}

/// The password for `network`, from gen's own keyboard.
fn ask(screen: &mut Screen, network: &str) -> Option<zeroize::Zeroizing<String>> {
    let mut keyboard = Keyboard::new(screen.gpu.width, screen.gpu.height, 8);
    PRIVATE.store(true, Ordering::Relaxed);
    let outcome = loop {
        draw_keyboard(screen, &keyboard, network);
        let (x, y) = screen.tap();
        match keyboard.tap(x, y) {
            Outcome::Nothing | Outcome::Changed => {}
            o => break o,
        }
    };
    PRIVATE.store(false, Ordering::Relaxed);
    (outcome == Outcome::Done).then(|| keyboard.into_text())
}

fn draw_keyboard(screen: &mut Screen, k: &Keyboard, network: &str) {
    let w = screen.gpu.width;
    let (title, note) = (
        screen.t("パスワード", "Password"),
        screen.t(
            "gen 自身の画面です。入力したパスワードはモデルに渡さず、保存もしません。",
            "This is gen's own screen. The password goes to no model and is not stored.",
        ),
    );
    let (cancel, join, show, hide) =
        (screen.t("やめる", "Cancel"), screen.t("接続", "Join"), screen.t("表示する", "Show"), screen.t("隠す", "Hide"));
    screen.draw(|c| {
        c.text(MARGIN, 24, network, style(24), INK, w - MARGIN);
        c.text(MARGIN, 68, title, style(12), QUIET, w - MARGIN);
        c.outline(MARGIN, 84, w - 2 * MARGIN, 60, BORDER);
        for (i, line) in wrap(&k.shown(), w - 2 * MARGIN - 16, style(16)).iter().take(2).enumerate() {
            c.text(MARGIN + 8, 94 + i as u32 * 22, line, style(16), INK, w - MARGIN - 8);
        }
        for (i, line) in wrap(note, w - 2 * MARGIN, style(12)).iter().enumerate() {
            c.text(MARGIN, 156 + i as u32 * 16, line, style(12), QUIET, w - MARGIN);
        }
        for key in k.keys() {
            let label = match key.action {
                Action::Type(' ') => "space".to_string(),
                Action::Type(ch) => ch.to_string(),
                Action::Go(Layer::Capitals) => "ABC".to_string(),
                Action::Go(Layer::Letters) => "abc".to_string(),
                Action::Go(Layer::Digits) => "123".to_string(),
                Action::Go(Layer::Signs) => "#+=".to_string(),
                Action::Delete => "Del".to_string(),
                Action::Reveal => (if k.revealed { hide } else { show }).to_string(),
                Action::Cancel => cancel.to_string(),
                Action::Done => join.to_string(),
            };
            let (x, y, w, h) = (key.x + 2, key.y + 3, key.w - 4, key.h - 6);
            let done = key.action == Action::Done && k.ready();
            let ink = match key.action {
                Action::Done if !done => BORDER,
                Action::Done => ON_ACCENT,
                Action::Type(_) => INK,
                _ => ACCENT,
            };
            if done {
                c.fill(x, y, w, h, ACCENT);
            } else {
                c.fill(x, y, w, h, 0xffffff);
                c.outline(x, y, w, h, BORDER);
            }
            centre(c, &label, x, y, w, h, if label.chars().count() > 1 { 14 } else { 18 }, ink);
        }
    });
}

/// A radio that only pretends, for tools/wifi_check.py.
#[cfg(feature = "test-wifi")]
pub mod test {
    use super::*;

    const WPA2: &[u8] = &[1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 2, 0, 0];

    /// Of "home", with the password that check types.
    const KEY: [u8; 32] = [
        0x26, 0x3c, 0xd8, 0x07, 0x63, 0x56, 0xf5, 0x4c, 0xfc, 0x36, 0x60, 0x54, 0x59, 0x82, 0x25, 0x55,
        0x1d, 0xa1, 0xec, 0xdd, 0xe8, 0x78, 0x1c, 0x66, 0x07, 0x7d, 0x80, 0xaf, 0x4a, 0x58, 0xe3, 0x00,
    ];

    pub struct Pretend;

    impl Radio for Pretend {
        fn scan(&mut self) -> Result<Vec<Found>, String> {
            let net = |ssid: &[u8], channel, signal, rsn: Option<&[u8]>| Found {
                ssid: ssid.to_vec(),
                access_point: [2, 0, 0, 0, 0, 1],
                channel,
                signal,
                rsn: rsn.map(<[u8]>::to_vec),
            };
            Ok(Vec::from([
                net("カフェ gen".as_bytes(), 6, -70, None),
                net(b"home", 1, -60, Some(WPA2)),
                net(b"home", 36, -45, Some(WPA2)),
                net("\u{202e}evil\nname".as_bytes(), 11, -84, Some(WPA2)),
                net(b"", 3, -30, Some(WPA2)),
            ]))
        }

        fn ways(&self) -> &[Akm] {
            &[Akm::Psk]
        }

        fn join(&mut self, network: &Found, _: &Choice, password: &[u8]) -> Result<(), String> {
            // Only the key is here, so that a password found in memory is
            // one that was not wiped (tools/wifi_check.py).
            let key = gen_wifi::crypto::password_key(password, &network.ssid).map_err(|e| e.to_string())?;
            let right = network.ssid == b"home" && network.channel == 36 && *key == KEY;
            right.then_some(()).ok_or(String::from("is the password right?"))
        }
    }
}
