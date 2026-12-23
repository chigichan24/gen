//! Hearing: Gemma 4's own audio encoder, which turns speech into the same
//! kind of vectors as tokens, 25 a second.
//!
//! Every part of it looks only back (a frame sees at most the 12 before
//! it), so gen runs it while the user is still speaking and keeps what the
//! next piece needs in a `Hearing`: how the sound was cut does not change
//! what is heard. The steps, after llama.cpp (tools/mtmd/models/gemma4a.cpp):
//!
//! ```text
//! 16 kHz samples -> 100 spectra a second, 128 bands (`Spectra`)
//!   -> two strided convolutions, 25 frames a second
//!   -> 12 layers: half feed-forward, attention, convolution, half feed-forward
//!   -> the language model's width
//! ```
//!
//! The weights are a GGUF file of their own (tools/ears.py), the matrices in
//! `Q4_0` like the language model's.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::f64::consts::PI;

use crate::gguf::{Gguf, Kind, Tensor};
use crate::math;
use crate::model::BATCH;
use crate::pool::{Pool, Shared, share};
use crate::quant::{Cpu, Packed, multiply};

pub const RATE: usize = 16_000;
/// Samples from one spectrum to the next, and samples in one.
const HOP: usize = 160;
const WINDOW: usize = 320;
const FFT: usize = 512;
const BANDS: usize = 128;
/// Samples for one vector the language model reads.
pub const SAMPLES_PER_FRAME: usize = 4 * HOP;

/// Frames a frame's attention sees, itself among them.
const REACH: usize = 12;
/// Taps of the convolution over time.
const TAPS: usize = 5;
const EPS: f32 = 1e-6;

/// Sound to logarithms of band energies.
struct Spectra {
    window: Vec<f32>,
    /// e^(-2 pi i k / FFT), as (cos, sin).
    turns: Vec<(f32, f32)>,
    /// For each band the first bin it covers, and the weights from there.
    bands: Vec<(usize, Vec<f32>)>,
}

impl Spectra {
    fn new() -> Spectra {
        let mel = |hz: f64| 2595.0 * libm::log10(1.0 + hz / 700.0);
        let hz = |mel: f64| 700.0 * (libm::pow(10.0, mel / 2595.0) - 1.0);
        let top = mel(RATE as f64 / 2.0);
        let edge = |i: usize| hz(top * i as f64 / (BANDS + 1) as f64);
        let bands = (0..BANDS)
            .map(|b| {
                let (left, center, right) = (edge(b), edge(b + 1), edge(b + 2));
                let weight = |bin: usize| {
                    let f = bin as f64 * RATE as f64 / FFT as f64;
                    let w = if f <= center { (f - left) / (center - left) } else { (right - f) / (right - center) };
                    w.max(0.0) as f32
                };
                let mut bins = (0..=FFT / 2).filter(|&k| weight(k) > 0.0);
                match (bins.next(), bins.next_back()) {
                    (Some(a), Some(z)) => (a, (a..=z).map(weight).collect()),
                    (Some(a), None) => (a, vec![weight(a)]),
                    _ => (0, Vec::new()),
                }
            })
            .collect();
        Spectra {
            window: (0..WINDOW).map(|i| (0.5 - 0.5 * libm::cos(2.0 * PI * i as f64 / WINDOW as f64)) as f32).collect(),
            turns: (0..FFT / 2)
                .map(|k| libm::sincos(-2.0 * PI * k as f64 / FFT as f64))
                .map(|(s, c)| (c as f32, s as f32))
                .collect(),
            bands,
        }
    }

    /// The bands of `WINDOW` samples.
    fn of(&self, samples: &[f32], out: &mut [f32]) {
        let mut x = [(0.0f32, 0.0f32); FFT];
        for (i, (s, w)) in samples.iter().zip(&self.window).enumerate() {
            x[i.reverse_bits() >> (usize::BITS - FFT.trailing_zeros())].0 = s * w;
        }
        let mut half = 1;
        while half < FFT {
            for block in x.chunks_exact_mut(2 * half) {
                let (a, b) = block.split_at_mut(half);
                for (i, (a, b)) in a.iter_mut().zip(b).enumerate() {
                    let (c, s) = self.turns[i * (FFT / 2 / half)];
                    let t = (b.0 * c - b.1 * s, b.0 * s + b.1 * c);
                    (*a, *b) = ((a.0 + t.0, a.1 + t.1), (a.0 - t.0, a.1 - t.1));
                }
            }
            half *= 2;
        }
        for ((first, weights), out) in self.bands.iter().zip(out) {
            let sum: f32 = weights.iter().zip(&x[*first..]).map(|(w, (re, im))| w * libm::sqrtf(re * re + im * im)).sum();
            *out = libm::logf(sum.max(0.001));
        }
    }
}

/// A matrix whose inputs and outputs were kept within bounds in training.
struct Bounded<'a> {
    weights: Tensor<'a>,
    input: (f32, f32),
    output: (f32, f32),
}

struct FeedForward<'a> {
    norm: Vec<f32>,
    up: Bounded<'a>,
    down: Bounded<'a>,
    post_norm: Vec<f32>,
}

struct Layer<'a> {
    before: FeedForward<'a>,
    attention_norm: Vec<f32>,
    q: Bounded<'a>,
    k: Bounded<'a>,
    v: Bounded<'a>,
    /// What a key gets added for being 0, 1, 2... frames back.
    distance: Vec<f32>,
    /// Factors on each value of a head's query.
    q_scale: Vec<f32>,
    out: Bounded<'a>,
    attention_post_norm: Vec<f32>,
    conv_norm: Vec<f32>,
    conv_in: Bounded<'a>,
    /// `TAPS` rows, the oldest frame's first, of a factor per channel.
    conv: Vec<f32>,
    conv_mid_norm: Vec<f32>,
    conv_out: Bounded<'a>,
    after: FeedForward<'a>,
    norm: Vec<f32>,
}

/// 3 x 3, every second row and column.
struct Strided {
    inputs: usize,
    outputs: usize,
    /// `[output][input][time][band]`
    weights: Vec<f32>,
    norm: Vec<f32>,
}

pub struct Ears<'a> {
    spectra: Spectra,
    strided: [Strided; 2],
    dim: usize,
    heads: usize,
    /// Of the vectors that come out: the language model's.
    pub width: usize,
    input: Tensor<'a>,
    layers: Vec<Layer<'a>>,
    out: Tensor<'a>,
    out_bias: Vec<f32>,
    projection: Tensor<'a>,
}

/// What the ears remember between two pieces of sound.
pub struct Hearing {
    /// Samples no spectrum has used up, after half a window of silence.
    samples: Vec<f32>,
    /// Rows waiting for the one after them, of each strided convolution.
    rows: [Rows; 2],
    layers: Vec<Past>,
    packed: Packed,
}

#[derive(Default)]
struct Rows {
    waiting: Vec<Vec<f32>>,
}

#[derive(Default)]
struct Past {
    keys: Vec<f32>,
    values: Vec<f32>,
    /// Inputs of the convolution over time.
    conv: Vec<f32>,
}

impl<'a> Ears<'a> {
    pub fn new(file: &Gguf<'a>) -> Result<Ears<'a>, String> {
        if file.text("clip.audio.projector_type") != Some("gemma4a") {
            return Err(String::from("not Gemma 4's audio encoder"));
        }
        let int = |key: &str| file.int(&format!("clip.audio.{key}")).filter(|&v| v > 0).ok_or_else(|| format!("no {key} in the file"));
        let (dim, ff, count) = (int("embedding_length")?, int("feed_forward_length")?, int("block_count")?);
        let (heads, width) = (int("attention.head_count")?, int("projection_dim")?);
        if int("num_mel_bins")? != BANDS || dim % heads != 0 || dim % 2 != 0 || count > 256 {
            return Err(String::from("an audio encoder of another shape"));
        }
        let packed = |name: &str, cols, rows| {
            let t = file.tensor(name, cols, rows)?;
            if t.kind != Kind::Q4_0 { Err(format!("{name} is not Q4_0")) } else { Ok(t) }
        };
        let bounded = |name: String, cols, rows| -> Result<Bounded<'a>, String> {
            let bound = |which: &str| file.numbers(&format!("{name}.{which}"), 1, 1).map(|v| v[0]);
            Ok(Bounded {
                weights: packed(&format!("{name}.weight"), cols, rows)?,
                input: (bound("input_min")?, bound("input_max")?),
                output: (bound("output_min")?, bound("output_max")?),
            })
        };
        let mut layers = Vec::new();
        let head = dim / heads;
        for i in 0..count {
            let name = |part: &str| format!("a.blk.{i}.{part}");
            let norm = |part: &str| file.numbers(&name(&format!("{part}.weight")), dim, 1);
            let feed_forward = |which: &str| -> Result<FeedForward<'a>, String> {
                Ok(FeedForward {
                    norm: norm(&format!("ffn_norm{which}"))?,
                    up: bounded(name(&format!("ffn_up{which}")), dim, ff)?,
                    down: bounded(name(&format!("ffn_down{which}")), ff, dim)?,
                    post_norm: norm(&format!("ffn_post_norm{which}"))?,
                })
            };
            let by_channel = file.numbers(&name("conv_dw.weight"), TAPS, dim)?;
            let scale = 1.0 / libm::sqrtf(head as f32) / core::f32::consts::LN_2;
            layers.push(Layer {
                before: feed_forward("")?,
                attention_norm: norm("attn_pre_norm")?,
                q: bounded(name("attn_q"), dim, dim)?,
                k: bounded(name("attn_k"), dim, dim)?,
                v: bounded(name("attn_v"), dim, dim)?,
                distance: distances(&packed(&name("attn_k_rel.weight"), dim, dim)?, dim),
                q_scale: file.numbers(&name("per_dim_scale.weight"), head, 1)?.iter().map(|s| s * scale).collect(),
                out: bounded(name("attn_out"), dim, dim)?,
                attention_post_norm: norm("attn_post_norm")?,
                // The file has these two names the other way round.
                conv_norm: norm("conv_norm")?,
                conv_mid_norm: norm("norm_conv")?,
                conv_in: bounded(name("conv_pw1"), dim, 2 * dim)?,
                conv: (0..TAPS).flat_map(|t| by_channel.iter().skip(t).step_by(TAPS).copied()).collect(),
                conv_out: bounded(name("conv_pw2"), dim, dim)?,
                after: feed_forward("_1")?,
                norm: norm("ln2")?,
            });
        }
        // The second one's channels times the bands left are one frame.
        let (first, second) = (128, dim / (BANDS / 4));
        let strided = |i: usize, inputs: usize, outputs: usize| -> Result<Strided, String> {
            Ok(Strided {
                inputs,
                outputs,
                weights: file.numbers(&format!("a.conv1d.{i}.weight"), 3, 3 * inputs * outputs)?,
                norm: file.numbers(&format!("a.conv1d.{i}.norm.weight"), outputs, 1)?,
            })
        };
        Ok(Ears {
            spectra: Spectra::new(),
            strided: [strided(0, 1, first)?, strided(1, first, second)?],
            dim,
            heads,
            width,
            input: packed("a.input_projection.weight", dim, dim)?,
            layers,
            out: packed("a.pre_encode.out.weight", dim, width)?,
            out_bias: file.numbers("a.pre_encode.out.bias", width, 1)?,
            projection: packed("mm.a.input_projection.weight", width, width)?,
        })
    }

    /// Nothing heard yet.
    pub fn start(&self) -> Hearing {
        Hearing {
            samples: vec![0.0; WINDOW / 2],
            rows: Default::default(),
            layers: self.layers.iter().map(|_| Past::default()).collect(),
            packed: Packed::default(),
        }
    }

    /// Hear `samples` (16 kHz) after what `h` heard. Returns the vectors
    /// that are finished, `width` values each; `last` says that no more
    /// sound follows, which finishes the rest.
    pub fn hear(&self, pool: &dyn Pool, cpu: Cpu, h: &mut Hearing, samples: &[i16], last: bool) -> Vec<f32> {
        h.samples.extend(samples.iter().map(|&s| s as f32 / 32768.0));
        let mut frames = Vec::new();
        let mut used = 0;
        // One sample more than the window: so the model was trained.
        while h.samples.len() > used + WINDOW {
            let mut row = vec![0.0; BANDS];
            self.spectra.of(&h.samples[used..used + WINDOW], &mut row);
            used += HOP;
            if let Some(row) = h.rows[0].next(&self.strided[0], pool, Some(row))
                && let Some(row) = h.rows[1].next(&self.strided[1], pool, Some(row))
            {
                frames.extend(row);
            }
        }
        h.samples.drain(..used);
        if last {
            // The rows after the end are zeros.
            if let Some(row) = h.rows[0].next(&self.strided[0], pool, None)
                && let Some(row) = h.rows[1].next(&self.strided[1], pool, Some(row))
            {
                frames.extend(row);
            }
            if let Some(row) = h.rows[1].next(&self.strided[1], pool, None) {
                frames.extend(row);
            }
        }
        let mut out = Vec::new();
        for part in frames.chunks(BATCH * self.dim) {
            out.extend(self.frames(pool, cpu, h, part));
        }
        out
    }

    fn frames(&self, pool: &dyn Pool, cpu: Cpu, h: &mut Hearing, frames: &[f32]) -> Vec<f32> {
        let n = frames.len() / self.dim;
        let packed = &mut h.packed;
        let mut x = vec![0.0; frames.len()];
        multiply(pool, cpu, packed, &self.input, frames, n, &mut x);
        for (l, past) in self.layers.iter().zip(&mut h.layers) {
            self.feed_forward(pool, cpu, packed, &l.before, &mut x);
            self.attention(pool, cpu, packed, l, past, &mut x);
            self.convolution(pool, cpu, packed, l, past, &mut x);
            self.feed_forward(pool, cpu, packed, &l.after, &mut x);
            norm(&mut x, &l.norm);
            pool.between();
        }
        let mut y = vec![0.0; n * self.width];
        multiply(pool, cpu, packed, &self.out, &x, n, &mut y);
        for y in y.chunks_mut(self.width) {
            math::add_scaled(y, 1.0, &self.out_bias);
            math::rms_norm(y, None, EPS);
        }
        let mut out = vec![0.0; n * self.width];
        multiply(pool, cpu, packed, &self.projection, &y, n, &mut out);
        out
    }

    fn feed_forward(&self, pool: &dyn Pool, cpu: Cpu, packed: &mut Packed, f: &FeedForward, x: &mut [f32]) {
        let mut y = normed(x, &f.norm);
        let mut wide = f.up.times(pool, cpu, packed, &mut y);
        {
            let (n, wide) = (wide.len(), Shared::new(&mut wide));
            // SAFETY: the ranges `share` hands out do not overlap.
            share(pool, n, 4096, |r| math::silu(unsafe { wide.part(r.start, r.len()) }));
        }
        let mut y = f.down.times(pool, cpu, packed, &mut wide);
        norm(&mut y, &f.post_norm);
        math::add_scaled(x, 0.5, &y);
    }

    fn attention(&self, pool: &dyn Pool, cpu: Cpu, packed: &mut Packed, l: &Layer, past: &mut Past, x: &mut [f32]) {
        let (dim, n, head) = (self.dim, x.len() / self.dim, self.dim / self.heads);
        let mut y = normed(x, &l.attention_norm);
        let mut q = l.q.times(pool, cpu, packed, &mut y);
        q.chunks_mut(head).for_each(|q| math::times(q, &l.q_scale));
        let mut k = l.k.times(pool, cpu, packed, &mut y);
        // log2(1 + e)
        math::scale(&mut k, 1.894_636_4);
        past.keys.extend(&k);
        past.values.extend(l.v.times(pool, cpu, packed, &mut y));
        let before = past.keys.len() / dim - n;
        let mut mixed = vec![0.0; n * dim];
        {
            let mixed = Shared::new(&mut mixed);
            let (q, past) = (&q, &*past);
            share(pool, n * self.heads, 4, |jobs| {
                for job in jobs {
                    let (frame, at) = (job / self.heads, job % self.heads * head);
                    let part = |rows: &'_ [f32], row: usize| -> *const [f32] { &rows[row * dim + at..][..head] };
                    // SAFETY: `part` points into slices that outlive this.
                    let part = |rows, row| unsafe { &*part(rows, row) };
                    let q = part(q, frame);
                    let mut weights = [0.0; REACH];
                    let reach = REACH.min(before + frame + 1);
                    for (back, w) in weights[..reach].iter_mut().enumerate() {
                        let score = math::dot(q, part(&past.keys, before + frame - back)) + math::dot(q, part(&l.distance, back));
                        *w = 50.0 * libm::tanhf(score / 50.0);
                    }
                    math::softmax(&mut weights[..reach]);
                    // SAFETY: one job, one part.
                    let out = unsafe { mixed.part(frame * dim + at, head) };
                    for (back, &w) in weights[..reach].iter().enumerate() {
                        math::add_scaled(out, w, part(&past.values, before + frame - back));
                    }
                }
            });
        }
        forget(&mut past.keys, (REACH - 1) * dim);
        forget(&mut past.values, (REACH - 1) * dim);
        let mut y = l.out.times(pool, cpu, packed, &mut mixed);
        norm(&mut y, &l.attention_post_norm);
        math::add_scaled(x, 1.0, &y);
    }

    fn convolution(&self, pool: &dyn Pool, cpu: Cpu, packed: &mut Packed, l: &Layer, past: &mut Past, x: &mut [f32]) {
        let dim = self.dim;
        let mut y = normed(x, &l.conv_norm);
        let mut pairs = l.conv_in.times(pool, cpu, packed, &mut y);
        if past.conv.is_empty() {
            past.conv.resize((TAPS - 1) * dim, 0.0);
        }
        for pair in pairs.chunks_mut(2 * dim) {
            let (value, gate) = pair.split_at_mut(dim);
            math::sigmoid(gate);
            math::times(value, gate);
            past.conv.extend_from_slice(value);
        }
        y.fill(0.0);
        for (i, y) in y.chunks_mut(dim).enumerate() {
            for (row, taps) in past.conv[i * dim..].chunks(dim).zip(l.conv.chunks(dim)) {
                math::add_product(y, row, taps);
            }
        }
        forget(&mut past.conv, (TAPS - 1) * dim);
        norm(&mut y, &l.conv_mid_norm);
        math::silu(&mut y);
        let y = l.conv_out.times(pool, cpu, packed, &mut y);
        math::add_scaled(x, 1.0, &y);
    }
}

impl Bounded<'_> {
    /// `x`, brought within the bounds, times the matrix.
    fn times(&self, pool: &dyn Pool, cpu: Cpu, packed: &mut Packed, x: &mut [f32]) -> Vec<f32> {
        let n = x.len() / self.weights.cols;
        // q, k and v have the same input and the same bounds on it.
        math::clamp(x, self.input.0, self.input.1);
        let mut out = vec![0.0; n * self.weights.rows];
        multiply(pool, cpu, packed, &self.weights, x, n, &mut out);
        math::clamp(&mut out, self.output.0, self.output.1);
        out
    }
}

impl Rows {
    /// Take the next row (`None`: the sound is over) and return a row of
    /// the convolution if it has all it needs. Its row `i` needs the rows
    /// `2i - 1`, `2i` and `2i + 1`; those outside the sound are zeros.
    fn next(&mut self, c: &Strided, pool: &dyn Pool, row: Option<Vec<f32>>) -> Option<Vec<f32>> {
        let over = row.is_none();
        if self.waiting.is_empty() {
            // Before the first row.
            self.waiting.push(Vec::new());
        }
        self.waiting.extend(row);
        if self.waiting.len() < if over { 2 } else { 3 } {
            return None;
        }
        let empty = Vec::new();
        let rows = [&self.waiting[0], &self.waiting[1], self.waiting.get(2).unwrap_or(&empty)];
        let out = c.row(pool, rows);
        self.waiting.drain(..2);
        Some(out)
    }
}

impl Strided {
    /// One row from three; each has `inputs` values for every band, an
    /// empty one is zeros.
    fn row(&self, pool: &dyn Pool, rows: [&Vec<f32>; 3]) -> Vec<f32> {
        let (inputs, outputs) = (self.inputs, self.outputs);
        let bands = rows[1].len() / inputs;
        let mut out = vec![0.0; bands / 2 * outputs];
        let shared = Shared::new(&mut out);
        share(pool, bands / 2, 4, |range| {
            for band in range {
                // SAFETY: one band, one part.
                let out = unsafe { shared.part(band * outputs, outputs) };
                for (t, row) in rows.iter().enumerate().filter(|(_, r)| !r.is_empty()) {
                    for b in 0..3 {
                        // Bands 2i - 1, 2i, 2i + 1.
                        let Some(from) = (2 * band + b).checked_sub(1).filter(|&f| f < bands) else { continue };
                        let x = &row[from * inputs..(from + 1) * inputs];
                        for (o, out) in out.iter_mut().enumerate() {
                            let weights = self.weights[o * inputs * 9 + t * 3 + b..].iter().step_by(9);
                            *out += x.iter().zip(weights).map(|(x, w)| x * w).sum::<f32>();
                        }
                    }
                }
                let mean = out.iter().sum::<f32>() / outputs as f32;
                out.iter_mut().for_each(|v| *v -= mean);
                math::rms_norm(out, Some(&self.norm), EPS);
                out.iter_mut().for_each(|v| *v = v.max(0.0));
            }
        });
        out
    }
}

/// `weights` times the pattern that stands for each distance.
fn distances(weights: &Tensor, dim: usize) -> Vec<f32> {
    let half = dim / 2;
    let step = libm::log(10000.0) / (half - 1) as f64;
    let mut row = vec![0.0; dim];
    let mut out = vec![0.0; REACH * dim];
    let patterns: Vec<Vec<f32>> = (0..REACH)
        .map(|back| {
            let angle = |i: usize| back as f64 * libm::exp(-(i as f64) * step);
            (0..half).map(|i| libm::sin(angle(i)) as f32).chain((0..half).map(|i| libm::cos(angle(i)) as f32)).collect()
        })
        .collect();
    for i in 0..dim {
        crate::quant::unpack_row(weights.kind, weights.row(i), &mut row);
        for (back, pattern) in patterns.iter().enumerate() {
            out[back * dim + i] = math::dot(&row, pattern);
        }
    }
    out
}

fn norm(x: &mut [f32], weight: &[f32]) {
    x.chunks_mut(weight.len()).for_each(|x| math::rms_norm(x, Some(weight), EPS));
}

fn normed(x: &[f32], weight: &[f32]) -> Vec<f32> {
    let mut y = x.to_vec();
    norm(&mut y, weight);
    y
}

/// Keep only the last `keep` values.
fn forget(rows: &mut Vec<f32>, keep: usize) {
    rows.drain(..rows.len().saturating_sub(keep));
}
