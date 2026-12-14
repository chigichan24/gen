//! A virtio console that gen gives a guest: the guest's end of the
//! provider link (docs/providers.md, stage 3).
//!
//! It is a virtio-mmio device, version 2 (the virtio 1.2 specification,
//! sections 4.2 and 5.3), with one port and no features but VERSION_1, so
//! Linux shows it as `/dev/hvc0`. Bytes the guest writes go to
//! `from_guest`; bytes gen puts in `to_guest` go into the buffers the
//! guest posts. Everything the guest hands over (queue addresses,
//! descriptors, lengths) is untrusted: each guest address goes through
//! `stage2::translate`, which only answers for guest RAM (Kani-checked), a
//! descriptor chain is never followed further than the queue is long, and
//! anything malformed marks the device broken instead of reaching gen.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crate::stage2;

/// The device's place in the guest, the first virtio-mmio slot on QEMU
/// `virt`, and its interrupt (SPI 16).
pub const IPA: u64 = 0x0a00_0000;
pub const SIZE: u64 = 0x200;
pub const IRQ: u32 = 48;

const MAGIC: u32 = 0x7472_6976; // "virt"
const VERSION: u32 = 2;
const DEVICE_CONSOLE: u32 = 3;
const VENDOR: u32 = 0x006e_6567; // "gen"
const QUEUE_MAX: u32 = 64;
const FEATURE_VERSION_1: u64 = 1 << 32;
const STATUS_NEEDS_RESET: u32 = 64;
const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2;
/// The most gen keeps from a guest that writes and never reads.
const FROM_GUEST_MAX: usize = 1 << 20;

#[derive(Default, Clone, Copy)]
struct Queue {
    num: u32,
    ready: bool,
    desc: u64,
    avail: u64,
    used: u64,
    last_avail: u16,
    next_used: u16,
}

#[derive(Default)]
pub struct VirtioConsole {
    status: u32,
    device_features_sel: u32,
    driver_features_sel: u32,
    driver_features: u64,
    queue_sel: u32,
    queues: [Queue; 2], // 0: receive (to the guest), 1: transmit
    interrupt_status: u32,
    pub to_guest: VecDeque<u8>,
    pub from_guest: Vec<u8>,
}

fn read_guest(ipa: u64, buf: &mut [u8]) -> Option<()> {
    let pa = stage2::translate(ipa, buf.len() as u64)?;
    // SAFETY: `translate` answered, so the range is guest RAM, mapped as
    // data for gen.
    unsafe { core::ptr::copy_nonoverlapping(pa as *const u8, buf.as_mut_ptr(), buf.len()) };
    Some(())
}

fn write_guest(ipa: u64, buf: &[u8]) -> Option<()> {
    let pa = stage2::translate(ipa, buf.len() as u64)?;
    // SAFETY: as for `read_guest`.
    unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), pa as *mut u8, buf.len()) };
    Some(())
}

fn read_u16(ipa: u64) -> Option<u16> {
    let mut b = [0; 2];
    read_guest(ipa, &mut b)?;
    Some(u16::from_le_bytes(b))
}

/// One descriptor: address, length, flags, next.
fn descriptor(q: &Queue, index: u16) -> Option<(u64, u32, u16, u16)> {
    if index as u32 >= q.num {
        return None;
    }
    let mut b = [0; 16];
    read_guest(q.desc + 16 * index as u64, &mut b)?;
    Some((
        u64::from_le_bytes(b[0..8].try_into().unwrap()),
        u32::from_le_bytes(b[8..12].try_into().unwrap()),
        u16::from_le_bytes(b[12..14].try_into().unwrap()),
        u16::from_le_bytes(b[14..16].try_into().unwrap()),
    ))
}

impl VirtioConsole {
    pub fn new() -> VirtioConsole {
        VirtioConsole::default()
    }

    /// Does the device want its interrupt raised?
    pub fn interrupt(&self) -> bool {
        self.interrupt_status != 0
    }

    fn broken(&self) -> bool {
        self.status & STATUS_NEEDS_RESET != 0
    }

    fn reset(&mut self) {
        let to_guest = core::mem::take(&mut self.to_guest);
        let from_guest = core::mem::take(&mut self.from_guest);
        *self = VirtioConsole { to_guest, from_guest, ..VirtioConsole::default() };
    }

    fn fail(&mut self) {
        self.status |= STATUS_NEEDS_RESET;
        self.interrupt_status |= 2; // configuration change: tells the driver
    }

    pub fn read(&self, offset: u64) -> u32 {
        let q = self.queues.get(self.queue_sel as usize);
        match offset {
            0x000 => MAGIC,
            0x004 => VERSION,
            0x008 => DEVICE_CONSOLE,
            0x00c => VENDOR,
            0x010 => match self.device_features_sel {
                1 => (FEATURE_VERSION_1 >> 32) as u32,
                _ => 0,
            },
            0x034 => q.map_or(0, |_| QUEUE_MAX),
            0x044 => q.map_or(0, |q| q.ready as u32),
            0x060 => self.interrupt_status,
            0x070 => self.status,
            _ => 0, // the configuration space and generation: all zero
        }
    }

    pub fn write(&mut self, offset: u64, value: u32) {
        let sel = self.queue_sel as usize;
        let set_addr = |field: &mut u64, high: bool| {
            *field = if high {
                (*field & 0xffff_ffff) | ((value as u64) << 32)
            } else {
                (*field & !0xffff_ffff) | value as u64
            }
        };
        match offset {
            0x014 => self.device_features_sel = value,
            0x020 => match self.driver_features_sel {
                0 => self.driver_features = (self.driver_features & !0xffff_ffff) | value as u64,
                1 => self.driver_features = (self.driver_features & 0xffff_ffff) | ((value as u64) << 32),
                _ => {}
            },
            0x024 => self.driver_features_sel = value,
            0x030 => self.queue_sel = value,
            0x038 => {
                if let Some(q) = self.queues.get_mut(sel) {
                    q.num = value;
                }
            }
            0x044 => {
                if let Some(q) = self.queues.get_mut(sel) {
                    let ok = q.num.is_power_of_two() && q.num <= QUEUE_MAX;
                    q.ready = value == 1 && ok;
                }
            }
            0x050 => self.notify(value),
            0x064 => self.interrupt_status &= !value,
            0x070 => {
                if value == 0 {
                    self.reset();
                } else if self.driver_features & !FEATURE_VERSION_1 != 0 {
                    self.fail(); // features gen never offered
                } else {
                    self.status = value;
                }
            }
            0x080 | 0x084 | 0x090 | 0x094 | 0x0a0 | 0x0a4 => {
                if let Some(q) = self.queues.get_mut(sel) {
                    let high = offset & 4 != 0;
                    match offset & !4 {
                        0x080 => set_addr(&mut q.desc, high),
                        0x090 => set_addr(&mut q.avail, high),
                        _ => set_addr(&mut q.used, high),
                    }
                }
            }
            _ => {}
        }
    }

    fn notify(&mut self, queue: u32) {
        match queue {
            1 => {
                if self.transmit().is_none() {
                    self.fail();
                }
            }
            _ => self.pump(),
        }
    }

    /// Move bytes waiting for the guest into the buffers it has posted.
    /// Called on every exit, so bytes arrive as soon as there is room.
    pub fn pump(&mut self) {
        if !self.to_guest.is_empty() && self.receive().is_none() {
            self.fail();
        }
    }

    /// The next buffer the guest made available in `q`, if any.
    fn next_available(q: &mut Queue) -> Option<Option<u16>> {
        let idx = read_u16(q.avail + 2)?;
        if idx == q.last_avail {
            return Some(None);
        }
        let head = read_u16(q.avail + 4 + 2 * (q.last_avail as u64 % q.num as u64))?;
        q.last_avail = q.last_avail.wrapping_add(1);
        Some(Some(head))
    }

    fn put_used(q: &mut Queue, head: u16, len: u32) -> Option<()> {
        let slot = q.used + 4 + 8 * (q.next_used as u64 % q.num as u64);
        let mut elem = [0; 8];
        elem[0..4].copy_from_slice(&(head as u32).to_le_bytes());
        elem[4..8].copy_from_slice(&len.to_le_bytes());
        write_guest(slot, &elem)?;
        q.next_used = q.next_used.wrapping_add(1);
        // The element must be visible before the index that publishes it.
        // SAFETY: a barrier.
        unsafe { core::arch::asm!("dmb ish") };
        write_guest(q.used + 2, &q.next_used.to_le_bytes())
    }

    /// The guest sent bytes: take every buffer it made available.
    fn transmit(&mut self) -> Option<()> {
        if self.broken() || !self.queues[1].ready {
            return Some(());
        }
        let mut q = self.queues[1];
        while let Some(head) = Self::next_available(&mut q)? {
            let mut index = head;
            for _ in 0..q.num {
                let (addr, len, flags, next) = descriptor(&q, index)?;
                if flags & DESC_WRITE != 0 || len as usize > FROM_GUEST_MAX {
                    return None;
                }
                let mut data = alloc::vec![0; len as usize];
                read_guest(addr, &mut data)?;
                if self.from_guest.len() + data.len() <= FROM_GUEST_MAX {
                    self.from_guest.extend_from_slice(&data);
                }
                if flags & DESC_NEXT == 0 {
                    break;
                }
                index = next;
            }
            Self::put_used(&mut q, head, 0)?;
            self.interrupt_status |= 1;
        }
        self.queues[1] = q;
        Some(())
    }

    /// Fill the receive buffers the guest posted with `to_guest`.
    fn receive(&mut self) -> Option<()> {
        if self.broken() || !self.queues[0].ready {
            return Some(());
        }
        let mut q = self.queues[0];
        while !self.to_guest.is_empty() {
            let Some(head) = Self::next_available(&mut q)? else { break };
            let mut index = head;
            let mut written = 0u32;
            for _ in 0..q.num {
                let (addr, len, flags, next) = descriptor(&q, index)?;
                if flags & DESC_WRITE == 0 {
                    return None;
                }
                let n = (len as usize).min(self.to_guest.len());
                let chunk: Vec<u8> = self.to_guest.drain(..n).collect();
                write_guest(addr, &chunk)?;
                written += n as u32;
                if flags & DESC_NEXT == 0 || self.to_guest.is_empty() {
                    break;
                }
                index = next;
            }
            Self::put_used(&mut q, head, written)?;
            self.interrupt_status |= 1;
        }
        self.queues[0] = q;
        Some(())
    }
}
