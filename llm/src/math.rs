//! Vector arithmetic on `f32`, written so the compiler turns the loops into
//! SIMD: fixed-size chunks, no branches.

#[cfg(not(target_arch = "aarch64"))]
const LANES: usize = 16;

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    #[cfg(target_arch = "aarch64")]
    // SAFETY: NEON is part of every AArch64 gen runs on; the loop stays
    // inside both slices.
    unsafe {
        use core::arch::aarch64::*;
        let n = a.len() & !15;
        let (pa, pb) = (a.as_ptr(), b.as_ptr());
        let mut s = [vdupq_n_f32(0.0); 4];
        let mut i = 0;
        while i < n {
            for (k, s) in s.iter_mut().enumerate() {
                *s = vfmaq_f32(*s, vld1q_f32(pa.add(i + 4 * k)), vld1q_f32(pb.add(i + 4 * k)));
            }
            i += 16;
        }
        let mut sum = vaddvq_f32(vaddq_f32(vaddq_f32(s[0], s[1]), vaddq_f32(s[2], s[3])));
        for i in n..a.len() {
            sum += a[i] * b[i];
        }
        sum
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut sums = [0.0f32; LANES];
        let (ca, cb) = (a.chunks_exact(LANES), b.chunks_exact(LANES));
        let tail: f32 = ca.remainder().iter().zip(cb.remainder()).map(|(x, y)| x * y).sum();
        for (x, y) in ca.zip(cb) {
            for i in 0..LANES {
                sums[i] += x[i] * y[i];
            }
        }
        sums.iter().sum::<f32>() + tail
    }
}

/// `y += a * x`
pub fn add_scaled(y: &mut [f32], a: f32, x: &[f32]) {
    assert_eq!(y.len(), x.len());
    for (y, x) in y.iter_mut().zip(x) {
        *y += a * x;
    }
}

pub fn scale(y: &mut [f32], a: f32) {
    for y in y {
        *y *= a;
    }
}

/// Divide by the root mean square, then multiply by `weight` if there is one.
pub fn rms_norm(x: &mut [f32], weight: Option<&[f32]>, eps: f32) {
    let k = 1.0 / libm::sqrtf(dot(x, x) / x.len() as f32 + eps);
    match weight {
        Some(w) => {
            assert_eq!(w.len(), x.len());
            for (x, w) in x.iter_mut().zip(w) {
                *x *= k * w;
            }
        }
        None => scale(x, k),
    }
}

/// e^x for x <= 88, to about 7 digits, without branches or tables.
#[inline(always)]
pub fn exp(x: f32) -> f32 {
    let x = if x < -87.0 { -87.0 } else { x };
    let x = if x > 88.0 { 88.0 } else { x };
    // x = n ln 2 + r. Adding 1.5 * 2^23 rounds to an integer in the low bits.
    let shifted = x * core::f32::consts::LOG2_E + 12_582_912.0;
    let n = shifted - 12_582_912.0;
    let r = x - n * 0.693_359_4 + n * 2.121_944_4e-4;
    let p = 1.0 + r * (1.0 + r * (0.5 + r * (0.166_666_67 + r * (0.041_666_65 + r * (0.008_333_3 + r * 0.001_388_9)))));
    let two_n = f32::from_bits((shifted.to_bits().wrapping_sub(0x4b40_0000).wrapping_add(127)) << 23);
    p * two_n
}

/// GELU with tanh, as Gemma was trained with.
pub fn gelu(x: &mut [f32]) {
    for x in x {
        let v = *x;
        let t = 0.797_884_6 * v * (1.0 + 0.044_715 * v * v);
        // 0.5 (1 + tanh t) = 1 / (1 + e^-2t)
        let t = if t > 40.0 { 40.0 } else { t };
        *x = v / (1.0 + exp(-2.0 * t));
    }
}

pub fn softmax(x: &mut [f32]) {
    let max = x.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut sum = 0.0;
    for x in x.iter_mut() {
        *x = exp(*x - max);
        sum += *x;
    }
    scale(x, 1.0 / sum);
}

pub fn half_to_f32(h: u16) -> f32 {
    #[cfg(target_arch = "aarch64")]
    {
        let out: f32;
        // SAFETY: FCVT from half precision is in every AArch64 with FP.
        unsafe {
            core::arch::asm!("fmov {o:s}, {h:w}", "fcvt {o:s}, {o:h}", h = in(reg) h as u32, o = lateout(vreg) out,
                options(pure, nomem, nostack))
        };
        out
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let sign = ((h & 0x8000) as u32) << 16;
        let magnitude = f32::from_bits(((h & 0x7fff) as u32) << 13) * f32::from_bits(0x7780_0000);
        f32::from_bits(magnitude.to_bits() | sign)
    }
}
