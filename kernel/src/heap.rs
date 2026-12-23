//! Kernel heap: a first-fit free-list allocator (the `linked_list_allocator`
//! crate) over a fixed region after the boot stack.
//!
//! It used to be a bump allocator that never freed, which was enough while
//! everything gen allocated lived until reboot. A guest under the
//! hypervisor allocates on every disk request and console line for as long
//! as it runs, so memory is now given back.
//!
//! One core, and interrupt handlers may allocate: interrupts are masked
//! while the free list is changed, which is all the locking needed.

use core::alloc::{GlobalAlloc, Layout};
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{null_mut, NonNull};

use linked_list_allocator::Heap;

const HEAP_SIZE: usize = 32 * 1024 * 1024;

unsafe extern "C" {
    static __heap_start: u8;
}

struct Allocator {
    heap: UnsafeCell<Heap>,
    ready: UnsafeCell<bool>,
}

// SAFETY: one core, and every access runs with interrupts masked (`with`).
unsafe impl Sync for Allocator {}

#[global_allocator]
static ALLOCATOR: Allocator = Allocator { heap: UnsafeCell::new(Heap::empty()), ready: UnsafeCell::new(false) };

impl Allocator {
    /// Run `f` on the heap with interrupts masked, setting it up first.
    fn with<R>(&self, f: impl FnOnce(&mut Heap) -> R) -> R {
        let daif: u64;
        // SAFETY: saves the interrupt mask and masks IRQ and FIQ.
        unsafe { asm!("mrs {}, daif", "msr daifset, #3", out(reg) daif) };
        // SAFETY: interrupts are masked and there is one core, so nothing
        // else touches the heap until they are unmasked again.
        let r = unsafe {
            let heap = &mut *self.heap.get();
            if !*self.ready.get() {
                heap.init(&raw const __heap_start as *mut u8, HEAP_SIZE);
                *self.ready.get() = true;
            }
            f(heap)
        };
        // SAFETY: restores the interrupt mask saved above.
        unsafe { asm!("msr daif, {}", in(reg) daif) };
        r
    }
}

unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.with(|heap| heap.allocate_first_fit(layout).map_or(null_mut(), |p| p.as_ptr()))
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(ptr) = NonNull::new(ptr) {
            // SAFETY: `ptr` came from `alloc` with this layout.
            self.with(|heap| unsafe { heap.deallocate(ptr, layout) });
        }
    }
}

/// Bytes allocated and not yet freed.
pub fn used() -> usize {
    ALLOCATOR.with(|heap| heap.used())
}
