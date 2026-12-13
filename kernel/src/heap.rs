//! Kernel heap: a bump allocator over a fixed region after the boot stack.
//!
//! It never frees memory. That is enough until Cells come and go; a real
//! allocator replaces it then.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicUsize, Ordering};

const HEAP_SIZE: usize = 16 * 1024 * 1024;

unsafe extern "C" {
    static __heap_start: u8;
}

struct Bump {
    next: AtomicUsize,
}

#[global_allocator]
static ALLOCATOR: Bump = Bump { next: AtomicUsize::new(0) };

fn start() -> usize {
    &raw const __heap_start as usize
}

unsafe impl GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut current = self.next.load(Ordering::Relaxed);
        loop {
            let base = if current == 0 { start() } else { current };
            let aligned = (base + layout.align() - 1) & !(layout.align() - 1);
            let end = aligned + layout.size();
            if end > start() + HEAP_SIZE {
                return null_mut();
            }
            match self.next.compare_exchange_weak(
                current,
                end,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return aligned as *mut u8,
                Err(seen) => current = seen,
            }
        }
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

/// Bytes handed out so far.
pub fn used() -> usize {
    match ALLOCATOR.next.load(Ordering::Relaxed) {
        0 => 0,
        next => next - start(),
    }
}
