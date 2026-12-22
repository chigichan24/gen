//! One block of memory, handed out in pieces and never taken back: the
//! model's cache and tables are far larger than gen's heap.

use alloc::format;
use alloc::string::String;

pub struct Arena<'a> {
    rest: &'a mut [u8],
}

impl<'a> Arena<'a> {
    pub fn new(memory: &'a mut [u8]) -> Self {
        Arena { rest: memory }
    }

    pub fn left(&self) -> usize {
        self.rest.len()
    }

    fn take<T>(&mut self, count: usize) -> Result<&'a mut [T], String> {
        let bytes = count.checked_mul(size_of::<T>()).ok_or("too large")?;
        // 64: whole cache lines, so cores do not share them by accident.
        let skip = self.rest.as_ptr().align_offset(64);
        if skip.checked_add(bytes).is_none_or(|n| n > self.rest.len()) {
            return Err(format!("the model needs {bytes} more bytes of memory than the {} left", self.rest.len()));
        }
        let rest = core::mem::take(&mut self.rest);
        let (piece, rest) = rest[skip..].split_at_mut(bytes);
        self.rest = rest;
        piece.fill(0);
        // SAFETY: aligned, in bounds, exclusively ours; `T` is u32 or f32
        // (the callers below), for which every bit pattern is a value.
        Ok(unsafe { core::slice::from_raw_parts_mut(piece.as_mut_ptr().cast(), count) })
    }

    pub fn floats(&mut self, count: usize) -> Result<&'a mut [f32], String> {
        self.take(count)
    }

    pub fn words(&mut self, count: usize) -> Result<&'a mut [u32], String> {
        self.take(count)
    }
}
