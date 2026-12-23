//! A language model that runs inside gen, on the device's own cores.
//!
//! It reads a GGUF file in place (the weights are never copied) and runs
//! one architecture, Gemma 4 E2B/E4B, chosen because it is made for phones:
//! half of its weights are per-layer embeddings that are looked up rather
//! than multiplied, and its upper layers keep no cache of their own, so a
//! prompt only runs through the lower ones. There is no operating system
//! under it: memory for the cache comes from the caller as one block, and
//! cores from a `Pool`.
//!
//! What it computes follows llama.cpp, whose file format this is; the
//! `run` example prints token ids and logits to compare the two (docs/llm.md).

#![no_std]

extern crate alloc;

pub mod arena;
pub mod ears;
pub mod gguf;
pub mod math;
pub mod model;
pub mod pool;
pub mod quant;
pub mod session;
mod simd;
pub mod tokenizer;

pub use arena::Arena;
pub use ears::Ears;
pub use gguf::Gguf;
pub use model::Model;
pub use pool::{OneCore, Pool};
pub use session::{Session, Stop};
pub use tokenizer::Tokenizer;
