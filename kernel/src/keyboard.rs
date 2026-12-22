//! gen's own on-screen keyboard, for what must not pass through a model: a
//! Wi-Fi password. Where the keys are and what a tap does, without drawing,
//! so that `verify/` can test it.
//!
//! It types every printable ASCII character, which is what such passwords
//! are made of. What was typed is wiped when the keyboard goes away, and
//! nothing here can print it.

use alloc::string::String;
use alloc::vec::Vec;

use zeroize::Zeroizing;

/// The longest text it takes: a Wi-Fi key as 64 hexadecimal digits.
pub const MAX: usize = 64;

/// Height of the keyboard, five rows.
pub const HEIGHT: u32 = ROWS * ROW;
const ROWS: u32 = 5;
const ROW: u32 = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Letters,
    /// For one letter.
    Capitals,
    Digits,
    Signs,
}

impl Layer {
    fn rows(self) -> [&'static str; 3] {
        match self {
            Layer::Letters => ["qwertyuiop", "asdfghjkl", "zxcvbnm"],
            Layer::Capitals => ["QWERTYUIOP", "ASDFGHJKL", "ZXCVBNM"],
            Layer::Digits => ["1234567890", "-/:;()$&@\"", ".,?!'"],
            Layer::Signs => ["[]{}#%^*+=", "_\\|~<>`", ".,?!'"],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Type(char),
    Go(Layer),
    Delete,
    /// Show or hide what was typed.
    Reveal,
    Cancel,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub action: Action,
}

impl Key {
    fn holds(&self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing was hit.
    Nothing,
    Changed,
    Cancelled,
    Done,
}

pub struct Keyboard {
    width: u32,
    top: u32,
    /// `Done` does nothing before this many characters.
    min: usize,
    pub layer: Layer,
    pub revealed: bool,
    text: Zeroizing<String>,
}

impl Keyboard {
    /// At the bottom of a `width` x `height` screen.
    pub fn new(width: u32, height: u32, min: usize) -> Keyboard {
        // With room for all of it, so that growing leaves no copies behind.
        let text = Zeroizing::new(String::with_capacity(MAX));
        Keyboard { width, top: height.saturating_sub(HEIGHT), min, layer: Layer::Letters, revealed: false, text }
    }

    pub fn ready(&self) -> bool {
        self.text.len() >= self.min
    }

    /// What was typed, as the screen may show it.
    pub fn shown(&self) -> Zeroizing<String> {
        let mut s = Zeroizing::new(String::with_capacity(MAX));
        if self.revealed {
            s.push_str(&self.text);
        } else {
            self.text.chars().for_each(|_| s.push('*'));
        }
        s
    }

    pub fn into_text(self) -> Zeroizing<String> {
        self.text
    }

    /// The keys on screen now. They cover each row without gaps, so a tap
    /// between two letters is still one of them.
    pub fn keys(&self) -> Vec<Key> {
        let mut keys = Vec::with_capacity(48);
        let mut row = |i: u32, x0: u32, x1: u32, actions: &mut dyn Iterator<Item = Action>, n: u32| {
            for (j, action) in actions.enumerate() {
                let edge = |k: u32| x0 + (x1 - x0) * k / n;
                let x = edge(j as u32);
                keys.push(Key { x, y: self.top + i * ROW, w: edge(j as u32 + 1) - x, h: ROW, action });
            }
        };
        let w = self.width;
        let [one, two, three] = self.layer.rows();
        let count = |s: &str| s.len() as u32; // ASCII
        row(0, 0, w, &mut [Action::Cancel, Action::Reveal].into_iter(), 2);
        row(1, 0, w, &mut one.chars().map(Action::Type), count(one));
        row(2, 0, w, &mut two.chars().map(Action::Type), count(two));
        let side = w * 3 / 20;
        let shift = match self.layer {
            Layer::Letters => Layer::Capitals,
            Layer::Capitals => Layer::Letters,
            Layer::Digits => Layer::Signs,
            Layer::Signs => Layer::Digits,
        };
        row(3, 0, side, &mut [Action::Go(shift)].into_iter(), 1);
        row(3, side, w - side, &mut three.chars().map(Action::Type), count(three));
        row(3, w - side, w, &mut [Action::Delete].into_iter(), 1);
        let other = match self.layer {
            Layer::Letters | Layer::Capitals => Layer::Digits,
            Layer::Digits | Layer::Signs => Layer::Letters,
        };
        row(4, 0, w / 4, &mut [Action::Go(other)].into_iter(), 1);
        row(4, w / 4, w * 3 / 4, &mut [Action::Type(' ')].into_iter(), 1);
        row(4, w * 3 / 4, w, &mut [Action::Done].into_iter(), 1);
        keys
    }

    pub fn tap(&mut self, x: u32, y: u32) -> Outcome {
        let Some(key) = self.keys().into_iter().find(|k| k.holds(x, y)) else { return Outcome::Nothing };
        match key.action {
            Action::Type(c) => {
                if self.text.len() < MAX {
                    self.text.push(c);
                }
                if self.layer == Layer::Capitals {
                    self.layer = Layer::Letters;
                }
            }
            Action::Go(layer) => self.layer = layer,
            Action::Delete => {
                self.text.pop();
            }
            Action::Reveal => self.revealed = !self.revealed,
            Action::Cancel => return Outcome::Cancelled,
            Action::Done if self.ready() => return Outcome::Done,
            Action::Done => return Outcome::Nothing,
        }
        Outcome::Changed
    }
}
