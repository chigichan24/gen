//! Multiplying packed weights with vectors.
//!
//! A vector is first rounded to 8 bits, 32 values to a scale (`Packed`);
//! its product with a row of 4-bit weights is then integer arithmetic with
//! one float multiplication per 32 values. With the i8mm extension two rows
//! and two vectors are multiplied at once, which makes prompts fast; with
//! dotprod, one row and one vector.

use alloc::vec::Vec;

use crate::gguf::{Kind, Tensor};
use crate::math::half_to_f32;
use crate::pool::{Pool, Shared, share};
use crate::simd::V;

const N: usize = 32;
const ROW_BLOCK: usize = 18;

/// What the cores can do. gen reads it from the ID registers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cpu {
    pub dotprod: bool,
    pub i8mm: bool,
}

/// `count` vectors of `len` values, rounded to 8 bits.
#[derive(Default)]
pub struct Packed {
    len: usize,
    values: Vec<i8>,
    scales: Vec<f32>,
}

impl Packed {
    /// Room for `count` vectors, kept between uses.
    fn reset(&mut self, len: usize, count: usize) {
        assert!(len % N == 0);
        self.len = len;
        self.values.resize(len * count, 0);
        self.scales.resize(len / N * count, 0.0);
    }

    fn vector(&self, i: usize) -> (&[i8], &[f32]) {
        let blocks = self.len / N;
        (&self.values[i * self.len..(i + 1) * self.len], &self.scales[i * blocks..(i + 1) * blocks])
    }
}

fn pack(x: &[f32], values: &mut [i8], scales: &mut [f32]) {
    for ((x, v), s) in x.chunks_exact(N).zip(values.chunks_exact_mut(N)).zip(scales) {
        // SAFETY: 32 values are there, and 32 bytes for them.
        let x: [V; N / 4] = core::array::from_fn(|i| unsafe { V::load(x.as_ptr().add(4 * i)) });
        let max = x[1..].iter().fold(x[0].abs(), |m, x| m.max(x.abs())).largest();
        *s = max / 127.0;
        let k = V::all(if max > 0.0 { 127.0 / max } else { 0.0 });
        // Round to nearest: in this range, adding 1.5 * 2^23 leaves the
        // integer in the low bits.
        let x = x.map(|x| V::all(12_582_912.0).plus(x, k));
        for (i, x) in x.chunks_exact(4).enumerate() {
            unsafe { V::store_low_bytes([x[0], x[1], x[2], x[3]], v.as_mut_ptr().add(16 * i)) };
        }
    }
}

/// A row of weights as numbers.
pub fn unpack_row(kind: Kind, row: &[u8], out: &mut [f32]) {
    match kind {
        Kind::F32 => {
            for (b, o) in row.chunks_exact(4).zip(out) {
                *o = f32::from_le_bytes(b.try_into().unwrap());
            }
        }
        Kind::Q4_0 => {
            for (b, o) in row.chunks_exact(ROW_BLOCK).zip(out.chunks_exact_mut(N)) {
                let d = half_to_f32(u16::from_le_bytes([b[0], b[1]]));
                for i in 0..N / 2 {
                    o[i] = d * ((b[2 + i] & 15) as i32 - 8) as f32;
                    o[i + N / 2] = d * ((b[2 + i] >> 4) as i32 - 8) as f32;
                }
            }
        }
    }
}

fn dot_plain(row: &[u8], values: &[i8], scales: &[f32]) -> f32 {
    let mut sum = 0.0;
    for ((b, v), s) in row.chunks_exact(ROW_BLOCK).zip(values.chunks_exact(N)).zip(scales) {
        let mut total = 0i32;
        for i in 0..N / 2 {
            total += ((b[2 + i] & 15) as i32 - 8) * v[i] as i32;
            total += ((b[2 + i] >> 4) as i32 - 8) * v[i + N / 2] as i32;
        }
        sum += half_to_f32(u16::from_le_bytes([b[0], b[1]])) * s * total as f32;
    }
    sum
}

#[cfg(target_arch = "aarch64")]
mod arm {
    use super::{N, ROW_BLOCK};
    use crate::math::half_to_f32;
    use crate::simd::load_bytes;
    use core::arch::aarch64::*;
    use core::arch::asm;

    /// # Safety
    /// `block` is a block of a row, at an even address.
    #[inline(always)]
    unsafe fn scale_of(block: *const u8) -> f32 {
        // SAFETY: the block is 18 bytes, the scale the first two.
        half_to_f32(unsafe { block.cast::<u16>().read() })
    }

    /// One row, one vector.
    #[target_feature(enable = "dotprod")]
    pub fn dot(row: &[u8], values: &[i8], scales: &[f32]) -> f32 {
        let blocks = scales.len();
        assert!(row.as_ptr().cast::<u16>().is_aligned());
        assert!(row.len() == blocks * ROW_BLOCK && values.len() == blocks * N);
        // SAFETY: every load is inside the lengths checked above.
        unsafe {
            let (low, eight) = (vdupq_n_u8(15), vdupq_n_s8(8));
            let block = |sum: float32x4_t, i: usize| {
                let b = row.as_ptr().add(i * ROW_BLOCK);
                let v = values.as_ptr().add(i * N).cast::<u8>();
                let q = load_bytes(b.add(2));
                let q0 = vsubq_s8(vreinterpretq_s8_u8(vandq_u8(q, low)), eight);
                let q1 = vsubq_s8(vreinterpretq_s8_u8(vshrq_n_u8::<4>(q)), eight);
                let t = sdot(vdupq_n_s32(0), q0, vreinterpretq_s8_u8(load_bytes(v)));
                let t = sdot(t, q1, vreinterpretq_s8_u8(load_bytes(v.add(16))));
                vfmaq_n_f32(sum, vcvtq_f32_s32(t), scale_of(b) * *scales.get_unchecked(i))
            };
            // Four sums, so that no addition waits for the one before.
            let mut sum = [vdupq_n_f32(0.0); 4];
            for i in (0..blocks & !3).step_by(4) {
                sum = [block(sum[0], i), block(sum[1], i + 1), block(sum[2], i + 2), block(sum[3], i + 3)];
            }
            for i in blocks & !3..blocks {
                sum[0] = block(sum[0], i);
            }
            sum[0] = vaddq_f32(sum[0], sum[2]);
            sum[1] = vaddq_f32(sum[1], sum[3]);
            vaddvq_f32(vaddq_f32(sum[0], sum[1]))
        }
    }

    /// Two rows, two vectors: [r0 v0, r0 v1, r1 v0, r1 v1].
    #[target_feature(enable = "dotprod,i8mm")]
    pub fn dot_2x2(rows: [&[u8]; 2], v0: (&[i8], &[f32]), v1: (&[i8], &[f32])) -> [f32; 4] {
        let blocks = v0.1.len();
        assert!(rows.iter().all(|r| r.len() == blocks * ROW_BLOCK && r.as_ptr().cast::<u16>().is_aligned()));
        assert!(v0.0.len() == blocks * N && v1.0.len() == blocks * N && v1.1.len() == blocks);
        // SAFETY: every load is inside the lengths checked above.
        unsafe {
            let (low, eight) = (vdupq_n_u8(15), vdupq_n_s8(8));
            let mut sum = vdupq_n_f32(0.0);
            for i in 0..blocks {
                let b0 = rows[0].as_ptr().add(i * ROW_BLOCK);
                let b1 = rows[1].as_ptr().add(i * ROW_BLOCK);
                let (q0, q1) = (load_bytes(b0.add(2)), load_bytes(b1.add(2)));
                let mut t = vdupq_n_s32(0);
                for half in 0..2 {
                    let unpack = |q| {
                        let n = if half == 0 { vandq_u8(q, low) } else { vshrq_n_u8::<4>(q) };
                        vreinterpretq_s64_s8(vsubq_s8(vreinterpretq_s8_u8(n), eight))
                    };
                    let (r0, r1) = (unpack(q0), unpack(q1));
                    let x0 = vreinterpretq_s64_u8(load_bytes(v0.0.as_ptr().add(i * N + half * 16).cast()));
                    let x1 = vreinterpretq_s64_u8(load_bytes(v1.0.as_ptr().add(i * N + half * 16).cast()));
                    t = mmla(t, vzip1q_s64(r0, r1), vzip1q_s64(x0, x1));
                    t = mmla(t, vzip2q_s64(r0, r1), vzip2q_s64(x0, x1));
                }
                let (s0, s1) = (scale_of(b0), scale_of(b1));
                let (a0, a1) = (v0.1[i], v1.1[i]);
                // [s0 s0 s1 s1] * [a0 a1 a0 a1]
                let k = vmulq_f32(vcombine_f32(vdup_n_f32(s0), vdup_n_f32(s1)), vreinterpretq_f32_u64(vdupq_n_u64(a0.to_bits() as u64 | (a1.to_bits() as u64) << 32)));
                sum = vfmaq_f32(sum, vcvtq_f32_s32(t), k);
            }
            let mut out = [0.0; 4];
            vst1q_f32(out.as_mut_ptr(), sum);
            out
        }
    }

    /// SDOT; Rust's own name for it is not stable in every version gen is
    /// built with.
    #[target_feature(enable = "dotprod")]
    #[inline]
    fn sdot(sum: int32x4_t, a: int8x16_t, b: int8x16_t) -> int32x4_t {
        let mut out = sum;
        // SAFETY: only registers; the caller has dotprod.
        unsafe {
            asm!(".arch_extension dotprod", "sdot {o:v}.4s, {a:v}.16b, {b:v}.16b", o = inout(vreg) out, a = in(vreg) a, b = in(vreg) b,
                options(pure, nomem, nostack))
        };
        out
    }

    /// SMMLA; Rust's own name for it is not stable yet.
    #[target_feature(enable = "i8mm")]
    #[inline]
    fn mmla(sum: int32x4_t, a: int64x2_t, b: int64x2_t) -> int32x4_t {
        let mut out = sum;
        // SAFETY: only registers; the caller has i8mm.
        unsafe {
            asm!(".arch_extension i8mm", "smmla {o:v}.4s, {a:v}.16b, {b:v}.16b", o = inout(vreg) out, a = in(vreg) a, b = in(vreg) b,
                options(pure, nomem, nostack))
        };
        out
    }
}

fn dot(cpu: Cpu, row: &[u8], (values, scales): (&[i8], &[f32])) -> f32 {
    #[cfg(target_arch = "aarch64")]
    if cpu.dotprod {
        // SAFETY: the core has dotprod.
        return unsafe { arm::dot(row, values, scales) };
    }
    let _ = cpu;
    dot_plain(row, values, scales)
}

/// `out[i][r] = weights[r] . x[i]` for `count` vectors of `weights.cols`
/// values; `out` holds `count` vectors of `weights.rows`.
pub fn multiply(pool: &dyn Pool, cpu: Cpu, scratch: &mut Packed, weights: &Tensor, x: &[f32], count: usize, out: &mut [f32]) {
    let (cols, rows) = (weights.cols, weights.rows);
    assert!(weights.kind == Kind::Q4_0 && x.len() == cols * count && out.len() == rows * count);
    scratch.reset(cols, count);
    {
        let (values, scales) = (Shared::new(&mut scratch.values), Shared::new(&mut scratch.scales));
        let one = |i: usize| {
            // SAFETY: each vector is packed by one core.
            let (v, s) = unsafe { (values.part(i * cols, cols), scales.part(i * cols / N, cols / N)) };
            pack(&x[i * cols..(i + 1) * cols], v, s);
        };
        if count < 4 { (0..count).for_each(one) } else { share(pool, count, 1, |r| r.for_each(one)) }
    }
    let scratch = &*scratch;
    let out = Shared::new(out);
    // SAFETY: each output belongs to one row, and each row to one core.
    let put = |i: usize, r: usize, v: f32| unsafe { out.part(i * rows + r, 1)[0] = v };
    let step = (rows / (pool.cores() * 8)).max(8) & !1;
    share(pool, rows, step, |range| {
        let mut r = range.start;
        #[cfg(target_arch = "aarch64")]
        if cpu.i8mm && count > 1 {
            while r + 1 < range.end {
                let pair = [weights.row(r), weights.row(r + 1)];
                let mut i = 0;
                while i + 1 < count {
                    // SAFETY: the core has i8mm (and then dotprod).
                    let t = unsafe { arm::dot_2x2(pair, scratch.vector(i), scratch.vector(i + 1)) };
                    put(i, r, t[0]);
                    put(i + 1, r, t[1]);
                    put(i, r + 1, t[2]);
                    put(i + 1, r + 1, t[3]);
                    i += 2;
                }
                if i < count {
                    put(i, r, dot(cpu, pair[0], scratch.vector(i)));
                    put(i, r + 1, dot(cpu, pair[1], scratch.vector(i)));
                }
                r += 2;
            }
        }
        while r < range.end {
            let row = weights.row(r);
            for i in 0..count {
                put(i, r, dot(cpu, row, scratch.vector(i)));
            }
            r += 1;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::OneCore;
    use alloc::vec;

    /// Every path gives what plain arithmetic on the unpacked numbers gives.
    #[test]
    fn all_paths_agree() {
        let (cols, rows, count) = (96, 6, 5);
        let mut seed = 1u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 16
        };
        let mut data = vec![0u8; rows * cols / N * ROW_BLOCK];
        for b in data.chunks_mut(ROW_BLOCK) {
            b.fill_with(|| next() as u8);
            b[..2].copy_from_slice(&(0x3000 + (next() as u16 & 0x83ff)).to_le_bytes());
        }
        let weights = Tensor { kind: Kind::Q4_0, cols, rows, data: &data };
        let x: Vec<f32> = (0..cols * count).map(|_| next() as f32 / 32768.0 - 1.0).collect();
        let mut row = vec![0.0; cols];
        #[cfg(target_arch = "aarch64")]
        let cpus = [
            Cpu::default(),
            Cpu { dotprod: true, i8mm: false },
            Cpu { dotprod: true, i8mm: true },
        ];
        #[cfg(not(target_arch = "aarch64"))]
        let cpus = [Cpu::default()];
        for cpu in cpus {
            let mut out = vec![0.0; rows * count];
            multiply(&OneCore, cpu, &mut Packed::default(), &weights, &x, count, &mut out);
            for r in 0..rows {
                unpack_row(Kind::Q4_0, weights.row(r), &mut row);
                for i in 0..count {
                    let want = crate::math::dot(&row, &x[i * cols..(i + 1) * cols]);
                    assert!((out[i * rows + r] - want).abs() < 0.1, "{cpu:?} {r} {i}: {} {want}", out[i * rows + r]);
                }
            }
        }
    }
}
