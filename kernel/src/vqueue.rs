//! Split virtqueues as a device sees them (the virtio 1.2 specification,
//! section 2.7), for the devices gen emulates for a guest.
//!
//! Everything here comes from the guest and is untrusted: each guest
//! address goes through `vm::guest_pa` (`stage2::translate`), which answers only for guest
//! RAM (Kani-checked), and a descriptor chain is never followed further
//! than the queue is long. A malformed queue makes a function return
//! `None`; the device then marks itself broken instead of reaching gen.

use alloc::vec::Vec;

use crate::vm::guest_pa;

pub const DESC_NEXT: u16 = 1;
pub const DESC_WRITE: u16 = 2;

/// The largest queue gen offers.
pub const QUEUE_MAX: u32 = 256;

#[derive(Default, Clone, Copy)]
pub struct Queue {
    pub num: u32,
    pub ready: bool,
    pub desc: u64,
    pub avail: u64,
    pub used: u64,
    last_avail: u16,
    next_used: u16,
}

/// One buffer of a chain: guest address, length, and whether the device
/// writes it (otherwise it reads it).
#[derive(Clone, Copy)]
pub struct Buffer {
    pub addr: u64,
    pub len: u32,
    pub writable: bool,
}

pub fn read_guest(ipa: u64, buf: &mut [u8]) -> Option<()> {
    let pa = guest_pa(ipa, buf.len() as u64)?;
    // SAFETY: `guest_pa` answered, so the range is guest RAM, mapped as
    // data for gen.
    unsafe { core::ptr::copy_nonoverlapping(pa as *const u8, buf.as_mut_ptr(), buf.len()) };
    Some(())
}

pub fn write_guest(ipa: u64, buf: &[u8]) -> Option<()> {
    let pa = guest_pa(ipa, buf.len() as u64)?;
    // SAFETY: as for `read_guest`.
    unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), pa as *mut u8, buf.len()) };
    Some(())
}

fn read_u16(ipa: u64) -> Option<u16> {
    let mut b = [0; 2];
    read_guest(ipa, &mut b)?;
    Some(u16::from_le_bytes(b))
}

impl Queue {
    /// A queue size the driver may choose: a power of two, at most
    /// `QUEUE_MAX`.
    pub fn size_ok(num: u32) -> bool {
        num.is_power_of_two() && num <= QUEUE_MAX
    }

    pub fn reset(&mut self) {
        *self = Queue::default();
    }

    /// The head of the next chain the driver made available, if any.
    pub fn next_available(&mut self) -> Option<Option<u16>> {
        if !self.ready || self.num == 0 {
            return Some(None);
        }
        let idx = read_u16(self.avail + 2)?;
        if idx == self.last_avail {
            return Some(None);
        }
        let head = read_u16(self.avail + 4 + 2 * (self.last_avail as u64 % self.num as u64))?;
        self.last_avail = self.last_avail.wrapping_add(1);
        Some(Some(head))
    }

    /// The buffers of the chain starting at `head`.
    pub fn chain(&self, head: u16) -> Option<Vec<Buffer>> {
        let mut out = Vec::new();
        let mut index = head;
        for _ in 0..self.num {
            if index as u32 >= self.num {
                return None;
            }
            let mut b = [0; 16];
            read_guest(self.desc + 16 * index as u64, &mut b)?;
            let flags = u16::from_le_bytes(b[12..14].try_into().unwrap());
            out.push(Buffer {
                addr: u64::from_le_bytes(b[0..8].try_into().unwrap()),
                len: u32::from_le_bytes(b[8..12].try_into().unwrap()),
                writable: flags & DESC_WRITE != 0,
            });
            if flags & DESC_NEXT == 0 {
                return Some(out);
            }
            index = u16::from_le_bytes(b[14..16].try_into().unwrap());
        }
        None // longer than the queue: a loop
    }

    /// Give the chain at `head` back to the driver, `len` bytes written.
    pub fn put_used(&mut self, head: u16, len: u32) -> Option<()> {
        let slot = self.used + 4 + 8 * (self.next_used as u64 % self.num as u64);
        let mut elem = [0; 8];
        elem[0..4].copy_from_slice(&(head as u32).to_le_bytes());
        elem[4..8].copy_from_slice(&len.to_le_bytes());
        write_guest(slot, &elem)?;
        self.next_used = self.next_used.wrapping_add(1);
        // The element must be visible before the index that publishes it.
        // SAFETY: a barrier.
        unsafe { core::arch::asm!("dmb ish") };
        write_guest(self.used + 2, &self.next_used.to_le_bytes())
    }
}
