//! Vector arithmetic on `f32`.

use crate::simd::{V, map, zip};

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    let n = a.len() & !15;
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut s = [V::all(0.0); 4];
    for i in (0..n).step_by(16) {
        for (k, s) in s.iter_mut().enumerate() {
            // SAFETY: `i + 16 <= n`, inside both slices.
            *s = unsafe { s.plus(V::load(pa.add(i + 4 * k)), V::load(pb.add(i + 4 * k))) };
        }
    }
    let mut sum = s[0].add(s[1]).add(s[2].add(s[3])).sum();
    for i in n..a.len() {
        sum += a[i] * b[i];
    }
    sum
}

/// `y += a * x`
pub fn add_scaled(y: &mut [f32], a: f32, x: &[f32]) {
    let a = V::all(a);
    zip(y, Some(x), |y, x| y.plus(a, x));
}

pub fn scale(y: &mut [f32], a: f32) {
    let a = V::all(a);
    map(y, |y| y.mul(a));
}

/// `y *= x`
pub fn times(y: &mut [f32], x: &[f32]) {
    zip(y, Some(x), V::mul);
}

/// Divide by the root mean square, then multiply by `weight` if there is one.
pub fn rms_norm(x: &mut [f32], weight: Option<&[f32]>, eps: f32) {
    let k = 1.0 / libm::sqrtf(dot(x, x) / x.len() as f32 + eps);
    match weight {
        Some(w) => {
            let k = V::all(k);
            zip(x, Some(w), |x, w| x.mul(k.mul(w)));
        }
        None => scale(x, k),
    }
}

/// e^x for x <= 88, to about 7 digits, without branches or tables.
#[inline(always)]
fn exp(x: V) -> V {
    let x = x.max(V::all(-87.0)).min(V::all(88.0));
    // x = n ln 2 + r. Adding 1.5 * 2^23 rounds to an integer in the low bits.
    let shifted = V::all(12_582_912.0).plus(x, V::all(core::f32::consts::LOG2_E));
    let n = shifted.add(V::all(-12_582_912.0));
    let r = x.plus(n, V::all(-0.693_359_4)).plus(n, V::all(2.121_944_4e-4));
    let mut p = V::all(0.001_388_9);
    for c in [0.008_333_3, 0.041_666_65, 0.166_666_67, 0.5, 1.0, 1.0] {
        p = V::all(c).plus(p, r);
    }
    p.mul(shifted.power(0x4b40_0000 - 127))
}

/// GELU with tanh, as Gemma was trained with.
pub fn gelu(x: &mut [f32]) {
    map(x, |v| {
        let t = v.mul(V::all(0.797_884_6)).mul(V::all(1.0).plus(v.mul(v), V::all(0.044_715)));
        // 0.5 (1 + tanh t) = 1 / (1 + e^-2t)
        v.div(V::all(1.0).add(exp(t.min(V::all(40.0)).mul(V::all(-2.0)))))
    });
}

/// x / (1 + e^-x)
pub fn silu(x: &mut [f32]) {
    map(x, |v| v.div(V::all(1.0).add(exp(v.mul(V::all(-1.0))))));
}

/// 1 / (1 + e^-x)
pub fn sigmoid(x: &mut [f32]) {
    map(x, |v| V::all(1.0).div(V::all(1.0).add(exp(v.mul(V::all(-1.0))))));
}

pub fn clamp(x: &mut [f32], low: f32, high: f32) {
    let (low, high) = (V::all(low), V::all(high));
    map(x, |x| x.max(low).min(high));
}

/// `y += a * b`
pub fn add_product(y: &mut [f32], a: &[f32], b: &[f32]) {
    assert!(a.len() == y.len() && b.len() == y.len());
    let whole = y.len() & !3;
    for i in (0..whole).step_by(4) {
        // SAFETY: `i + 4` is within all three.
        unsafe {
            let sum = V::load(y.as_ptr().add(i)).plus(V::load(a.as_ptr().add(i)), V::load(b.as_ptr().add(i)));
            sum.store(y.as_mut_ptr().add(i));
        }
    }
    for i in whole..y.len() {
        y[i] += a[i] * b[i];
    }
}

pub fn softmax(x: &mut [f32]) {
    let max = V::all(-x.iter().copied().fold(f32::NEG_INFINITY, f32::max));
    map(x, |x| exp(x.add(max)));
    let sum: f32 = x.iter().sum();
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

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    use alloc::vec;

    /// Every length, so that the ends of the vectors are covered too.
    #[test]
    fn like_plain_arithmetic() {
        for n in 1..40 {
            let x: Vec<f32> = (0..n).map(|i| (i as f32 * 0.7).sin() * 6.0).collect();
            let y: Vec<f32> = (0..n).map(|i| (i as f32 * 1.3).cos()).collect();
            let near = |a: &[f32], b: Vec<f32>| {
                assert!(a.iter().zip(&b).all(|(a, b)| (a - b).abs() <= 1e-5 * (1.0 + b.abs())), "{n}: {a:?} {b:?}");
            };
            let changed = |f: &dyn Fn(&mut [f32])| {
                let mut x = x.clone();
                f(&mut x);
                x
            };
            near(&[dot(&x, &y)], vec![x.iter().zip(&y).map(|(x, y)| x * y).sum()]);
            near(&changed(&|x| add_scaled(x, 0.3, &y)), x.iter().zip(&y).map(|(x, y)| x + 0.3 * y).collect());
            near(&changed(&|x| times(x, &y)), x.iter().zip(&y).map(|(x, y)| x * y).collect());
            near(&changed(&gelu), x.iter().map(|x| 0.5 * x * (1.0 + (0.797_884_6 * x * (1.0 + 0.044_715 * x * x)).tanh())).collect());
            near(&changed(&silu), x.iter().map(|x| x / (1.0 + (-x).exp())).collect());
            near(&changed(&sigmoid), x.iter().map(|x| 1.0 / (1.0 + (-x).exp())).collect());
            near(&changed(&|x| clamp(x, -1.0, 2.0)), x.iter().map(|x| x.clamp(-1.0, 2.0)).collect());
            near(&changed(&|x| add_product(x, &y, &y)), x.iter().zip(&y).map(|(x, y)| x + y * y).collect());
            let sum: f32 = x.iter().map(|x| x.exp()).sum();
            near(&changed(&softmax), x.iter().map(|x| x.exp() / sum).collect());
            let k = 1.0 / (x.iter().map(|x| x * x).sum::<f32>() / n as f32 + 1e-6).sqrt();
            near(&changed(&|x| rms_norm(x, Some(&y), 1e-6)), x.iter().zip(&y).map(|(x, y)| x * k * y).collect());
        }
    }
}
