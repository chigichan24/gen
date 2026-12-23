//! Gemma 4 (E2B and E4B): text, and what the ears (ears.rs) made of sound.
//!
//! Every layer is attention and a gated feed-forward net, plus an input of
//! its own that depends on the token (the per-layer embeddings). Most
//! layers look back 512 tokens, every fifth over the whole context. Only
//! the lower layers write a key/value cache; the upper ones read the cache
//! of the last lower layer of their kind. So for a token whose prediction
//! nobody needs, which is every token of a prompt but the last, the upper
//! layers are not computed at all.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::arena::Arena;
use crate::gguf::{Gguf, Kind, Tensor};
use crate::math;
use crate::pool::{Pool, Shared, share};
use crate::quant::{Cpu, Packed, multiply, unpack_row};

/// The most tokens computed at once.
pub const BATCH: usize = 32;
/// The longest conversation, in tokens.
pub const MAX_CONTEXT: usize = 4096;

struct Layer<'a> {
    /// Looks back `Model::window` tokens rather than over everything.
    windowed: bool,
    head: usize,
    ff: usize,
    q: Tensor<'a>,
    /// Keys and values, in the layers that have their own.
    kv: Option<(Tensor<'a>, Tensor<'a>, Vec<f32>)>,
    /// The layer whose cache this one reads.
    source: usize,
    out: Tensor<'a>,
    gate: Tensor<'a>,
    up: Tensor<'a>,
    down: Tensor<'a>,
    input_gate: Tensor<'a>,
    input_out: Tensor<'a>,
    q_norm: Vec<f32>,
    attention_norm: Vec<f32>,
    attention_post_norm: Vec<f32>,
    ff_norm: Vec<f32>,
    ff_post_norm: Vec<f32>,
    input_norm: Vec<f32>,
    scale: f32,
}

pub struct Model<'a> {
    pub vocabulary: usize,
    pub context: usize,
    dim: usize,
    per_layer: usize,
    heads: usize,
    kv_heads: usize,
    window: usize,
    eps: f32,
    softcap: f32,
    embedding: Tensor<'a>,
    layer_embedding: Tensor<'a>,
    layer_projection: Tensor<'a>,
    layer_projection_norm: Vec<f32>,
    output_norm: Vec<f32>,
    layers: Vec<Layer<'a>>,
    /// Layers below this have a cache.
    cached: usize,
    /// Rotations per position for windowed and for full attention:
    /// frequencies of `head / 2` pairs.
    frequencies: [Vec<f32>; 2],
}

/// Keys and values of one layer, `State::context` rows of each.
struct Cache<'a> {
    keys: &'a mut [f32],
    values: &'a mut [f32],
}

/// The memory of one conversation, and room to compute in.
pub struct State<'a> {
    caches: Vec<Cache<'a>>,
    /// Tokens in the cache, and the most it holds.
    pub len: usize,
    pub context: usize,
    packed: Packed,
    pub logits: Vec<f32>,
}

impl<'a> Model<'a> {
    /// The model in `file`, with a cache for `context` tokens.
    pub fn new(file: &Gguf<'a>, context: usize) -> Result<Model<'a>, String> {
        if file.text("general.architecture") != Some("gemma4") {
            return Err(String::from("not a Gemma 4 model"));
        }
        if context == 0 || context > MAX_CONTEXT {
            return Err(format!("a context of {context} tokens is not supported"));
        }
        let int = |key: &str| file.int(&format!("gemma4.{key}")).filter(|&v| v > 0).ok_or_else(|| format!("no {key} in the file"));
        let float = |key: &str| file.float(&format!("gemma4.{key}")).ok_or_else(|| format!("no {key} in the file"));
        let dim = int("embedding_length")?;
        let count = int("block_count")?;
        let per_layer = int("embedding_length_per_layer_input")?;
        let (heads, kv_heads) = (int("attention.head_count")?, int("attention.head_count_kv")?);
        let (full_head, window_head) = (int("attention.key_length")?, int("attention.key_length_swa")?);
        let cached = count.checked_sub(int("attention.shared_kv_layers")?).filter(|&c| c >= 2).ok_or("bad shared layers")?;
        let pattern = file.ints("gemma4.attention.sliding_window_pattern").filter(|p| p.len() == count).ok_or("no window pattern")?;
        if heads % kv_heads != 0 || full_head % 2 != 0 || window_head % 2 != 0 || count > 256 {
            return Err(String::from("bad head sizes"));
        }
        let vocabulary = file.texts("tokenizer.ggml.tokens").ok_or("no vocabulary")?.count;

        let packed = |name: &str, cols, rows| {
            let t = file.tensor(name, cols, rows)?;
            if t.kind != Kind::Q4_0 { Err(format!("{name} is not Q4_0")) } else { Ok(t) }
        };
        let mut layers = Vec::new();
        for i in 0..count {
            let name = |part: &str| format!("blk.{i}.{part}.weight");
            let windowed = pattern[i] != 0;
            let head = if windowed { window_head } else { full_head };
            let ff = match file.ints("gemma4.feed_forward_length") {
                Some(sizes) => usize::try_from(*sizes.get(i).ok_or("no feed-forward size")?).map_err(|_| "a bad size")?,
                None => int("feed_forward_length")?,
            };
            let norm = |part: &str| file.numbers(&name(part), dim, 1);
            let kv = if i < cached {
                Some((
                    packed(&name("attn_k"), dim, head * kv_heads)?,
                    packed(&name("attn_v"), dim, head * kv_heads)?,
                    file.numbers(&name("attn_k_norm"), head, 1)?,
                ))
            } else {
                None
            };
            let source = if i < cached { i } else { cached - if windowed { 2 } else { 1 } };
            if (pattern[source] != 0) != windowed {
                return Err(String::from("a layer would read the cache of the other kind"));
            }
            layers.push(Layer {
                windowed,
                head,
                ff,
                q: packed(&name("attn_q"), dim, head * heads)?,
                kv,
                source,
                out: packed(&name("attn_output"), head * heads, dim)?,
                gate: packed(&name("ffn_gate"), dim, ff)?,
                up: packed(&name("ffn_up"), dim, ff)?,
                down: packed(&name("ffn_down"), ff, dim)?,
                input_gate: packed(&name("inp_gate"), dim, per_layer)?,
                input_out: packed(&name("proj"), per_layer, dim)?,
                q_norm: file.numbers(&name("attn_q_norm"), head, 1)?,
                attention_norm: norm("attn_norm")?,
                attention_post_norm: norm("post_attention_norm")?,
                ff_norm: norm("ffn_norm")?,
                ff_post_norm: norm("post_ffw_norm")?,
                input_norm: norm("post_norm")?,
                scale: file.numbers(&name("layer_output_scale"), 1, 1)?[0],
            });
        }
        let frequencies = |head: usize, base: f32, factors: Option<Vec<f32>>| -> Vec<f32> {
            (0..head / 2)
                .map(|i| {
                    let f = 1.0 / libm::pow(base as f64, 2.0 * i as f64 / head as f64);
                    (f / factors.as_ref().map_or(1.0, |v| v[i] as f64)) as f32
                })
                .collect()
        };
        Ok(Model {
            vocabulary,
            context,
            dim,
            per_layer,
            heads,
            kv_heads,
            window: int("attention.sliding_window")?,
            eps: float("attention.layer_norm_rms_epsilon")?,
            softcap: float("final_logit_softcapping")?,
            embedding: packed("token_embd.weight", dim, vocabulary)?,
            layer_embedding: packed("per_layer_token_embd.weight", per_layer * count, vocabulary)?,
            layer_projection: packed("per_layer_model_proj.weight", dim, per_layer * count)?,
            layer_projection_norm: file.numbers("per_layer_proj_norm.weight", per_layer, 1)?,
            output_norm: file.numbers("output_norm.weight", dim, 1)?,
            layers,
            cached,
            frequencies: [
                frequencies(window_head, float("rope.freq_base_swa")?, None),
                frequencies(full_head, float("rope.freq_base")?, Some(file.numbers("rope_freqs.weight", full_head / 2, 1)?)),
            ],
        })
    }

    /// Memory for one conversation of at most `context` tokens.
    pub fn state(&self, arena: &mut Arena<'a>, context: usize) -> Result<State<'a>, String> {
        let context = context.min(self.context);
        let mut caches = Vec::new();
        for l in &self.layers[..self.cached] {
            let n = l.head * self.kv_heads * context;
            caches.push(Cache { keys: arena.floats(n)?, values: arena.floats(n)? });
        }
        Ok(State { caches, len: 0, context, packed: Packed::default(), logits: vec![0.0; self.vocabulary] })
    }

    /// The model caps its logits like this; the order stays the same.
    pub fn capped(&self, logit: f32) -> f32 {
        self.softcap * libm::tanhf(logit / self.softcap)
    }

    /// Append `tokens` (at most `BATCH`) to the conversation. With
    /// `predict`, `state.logits` then says what comes after the last one.
    pub fn forward(&self, pool: &dyn Pool, cpu: Cpu, state: &mut State, tokens: &[u32], predict: bool) -> Result<(), String> {
        if tokens.iter().any(|&t| t as usize >= self.vocabulary) {
            return Err(String::from("no such token"));
        }
        let dim = self.dim;
        let mut x = vec![0.0; tokens.len() * dim];
        for (x, &t) in x.chunks_mut(dim).zip(tokens) {
            unpack_row(Kind::Q4_0, self.embedding.row(t as usize), x);
            math::scale(x, libm::sqrtf(dim as f32));
        }
        self.compute(pool, cpu, state, tokens, x, predict)
    }

    /// Append what was heard, at most `BATCH` vectors of `width` values.
    pub fn forward_heard(&self, pool: &dyn Pool, cpu: Cpu, state: &mut State, heard: &[f32]) -> Result<(), String> {
        if heard.len() % self.dim != 0 {
            return Err(String::from("the ears belong to another model"));
        }
        // Where a layer looks up its own input for a token, sound counts
        // as padding: token 0.
        let tokens = vec![0; heard.len() / self.dim];
        self.compute(pool, cpu, state, &tokens, heard.to_vec(), false)
    }

    /// The length of a vector `forward_heard` takes.
    pub fn width(&self) -> usize {
        self.dim
    }

    fn compute(&self, pool: &dyn Pool, cpu: Cpu, state: &mut State, tokens: &[u32], mut x: Vec<f32>, predict: bool) -> Result<(), String> {
        let (mut n, dim, start) = (tokens.len(), self.dim, state.len);
        if n == 0 || n > BATCH || start + n > state.context {
            return Err(String::from("the conversation is longer than the model's memory"));
        }
        let count = self.layers.len();
        let mut inputs = self.layer_inputs(pool, cpu, state, tokens, &x);
        let mut position = start;
        let last = if predict { count } else { self.cached };
        for (i, layer) in self.layers[..last].iter().enumerate() {
            if i == self.cached && n > 1 {
                // From here on only the last token matters.
                x.drain(..(n - 1) * dim);
                inputs.drain(..(n - 1) * self.per_layer * count);
                position += n - 1;
                n = 1;
            }
            self.layer(pool, cpu, state, i, layer, &mut x, &inputs, position, n);
            pool.between();
        }
        state.len = start + tokens.len();
        if predict {
            let x = &mut x[(n - 1) * dim..];
            math::rms_norm(x, Some(&self.output_norm), self.eps);
            multiply(pool, cpu, &mut state.packed, &self.embedding, x, 1, &mut state.logits);
        }
        Ok(())
    }

    /// What each layer gets of each token besides the layer below:
    /// `per_layer` values, for every layer of the first token, then the
    /// second...
    fn layer_inputs(&self, pool: &dyn Pool, cpu: Cpu, state: &mut State, tokens: &[u32], x: &[f32]) -> Vec<f32> {
        let width = self.per_layer * self.layers.len();
        let mut projected = vec![0.0; tokens.len() * width];
        multiply(pool, cpu, &mut state.packed, &self.layer_projection, x, tokens.len(), &mut projected);
        let mut looked_up = vec![0.0; width];
        let half = core::f32::consts::FRAC_1_SQRT_2;
        let own = libm::sqrtf(self.per_layer as f32) * half;
        for (p, &t) in projected.chunks_mut(width).zip(tokens) {
            unpack_row(Kind::Q4_0, self.layer_embedding.row(t as usize), &mut looked_up);
            for (p, l) in p.chunks_mut(self.per_layer).zip(looked_up.chunks(self.per_layer)) {
                math::rms_norm(p, Some(&self.layer_projection_norm), self.eps * self.dim as f32);
                for (p, l) in p.iter_mut().zip(l) {
                    *p = *p * half + l * own;
                }
            }
        }
        projected
    }

    #[allow(clippy::too_many_arguments)]
    fn layer(&self, pool: &dyn Pool, cpu: Cpu, state: &mut State, index: usize, l: &Layer, x: &mut [f32], inputs: &[f32], position: usize, n: usize) {
        let dim = self.dim;
        let normed = |x: &[f32], weight: &[f32]| {
            let mut y = x.to_vec();
            y.chunks_mut(dim).for_each(|y| math::rms_norm(y, Some(weight), self.eps));
            y
        };
        // Attention.
        let y = normed(x, &l.attention_norm);
        let mut a = self.attention(pool, cpu, state, index, l, &y, position, n);
        for (x, a) in x.chunks_mut(dim).zip(a.chunks_mut(dim)) {
            math::rms_norm(a, Some(&l.attention_post_norm), self.eps);
            math::add_scaled(x, 1.0, a);
        }
        // Feed-forward: down(gelu(gate x) * up x).
        let y = normed(x, &l.ff_norm);
        let (mut gate, mut up) = (vec![0.0; n * l.ff], vec![0.0; n * l.ff]);
        multiply(pool, cpu, &mut state.packed, &l.gate, &y, n, &mut gate);
        multiply(pool, cpu, &mut state.packed, &l.up, &y, n, &mut up);
        {
            let gate = Shared::new(&mut gate);
            share(pool, n * l.ff, 2048, |r| {
                // SAFETY: the ranges `share` hands out do not overlap.
                let g = unsafe { gate.part(r.start, r.len()) };
                math::gelu(g);
                math::times(g, &up[r]);
            });
        }
        let mut y = vec![0.0; n * dim];
        multiply(pool, cpu, &mut state.packed, &l.down, &gate, n, &mut y);
        for (x, y) in x.chunks_mut(dim).zip(y.chunks_mut(dim)) {
            math::rms_norm(y, Some(&l.ff_post_norm), self.eps);
            math::add_scaled(x, 1.0, y);
        }
        // The layer's own input.
        let mut g = vec![0.0; n * self.per_layer];
        multiply(pool, cpu, &mut state.packed, &l.input_gate, x, n, &mut g);
        math::gelu(&mut g);
        let width = self.per_layer * self.layers.len();
        for (g, input) in g.chunks_mut(self.per_layer).zip(inputs.chunks(width)) {
            let input = &input[index * self.per_layer..(index + 1) * self.per_layer];
            math::times(g, input);
        }
        multiply(pool, cpu, &mut state.packed, &l.input_out, &g, n, &mut y);
        for (x, y) in x.chunks_mut(dim).zip(y.chunks_mut(dim)) {
            math::rms_norm(y, Some(&l.input_norm), self.eps);
            math::add_scaled(x, 1.0, y);
            math::scale(x, l.scale);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn attention(&self, pool: &dyn Pool, cpu: Cpu, state: &mut State, index: usize, l: &Layer, y: &[f32], position: usize, n: usize) -> Vec<f32> {
        let (head, heads, kv_heads) = (l.head, self.heads, self.kv_heads);
        let frequencies = &self.frequencies[!l.windowed as usize];
        let turns: Vec<Vec<(f32, f32)>> = (position..position + n)
            .map(|p| frequencies.iter().map(|f| libm::sincosf(p as f32 * f)).map(|(s, c)| (c, s)).collect())
            .collect();
        let mut q = vec![0.0; n * heads * head];
        multiply(pool, cpu, &mut state.packed, &l.q, y, n, &mut q);
        for (q, turn) in q.chunks_mut(heads * head).zip(&turns) {
            for q in q.chunks_mut(head) {
                math::rms_norm(q, Some(&l.q_norm), self.eps);
                rotate(q, turn);
            }
        }
        if let Some((k, v, k_norm)) = &l.kv {
            let width = kv_heads * head;
            let at = position * width..(position + n) * width;
            let cache = &mut state.caches[index];
            let (keys, values) = (&mut cache.keys[at.clone()], &mut cache.values[at]);
            multiply(pool, cpu, &mut state.packed, k, y, n, keys);
            multiply(pool, cpu, &mut state.packed, v, y, n, values);
            for (k, turn) in keys.chunks_mut(width).zip(&turns) {
                for k in k.chunks_mut(head) {
                    math::rms_norm(k, Some(k_norm), self.eps);
                    rotate(k, turn);
                }
            }
            values.chunks_mut(head).for_each(|v| math::rms_norm(v, None, self.eps));
        }
        let cache = &state.caches[l.source];
        let mut mixed = vec![0.0; n * heads * head];
        {
            let mixed = Shared::new(&mut mixed);
            let q = &q;
            share(pool, n * heads, 1, |r| {
                // On the stack: gen's other cores have no heap.
                let mut room = [0.0f32; MAX_CONTEXT];
                for job in r {
                    let (token, h) = (job / heads, job % heads);
                    let q = &q[job * head..(job + 1) * head];
                    let end = position + token + 1;
                    let begin = if l.windowed { end.saturating_sub(self.window) } else { 0 };
                    let kv_head = h / (heads / kv_heads);
                    let row = |p: usize| (p * kv_heads + kv_head) * head..(p * kv_heads + kv_head + 1) * head;
                    let weights = &mut room[..end - begin];
                    for (w, p) in weights.iter_mut().zip(begin..end) {
                        *w = math::dot(q, &cache.keys[row(p)]);
                    }
                    math::softmax(weights);
                    // SAFETY: one job, one part.
                    let out = unsafe { mixed.part(job * head, head) };
                    for (p, &w) in (begin..end).zip(weights.iter()) {
                        math::add_scaled(out, w, &cache.values[row(p)]);
                    }
                }
            });
        }
        let mut out = vec![0.0; n * self.dim];
        multiply(pool, cpu, &mut state.packed, &l.out, &mixed, n, &mut out);
        out
    }
}

/// Turn each pair (x[i], x[i + half]) by its angle.
fn rotate(x: &mut [f32], turn: &[(f32, f32)]) {
    let (a, b) = x.split_at_mut(turn.len());
    for ((a, b), (c, s)) in a.iter_mut().zip(b).zip(turn) {
        (*a, *b) = (*a * c - *b * s, *a * s + *b * c);
    }
}
