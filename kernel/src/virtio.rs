//! virtio over MMIO (version 2, "modern"), as provided by QEMU `virt`.
//!
//! The board maps a row of transports (on QEMU `virt`, 32 at 0x0a00_0000,
//! 0x200 bytes apart; see `board`). Each one is either empty (device id 0)
//! or holds one device. Requests are polled: we put buffers on a virtqueue,
//! notify the device, and spin until it answers.

use alloc::alloc::{alloc_zeroed, Layout};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

const BASE: usize = crate::board::VIRTIO_MMIO_BASE;
const STRIDE: usize = crate::board::VIRTIO_MMIO_STRIDE;
const SLOTS: usize = crate::board::VIRTIO_MMIO_SLOTS;

const MAGIC: usize = 0x000;
const VERSION: usize = 0x004;
const DEVICE_ID: usize = 0x008;
const DRIVER_FEATURES: usize = 0x020;
const DRIVER_FEATURES_SEL: usize = 0x024;
const QUEUE_SEL: usize = 0x030;
const QUEUE_NUM_MAX: usize = 0x034;
const QUEUE_NUM: usize = 0x038;
const QUEUE_READY: usize = 0x044;
const QUEUE_NOTIFY: usize = 0x050;
const STATUS: usize = 0x070;
const QUEUE_DESC: usize = 0x080;
const QUEUE_DRIVER: usize = 0x090;
const QUEUE_DEVICE: usize = 0x0a0;
const CONFIG: usize = 0x100;

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;

pub const DEVICE_GPU: u32 = 16;
pub const DEVICE_INPUT: u32 = 18;

const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;

/// One virtio device on an MMIO transport.
pub struct Device {
    base: usize,
}

impl Device {
    /// Find the first transport holding a device of type `id`.
    pub fn find(id: u32) -> Option<Device> {
        Self::find_nth(id, 0)
    }

    /// Find the `n`th device of type `id`, counting from 0 in the order the
    /// devices were given to QEMU. QEMU plugs the first `-device` into the
    /// highest transport and works down, so transports are scanned from the
    /// top.
    pub fn find_nth(id: u32, n: usize) -> Option<Device> {
        (0..SLOTS)
            .rev()
            .map(|i| Device { base: BASE + i * STRIDE })
            .filter(|d| d.read(MAGIC) == 0x7472_6976 && d.read(VERSION) == 2 && d.read(DEVICE_ID) == id)
            .nth(n)
    }

    pub fn read(&self, offset: usize) -> u32 {
        // SAFETY: virtio MMIO registers on QEMU `virt`.
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    pub fn write(&self, offset: usize, value: u32) {
        // SAFETY: virtio MMIO registers on QEMU `virt`.
        unsafe { write_volatile((self.base + offset) as *mut u32, value) }
    }

    /// A 32-bit field of the device-specific configuration.
    pub fn config(&self, offset: usize) -> u32 {
        self.read(CONFIG + offset)
    }

    /// Reset the device and negotiate no optional features.
    pub fn begin_init(&self) {
        self.write(STATUS, 0);
        self.write(STATUS, STATUS_ACKNOWLEDGE);
        self.write(STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);
        for sel in 0..2 {
            self.write(DRIVER_FEATURES_SEL, sel);
            // Bit 32 (sel 1, bit 0) is VIRTIO_F_VERSION_1: required for modern.
            self.write(DRIVER_FEATURES, if sel == 1 { 1 } else { 0 });
        }
        let s = STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK;
        self.write(STATUS, s);
        assert!(self.read(STATUS) & STATUS_FEATURES_OK != 0, "virtio: features refused");
    }

    pub fn finish_init(&self) {
        let s = self.read(STATUS);
        self.write(STATUS, s | STATUS_DRIVER_OK);
    }

    /// Set up virtqueue `index` with up to `size` entries.
    pub fn queue(&self, index: u32, size: u16) -> Queue {
        self.write(QUEUE_SEL, index);
        let max = self.read(QUEUE_NUM_MAX) as u16;
        let size = size.min(max);
        self.write(QUEUE_NUM, size as u32);

        let n = size as usize;
        let desc = alloc_page(16 * n) as *mut Desc;
        let avail = alloc_page(6 + 2 * n) as *mut u16;
        let used = alloc_page(6 + 8 * n) as *mut u16;
        let set = |off: usize, addr: u64| {
            self.write(off, addr as u32);
            self.write(off + 4, (addr >> 32) as u32);
        };
        set(QUEUE_DESC, desc as u64);
        set(QUEUE_DRIVER, avail as u64);
        set(QUEUE_DEVICE, used as u64);
        self.write(QUEUE_READY, 1);

        Queue { index, size, desc, avail, used, next_avail: 0, last_used: 0 }
    }

    pub fn notify(&self, queue: u32) {
        fence(Ordering::SeqCst);
        self.write(QUEUE_NOTIFY, queue);
    }
}

fn alloc_page(bytes: usize) -> *mut u8 {
    let layout = Layout::from_size_align(bytes.max(1), 4096).unwrap();
    // SAFETY: non-zero size; the memory lives as long as the device.
    let p = unsafe { alloc_zeroed(layout) };
    assert!(!p.is_null(), "virtio: out of memory");
    p
}

#[repr(C)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

/// A split virtqueue.
pub struct Queue {
    pub index: u32,
    size: u16,
    desc: *mut Desc,
    avail: *mut u16, // flags, idx, ring[size]
    used: *mut u16,  // flags, idx, ring[size] of (u32 id, u32 len)
    next_avail: u16,
    last_used: u16,
}

/// A buffer in a request: what the device reads, or what it writes.
pub enum Buf<'a> {
    Out(&'a [u8]),
    In(&'a mut [u8]),
}

impl Queue {
    /// Put a chain of buffers on the queue starting at descriptor `first`.
    fn push_chain(&mut self, first: u16, bufs: &mut [Buf]) {
        let count = bufs.len() as u16;
        for (i, buf) in bufs.iter_mut().enumerate() {
            let i = i as u16;
            let (addr, len, write) = match buf {
                Buf::Out(b) => (b.as_ptr() as u64, b.len() as u32, false),
                Buf::In(b) => (b.as_mut_ptr() as u64, b.len() as u32, true),
            };
            let flags = if i + 1 < count { DESC_F_NEXT } else { 0 } | if write { DESC_F_WRITE } else { 0 };
            let d = (first + i) % self.size;
            // SAFETY: d < size, and the device owns no descriptor we reuse.
            unsafe {
                self.desc.add(d as usize).write_volatile(Desc {
                    addr,
                    len,
                    flags,
                    next: (d + 1) % self.size,
                });
            }
        }
        // SAFETY: avail ring layout per the virtio spec.
        unsafe {
            let idx = read_volatile(self.avail.add(1));
            write_volatile(self.avail.add(2 + (idx % self.size) as usize), first);
            fence(Ordering::SeqCst);
            write_volatile(self.avail.add(1), idx.wrapping_add(1));
        }
    }

    /// Send a request and wait for the device to finish it. Returns how
    /// many bytes the device wrote into the `In` buffers.
    pub fn request(&mut self, device: &Device, bufs: &mut [Buf]) -> u32 {
        self.push_chain(0, bufs);
        device.notify(self.index);
        // SAFETY: used ring layout per the virtio spec.
        unsafe {
            while read_volatile(self.used.add(1)) == self.last_used {
                core::hint::spin_loop();
            }
        }
        fence(Ordering::SeqCst);
        let slot = (self.last_used % self.size) as usize;
        self.last_used = self.last_used.wrapping_add(1);
        // SAFETY: the used ring's element is (id, length), written before
        // the index that was just read.
        unsafe { read_volatile((self.used.add(2 + slot * 4) as *const u32).add(1)) }
    }

    /// Give the device `count` writable buffers of `len` bytes each from
    /// `pool`, one descriptor per buffer, for it to fill with events.
    pub fn post_receive_buffers(&mut self, device: &Device, pool: *mut u8, len: usize, count: u16) {
        for i in 0..count.min(self.size) {
            // SAFETY: the pool holds `count * len` bytes and outlives the queue.
            let buf = unsafe { core::slice::from_raw_parts_mut(pool.add(i as usize * len), len) };
            self.push_chain(i, &mut [Buf::In(buf)]);
            self.next_avail = self.next_avail.wrapping_add(1);
        }
        device.notify(self.index);
    }

    /// Take the next buffer the device filled, if any: (descriptor id, length).
    pub fn pop_used(&mut self) -> Option<(u16, u32)> {
        // SAFETY: used ring layout per the virtio spec.
        unsafe {
            if read_volatile(self.used.add(1)) == self.last_used {
                return None;
            }
            fence(Ordering::SeqCst);
            let slot = (self.last_used % self.size) as usize;
            let elem = self.used.add(2 + slot * 4) as *const u32;
            let id = read_volatile(elem) as u16;
            let len = read_volatile(elem.add(1));
            self.last_used = self.last_used.wrapping_add(1);
            Some((id, len))
        }
    }

    /// Hand descriptor `id` back to the device after reading it.
    pub fn recycle(&mut self, device: &Device, id: u16) {
        // SAFETY: avail ring layout per the virtio spec.
        unsafe {
            let idx = read_volatile(self.avail.add(1));
            write_volatile(self.avail.add(2 + (idx % self.size) as usize), id);
            fence(Ordering::SeqCst);
            write_volatile(self.avail.add(1), idx.wrapping_add(1));
        }
        device.notify(self.index);
    }
}
