//! Four `f32`s at once.
//!
//! gen's kernel is compiled for a target without unaligned accesses
//! (`strict-align`: with the MMU off they would fault). There the compiler
//! neither vectorizes a loop over slices nor keeps `vld1q_u8` in one piece:
//! it loads sixteen bytes one by one, which made the model about seven times
//! slower. `LD1` and `ST1` ask only for the alignment of one element, so
//! they are allowed everywhere, and here they are written out.

#[cfg(target_arch = "aarch64")]
mod arch {
    use core::arch::aarch64::*;
    use core::arch::asm;

    #[derive(Clone, Copy)]
    pub struct V(float32x4_t);

    /// # Safety
    /// 16 bytes at `p` are readable.
    #[inline(always)]
    pub unsafe fn load_bytes(p: *const u8) -> uint8x16_t {
        let out;
        // SAFETY: the caller's.
        unsafe { asm!("ld1 {{{o:v}.16b}}, [{p}]", o = lateout(vreg) out, p = in(reg) p, options(pure, readonly, nostack, preserves_flags)) };
        out
    }

    // SAFETY, for all of these: NEON is part of every AArch64 gen runs on.
    impl V {
        /// # Safety
        /// Four values at `p` are readable.
        #[inline(always)]
        pub unsafe fn load(p: *const f32) -> V {
            let out;
            unsafe { asm!("ld1 {{{o:v}.4s}}, [{p}]", o = lateout(vreg) out, p = in(reg) p, options(pure, readonly, nostack, preserves_flags)) };
            V(out)
        }

        /// # Safety
        /// Four values at `p` are writable.
        #[inline(always)]
        pub unsafe fn store(self, p: *mut f32) {
            unsafe { asm!("st1 {{{v:v}.4s}}, [{p}]", v = in(vreg) self.0, p = in(reg) p, options(nostack, preserves_flags)) };
        }

        #[inline(always)]
        pub fn all(x: f32) -> V {
            V(unsafe { vdupq_n_f32(x) })
        }

        #[inline(always)]
        pub fn add(self, o: V) -> V {
            V(unsafe { vaddq_f32(self.0, o.0) })
        }

        #[inline(always)]
        pub fn mul(self, o: V) -> V {
            V(unsafe { vmulq_f32(self.0, o.0) })
        }

        #[inline(always)]
        pub fn div(self, o: V) -> V {
            V(unsafe { vdivq_f32(self.0, o.0) })
        }

        /// `self + a * b`
        #[inline(always)]
        pub fn plus(self, a: V, b: V) -> V {
            V(unsafe { vfmaq_f32(self.0, a.0, b.0) })
        }

        #[inline(always)]
        pub fn min(self, o: V) -> V {
            V(unsafe { vminq_f32(self.0, o.0) })
        }

        #[inline(always)]
        pub fn max(self, o: V) -> V {
            V(unsafe { vmaxq_f32(self.0, o.0) })
        }

        #[inline(always)]
        pub fn abs(self) -> V {
            V(unsafe { vabsq_f32(self.0) })
        }

        #[inline(always)]
        pub fn sum(self) -> f32 {
            unsafe { vaddvq_f32(self.0) }
        }

        #[inline(always)]
        pub fn largest(self) -> f32 {
            unsafe { vmaxvq_f32(self.0) }
        }

        /// `(bits - minus) << 23`, as the bits of a float.
        #[inline(always)]
        pub fn power(self, minus: u32) -> V {
            V(unsafe { vreinterpretq_f32_u32(vshlq_n_u32::<23>(vsubq_u32(vreinterpretq_u32_f32(self.0), vdupq_n_u32(minus)))) })
        }

        /// The lowest byte of each of 16 values.
        ///
        /// # Safety
        /// 16 bytes at `p` are writable.
        #[inline(always)]
        pub unsafe fn store_low_bytes(v: [V; 4], p: *mut i8) {
            unsafe {
                let half = |a: V, b: V| vuzp1q_u16(vreinterpretq_u16_f32(a.0), vreinterpretq_u16_f32(b.0));
                let bytes = vuzp1q_u8(vreinterpretq_u8_u16(half(v[0], v[1])), vreinterpretq_u8_u16(half(v[2], v[3])));
                asm!("st1 {{{v:v}.16b}}, [{p}]", v = in(vreg) bytes, p = in(reg) p, options(nostack, preserves_flags));
            }
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
mod arch {
    use core::array::from_fn;

    #[derive(Clone, Copy)]
    pub struct V([f32; 4]);

    // The same functions on any other computer, for tests.
    #[allow(clippy::missing_safety_doc)]
    impl V {
        #[inline(always)]
        pub unsafe fn load(p: *const f32) -> V {
            V(unsafe { p.cast::<[f32; 4]>().read() })
        }

        #[inline(always)]
        pub unsafe fn store(self, p: *mut f32) {
            unsafe { p.cast::<[f32; 4]>().write(self.0) }
        }

        #[inline(always)]
        pub fn all(x: f32) -> V {
            V([x; 4])
        }

        #[inline(always)]
        pub fn add(self, o: V) -> V {
            V(from_fn(|i| self.0[i] + o.0[i]))
        }

        #[inline(always)]
        pub fn mul(self, o: V) -> V {
            V(from_fn(|i| self.0[i] * o.0[i]))
        }

        #[inline(always)]
        pub fn div(self, o: V) -> V {
            V(from_fn(|i| self.0[i] / o.0[i]))
        }

        #[inline(always)]
        pub fn plus(self, a: V, b: V) -> V {
            V(from_fn(|i| self.0[i] + a.0[i] * b.0[i]))
        }

        #[inline(always)]
        pub fn min(self, o: V) -> V {
            V(from_fn(|i| if self.0[i] < o.0[i] { self.0[i] } else { o.0[i] }))
        }

        #[inline(always)]
        pub fn max(self, o: V) -> V {
            V(from_fn(|i| if self.0[i] > o.0[i] { self.0[i] } else { o.0[i] }))
        }

        #[inline(always)]
        pub fn abs(self) -> V {
            V(self.0.map(f32::abs))
        }

        #[inline(always)]
        pub fn sum(self) -> f32 {
            self.0.iter().sum()
        }

        #[inline(always)]
        pub fn largest(self) -> f32 {
            self.0.into_iter().fold(f32::NEG_INFINITY, f32::max)
        }

        #[inline(always)]
        pub fn power(self, minus: u32) -> V {
            V(self.0.map(|x| f32::from_bits(x.to_bits().wrapping_sub(minus) << 23)))
        }

        #[inline(always)]
        pub unsafe fn store_low_bytes(v: [V; 4], p: *mut i8) {
            for (i, x) in v.iter().flat_map(|v| v.0).enumerate() {
                unsafe { p.add(i).write(x.to_bits() as i8) };
            }
        }
    }
}

pub use arch::*;

/// `x[i] = f(x[i])`, four at a time.
#[inline(always)]
pub fn map(x: &mut [f32], f: impl Fn(V) -> V) {
    zip(x, None, |x, _| f(x));
}

/// `x[i] = f(x[i], y[i])`, four at a time; without `y`, `f` gets `x` twice.
#[inline(always)]
pub fn zip(x: &mut [f32], y: Option<&[f32]>, f: impl Fn(V, V) -> V) {
    assert!(y.is_none_or(|y| y.len() == x.len()));
    let (n, whole) = (x.len(), x.len() & !3);
    let px = x.as_mut_ptr();
    let py = y.map_or(px.cast_const(), <[f32]>::as_ptr);
    // SAFETY: `i + 4 <= n`, the length of both.
    unsafe {
        for i in (0..whole).step_by(4) {
            f(V::load(px.add(i)), V::load(py.add(i))).store(px.add(i));
        }
        if whole < n {
            let (mut a, mut b) = ([0.0f32; 4], [0.0f32; 4]);
            for i in whole..n {
                (a[i - whole], b[i - whole]) = (*px.add(i), *py.add(i));
            }
            f(V::load(a.as_ptr()), V::load(b.as_ptr())).store(a.as_mut_ptr());
            for i in whole..n {
                *px.add(i) = a[i - whole];
            }
        }
    }
}
