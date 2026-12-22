//! Text to tokens and back, the way Gemma 4 does it: spaces become "▁",
//! runs of newlines stand alone, and in between the byte-pair merges of the
//! vocabulary apply in order of their rank.
//!
//! `encode` never produces a control token: a user who types "<|turn>", or
//! a web page that contains it, gives plain text, not a new turn. Only
//! `control` names those.

use alloc::collections::BinaryHeap;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Reverse;

use crate::arena::Arena;
use crate::gguf::{Gguf, Texts};

const NONE: u32 = u32::MAX;
const SPACE: &str = "\u{2581}";

/// A hash table from texts to their number in the file's list. A slot
/// holds the number plus one; 0 is empty.
struct Index<'a> {
    texts: Texts<'a>,
    starts: &'a [u32],
    slots: &'a [u32],
}

fn hash<'b>(bytes: impl Iterator<Item = &'b u8>) -> usize {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in bytes {
        h = (h ^ *b as u64).wrapping_mul(0x100_0000_01b3);
    }
    (h ^ (h >> 32)) as usize
}

impl<'a> Index<'a> {
    fn new(texts: Texts<'a>, arena: &mut Arena<'a>) -> Result<Self, String> {
        let starts = arena.words(texts.count)?;
        let slots = arena.words((texts.count * 2).next_power_of_two())?;
        let mask = slots.len() - 1;
        for (i, (at, text)) in texts.iter().enumerate() {
            starts[i] = u32::try_from(at).map_err(|_| "the vocabulary lies beyond 4 GiB")?;
            let mut h = hash(text.iter()) & mask;
            while slots[h] != 0 {
                h = (h + 1) & mask;
            }
            slots[h] = i as u32 + 1;
        }
        Ok(Index { texts, starts, slots })
    }

    fn text(&self, i: u32) -> &'a [u8] {
        self.starts.get(i as usize).map_or(&[], |&at| self.texts.at(at as usize))
    }

    /// The first text equal to `parts` joined.
    fn find(&self, parts: &[&[u8]]) -> Option<u32> {
        let mask = self.slots.len() - 1;
        let mut h = hash(parts.iter().copied().flatten()) & mask;
        while self.slots[h] != 0 {
            let i = self.slots[h] - 1;
            if self.text(i).iter().eq(parts.iter().copied().flatten()) {
                return Some(i);
            }
            h = (h + 1) & mask;
        }
        None
    }
}

pub struct Tokenizer<'a> {
    tokens: Index<'a>,
    merges: Index<'a>,
}

#[derive(Clone, Copy)]
struct Piece {
    start: usize,
    len: usize,
    prev: u32,
    next: u32,
}

impl<'a> Tokenizer<'a> {
    pub fn new(file: &Gguf<'a>, arena: &mut Arena<'a>) -> Result<Self, String> {
        if file.text("tokenizer.ggml.model") != Some("gemma4") {
            return Err(String::from("the vocabulary is not Gemma 4's"));
        }
        let tokens = file.texts("tokenizer.ggml.tokens").ok_or("no vocabulary")?;
        let merges = file.texts("tokenizer.ggml.merges").ok_or("no merges")?;
        Ok(Tokenizer { tokens: Index::new(tokens, arena)?, merges: Index::new(merges, arena)? })
    }

    pub fn count(&self) -> usize {
        self.tokens.starts.len()
    }

    /// The control token written `text`, such as "<|turn>".
    pub fn control(&self, text: &str) -> Result<u32, String> {
        self.tokens.find(&[text.as_bytes()]).ok_or_else(|| alloc::format!("the vocabulary has no {text}"))
    }

    pub fn encode(&self, text: &str, out: &mut Vec<u32>) {
        let text = text.replace(' ', SPACE);
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let newline = rest.starts_with('\n');
            let end = rest.find(|c| (c == '\n') != newline).unwrap_or(rest.len());
            let (word, after) = rest.split_at(end);
            match self.tokens.find(&[word.as_bytes()]).filter(|_| newline) {
                Some(token) => out.push(token),
                None => self.word(word, out),
            }
            rest = after;
        }
    }

    fn word(&self, word: &str, out: &mut Vec<u32>) {
        let bytes = word.as_bytes();
        let mut pieces: Vec<Piece> = word
            .char_indices()
            .enumerate()
            .map(|(i, (start, c))| Piece { start, len: c.len_utf8(), prev: (i as u32).wrapping_sub(1), next: i as u32 + 1 })
            .collect();
        if let Some(last) = pieces.last_mut() {
            last.next = NONE;
        }
        // (rank, left piece, right piece, length together): lowest rank
        // first, then leftmost.
        let mut queue = BinaryHeap::new();
        let candidate = |pieces: &[Piece], left: u32, right: u32| {
            let (l, r) = (pieces.get(left as usize)?, pieces.get(right as usize)?);
            let rank = self.merges.find(&[&bytes[l.start..l.start + l.len], b" ", &bytes[r.start..r.start + r.len]])?;
            Some(Reverse((rank, left, right, l.len + r.len)))
        };
        for i in 1..pieces.len() as u32 {
            queue.extend(candidate(&pieces, i - 1, i));
        }
        while let Some(Reverse((_, left, right, len))) = queue.pop() {
            let (l, r) = (pieces[left as usize], pieces[right as usize]);
            if l.len == 0 || r.len == 0 || l.next != right || l.len + r.len != len {
                continue; // one of the two was merged since
            }
            pieces[left as usize].len = len;
            pieces[left as usize].next = r.next;
            pieces[right as usize].len = 0;
            if let Some(next) = pieces.get_mut(r.next as usize) {
                next.prev = left;
            }
            queue.extend(candidate(&pieces, l.prev, left));
            queue.extend(candidate(&pieces, left, r.next));
        }
        for p in pieces.iter().filter(|p| p.len > 0) {
            let part = &bytes[p.start..p.start + p.len];
            match self.tokens.find(&[part]) {
                Some(token) => out.push(token),
                None => out.extend(part.iter().filter_map(|b| self.tokens.find(&[alloc::format!("<0x{b:02X}>").as_bytes()]))),
            }
        }
    }

    /// Append what `token` stands for: a character may be spread over
    /// several tokens, so this is bytes.
    pub fn decode(&self, token: u32, out: &mut Vec<u8>) {
        let text = self.tokens.text(token);
        if let [b'<', b'0', b'x', hex @ .., b'>'] = text
            && let Some(byte) = core::str::from_utf8(hex).ok().filter(|h| h.len() == 2).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            return out.push(byte);
        }
        let mut rest = text;
        while !rest.is_empty() {
            match rest.strip_prefix(SPACE.as_bytes()) {
                Some(after) => {
                    out.push(b' ');
                    rest = after;
                }
                None => {
                    out.push(rest[0]);
                    rest = &rest[1..];
                }
            }
        }
    }
}
