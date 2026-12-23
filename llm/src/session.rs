//! A conversation with the model: turns in, text out.
//!
//! Most of what a request sends was sent before: the system prompt always,
//! and the conversation so far. The session keeps the tokens that are in
//! the model's cache and computes only from the first one that differs.

use alloc::string::String;
use alloc::vec::Vec;

use crate::arena::Arena;
use crate::gguf::Gguf;
use crate::model::{BATCH, Model, State};
use crate::pool::Pool;
use crate::quant::Cpu;
use crate::tokenizer::Tokenizer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The model ended its turn.
    Done,
    /// `limit` tokens, or the end of the context.
    Limit,
    /// The caller's `each` said stop.
    Asked,
}

/// What a reply cost, in tokens.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cost {
    /// Read for this reply; the rest of the prompt was still in the cache.
    pub read: usize,
    pub reused: usize,
    pub written: usize,
}

pub struct Session<'a> {
    pub model: Model<'a>,
    pub tokenizer: Tokenizer<'a>,
    state: State<'a>,
    cached: Vec<u32>,
    cpu: Cpu,
    begin: u32,
    turn: u32,
    turn_end: u32,
    end: u32,
}

impl<'a> Session<'a> {
    /// The model in the GGUF file `file`, with everything it needs besides
    /// the weights in `memory`.
    pub fn new(file: &'a [u8], memory: &'a mut [u8], context: usize, cpu: Cpu) -> Result<Self, String> {
        Self::open(&Gguf::parse(file)?, memory, context, cpu)
    }

    /// As `new`, for a file already parsed.
    pub fn open(file: &Gguf<'a>, memory: &'a mut [u8], context: usize, cpu: Cpu) -> Result<Self, String> {
        let mut arena = Arena::new(memory);
        let tokenizer = Tokenizer::new(file, &mut arena)?;
        let model = Model::new(file, context)?;
        let state = model.state(&mut arena)?;
        Ok(Session {
            begin: tokenizer.control("<bos>")?,
            turn: tokenizer.control("<|turn>")?,
            turn_end: tokenizer.control("<turn|>")?,
            end: tokenizer.control("<eos>")?,
            model,
            tokenizer,
            state,
            cached: Vec::new(),
            cpu,
        })
    }

    /// The tokens of a conversation, ready for the model's next turn. The
    /// roles are "user" and "assistant", as gen's Generator names them.
    pub fn prompt<'t>(&self, system: &str, turns: impl Iterator<Item = (&'t str, &'t str)>) -> Vec<u32> {
        let mut out = alloc::vec![self.begin];
        let mut turn = |role: &str, text: &str| {
            out.push(self.turn);
            self.tokenizer.encode(role, &mut out);
            self.tokenizer.encode("\n", &mut out);
            self.tokenizer.encode(text.trim(), &mut out);
            out.push(self.turn_end);
            self.tokenizer.encode("\n", &mut out);
        };
        if !system.is_empty() {
            turn("system", system);
        }
        for (role, text) in turns {
            turn(if role == "assistant" { "model" } else { role }, text);
        }
        out.push(self.turn);
        self.tokenizer.encode("model\n", &mut out);
        out
    }

    /// Get `tokens` into the cache, and with `predict` the logits after
    /// the last. Returns how many had to be computed.
    fn read(&mut self, pool: &dyn Pool, tokens: &[u32], predict: bool) -> Result<usize, String> {
        let mut same = self.cached.iter().zip(tokens).take_while(|(a, b)| a == b).count();
        if predict {
            // The last token has to be computed again for its logits.
            same = same.min(tokens.len().saturating_sub(1));
        }
        self.cached.truncate(same);
        self.state.len = same;
        for part in tokens[same..].chunks(BATCH) {
            let last = predict && self.cached.len() + part.len() == tokens.len();
            self.model.forward(pool, self.cpu, &mut self.state, part, last)?;
            self.cached.extend_from_slice(part);
            pool.between();
        }
        Ok(tokens.len() - same)
    }

    /// Read the system prompt ahead of the first request.
    pub fn warm(&mut self, pool: &dyn Pool, system: &str) -> Result<usize, String> {
        let tokens = self.opening(system);
        self.read(pool, &tokens, false)
    }

    /// Read at most `most` more tokens of the system prompt; is there more?
    pub fn warm_some(&mut self, pool: &dyn Pool, system: &str, most: usize) -> Result<bool, String> {
        let tokens = self.opening(system);
        let known = self.cached.iter().zip(&tokens).take_while(|(a, b)| a == b).count();
        let end = tokens.len().min(known + most);
        self.read(pool, &tokens[..end], false)?;
        Ok(end < tokens.len())
    }

    /// Up to the end of the system turn: what follows is not known yet.
    fn opening(&self, system: &str) -> Vec<u32> {
        let mut tokens = self.prompt(system, core::iter::empty());
        let end = tokens.iter().rposition(|&t| t == self.turn).unwrap_or(0);
        tokens.truncate(end);
        tokens
    }

    /// The model's reply to `prompt`, at most `limit` tokens. `each` sees
    /// the text so far after every token and may end the reply. gen always
    /// takes the likeliest token: the same request gives the same screen.
    pub fn reply(&mut self, pool: &dyn Pool, prompt: &[u32], limit: usize, mut each: impl FnMut(&str) -> bool) -> Result<(String, Stop, Cost), String> {
        if prompt.is_empty() {
            return Err(String::from("an empty prompt"));
        }
        let read = self.read(pool, prompt, true)?;
        let mut cost = Cost { read, reused: prompt.len() - read, written: 0 };
        let mut bytes = Vec::new();
        let stop = loop {
            let next = likeliest(&self.state.logits);
            if next == self.turn_end || next == self.end {
                break Stop::Done;
            }
            self.tokenizer.decode(next, &mut bytes);
            cost.written += 1;
            // A character may still be incomplete: show what is whole.
            let whole = match core::str::from_utf8(&bytes) {
                Ok(text) => text,
                Err(e) => core::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or(""),
            };
            if !each(whole) {
                break Stop::Asked;
            }
            if cost.written >= limit || self.state.len >= self.model.context {
                break Stop::Limit;
            }
            self.model.forward(pool, self.cpu, &mut self.state, &[next], true)?;
            self.cached.push(next);
            pool.between();
        };
        Ok((String::from_utf8_lossy(&bytes).into_owned(), stop, cost))
    }

    /// What the model expects next, for comparing with other runtimes.
    pub fn logits(&self) -> &[f32] {
        &self.state.logits
    }
}

fn likeliest(logits: &[f32]) -> u32 {
    let mut best = 0;
    for (i, &l) in logits.iter().enumerate() {
        if l > logits[best] {
            best = i;
        }
    }
    best as u32
}
