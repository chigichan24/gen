//! The last boot's log, kept across a warm reset (Pixel 8).
//!
//! When gen panics on the phone it restarts into the bootloader by itself
//! (`debug_bridge::restart_after_panic`), so a host can `fastboot boot`
//! again without anyone holding buttons. A warm reset keeps DRAM, so just
//! before it the panic handler copies the end of the kernel log to the top
//! 64 KiB of guest RAM (`save`). The next boot prints it before anything
//! else uses that memory (`print_saved`), so `adb shell dmesg` shows why
//! the last boot stopped.
//!
//! Do not count on it: on 2026-12-22 words written to five places in RAM,
//! this area among them, were gone after `adb reboot bootloader` and
//! `fastboot boot`, and no log came back. The screen is the surer witness.

use alloc::vec::Vec;

use crate::isolation::GUEST_RAM_END;

const MAGIC: u64 = u64::from_le_bytes(*b"GENLAST1");
/// Bytes at the top of guest RAM kept for the log; the guest's device tree
/// leaves them out of its memory, so a running guest does not touch them.
pub const AREA_SIZE: u64 = 64 * 1024;
const AREA: u64 = GUEST_RAM_END - AREA_SIZE;
/// How much of the log is kept: the whole log ring.
const KEEP: usize = crate::uart::LOG_SIZE;
const _: () = assert!(16 + KEEP as u64 <= 64 * 1024);

/// Copy the kernel log to the area and clean it to memory. Runs with the
/// MMU on, from the panic handler, so guest RAM is mapped as gen's data.
pub fn save() {
    // No allocation: the heap may be what broke.
    let mut len = 0usize;
    crate::uart::with_log(|part| {
        let n = part.len().min(KEEP - len);
        // SAFETY: the area lies in guest RAM, which gen maps as data, and
        // `16 + KEEP` bytes fit in it; nothing else runs any more.
        unsafe { core::ptr::copy_nonoverlapping(part.as_ptr(), (AREA as *mut u8).add(16 + len), n) };
        len += n;
    });
    // SAFETY: as above.
    unsafe {
        ((AREA + 8) as *mut u64).write_volatile(len as u64);
        (AREA as *mut u64).write_volatile(MAGIC);
    }
    clean(AREA, 16 + len as u64);
}

/// Save the log about once a second while a guest runs, so a reset that
/// no panic handler sees (a hang the watchdog ends) still leaves the end
/// of the log for the next boot, if DRAM keeps it.
pub fn save_now_and_then() {
    use core::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::zuma::counter();
    if now.wrapping_sub(LAST.load(Ordering::Relaxed)) >= crate::zuma::frequency() {
        LAST.store(now, Ordering::Relaxed);
        save();
    }
}

/// Print what `save` left, if anything, and forget it. Runs before the MMU
/// is on: aligned word accesses only.
///
/// # Safety
/// The MMU must be off and guest RAM must be RAM that nothing uses yet.
pub unsafe fn print_saved() {
    clean(AREA, 16);
    // SAFETY: the caller guarantees the area is RAM; aligned reads.
    let word = |at: u64| unsafe { core::ptr::read_volatile(at as *const u64) };
    if word(AREA) != MAGIC {
        return;
    }
    let len = word(AREA + 8) as usize;
    // SAFETY: as above; clearing the magic so it is printed once.
    unsafe { core::ptr::write_volatile(AREA as *mut u64, 0) };
    if len > KEEP {
        return;
    }
    clean(AREA + 16, len as u64);
    let mut bytes = Vec::with_capacity(len + 8);
    for i in (0..len).step_by(8) {
        bytes.extend_from_slice(&word(AREA + 16 + i as u64).to_le_bytes());
    }
    bytes.truncate(len);
    // Only the end: the ring holds the whole earlier boot, and the current
    // boot's log must not be pushed out by it.
    let tail = &bytes[bytes.len().saturating_sub(6 * 1024)..];
    let text = alloc::string::String::from_utf8_lossy(tail);
    crate::println!("gen: the last boot stopped; the end of its log:");
    for line in text.lines().skip(1) {
        crate::println!("last| {line}");
    }
    crate::println!("gen: (end of the last boot's log)");
}

fn clean(addr: u64, len: u64) {
    let mut line = addr & !63;
    while line < addr + len {
        // SAFETY: cache maintenance by address has no other effect.
        unsafe { core::arch::asm!("dc civac, {}", in(reg) line) };
        line += 64;
    }
    // SAFETY: a barrier.
    unsafe { core::arch::asm!("dsb sy") };
}
