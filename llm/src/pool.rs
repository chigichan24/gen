//! Cores to compute on.

use core::sync::atomic::{AtomicUsize, Ordering};

pub trait Pool: Sync {
    /// How many cores `run` uses.
    fn cores(&self) -> usize;
    /// Run `job` on every core that is free, the caller's always among
    /// them, each with its own number below `cores()`; return when all are
    /// done.
    fn run(&self, job: &(dyn Fn(usize) + Sync));
    /// Called between steps of a long computation (a token, or a batch of
    /// a prompt), for whatever else the caller has to keep going.
    fn between(&self) {}
}

/// Only the caller's core.
pub struct OneCore;

impl Pool for OneCore {
    fn cores(&self) -> usize {
        1
    }
    fn run(&self, job: &(dyn Fn(usize) + Sync)) {
        job(0)
    }
}

/// Split `0..total` into pieces of `step` and let every core take the next
/// piece when it is free: cores of different speeds finish together.
pub fn share(pool: &dyn Pool, total: usize, step: usize, work: impl Fn(core::ops::Range<usize>) + Sync) {
    if pool.cores() == 1 || total <= step {
        return work(0..total);
    }
    let next = AtomicUsize::new(0);
    pool.run(&|_| {
        loop {
            let start = next.fetch_add(step, Ordering::Relaxed);
            if start >= total {
                return;
            }
            work(start..(start + step).min(total));
        }
    });
}

/// A slice several cores write to, each its own part.
pub struct Shared<T>(*mut T, usize);

// SAFETY: `part` leaves it to the caller that parts do not overlap.
unsafe impl<T: Send> Sync for Shared<T> {}
unsafe impl<T: Send> Send for Shared<T> {}

impl<T> Shared<T> {
    pub fn new(slice: &mut [T]) -> Self {
        Shared(slice.as_mut_ptr(), slice.len())
    }

    /// # Safety
    /// No two live parts may overlap, and the slice given to `new` must
    /// outlive them.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn part(&self, start: usize, len: usize) -> &mut [T] {
        assert!(start.checked_add(len).is_some_and(|end| end <= self.1));
        // SAFETY: in bounds; exclusive by the caller's promise.
        unsafe { core::slice::from_raw_parts_mut(self.0.add(start), len) }
    }
}
