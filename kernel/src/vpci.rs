//! A PCI host bridge gen emulates for a guest, with virtio devices on it
//! (virtio 1.2 specification, section 4.1, "Virtio Over PCI Bus").
//!
//! The guest sees a generic ECAM host bridge (`pci-host-ecam-generic`,
//! bus 0 only) and one virtio-pci device per slot. This is the transport
//! Android's Cuttlefish kernels have a driver for (they have no
//! virtio-mmio). Nothing here is mapped into the guest: every
//! configuration or BAR access traps to gen (`vm.rs`), which decodes it
//! here. Each device has one 64-bit memory BAR of `BAR_SIZE`, laid out as
//!
//! | BAR offset | Structure |
//! | --- | --- |
//! | 0x0000 | common configuration |
//! | 0x1000 | ISR status (reading clears it) |
//! | 0x2000 | device-specific configuration |
//! | 0x3000 | notifications, 4 bytes per queue |
//!
//! and interrupts the guest with its own level-triggered INTx line while
//! its ISR status is not zero (no MSI-X).

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::vdev::{Backend, Virtio};
use crate::vqueue::Queue;

/// The configuration space window (ECAM), bus 0.
pub const ECAM_IPA: u64 = 0x3f00_0000;
pub const ECAM_SIZE: u64 = 0x10_0000;
/// The window BARs are placed in, 32-bit memory space, identity mapped
/// from PCI to the guest's physical addresses.
pub const MMIO_IPA: u64 = 0x1000_0000;
pub const MMIO_SIZE: u64 = 0x2eff_0000;
/// Slot n interrupts with INTA, routed to this SPI + n.
pub const FIRST_IRQ: u32 = 35;
/// The most devices on the bus: the interrupts stay below `vgic::LINES`.
pub const SLOTS_MAX: usize = 16;

pub const BAR_SIZE: u64 = 0x4000;
const COMMON: u64 = 0x0000;
const COMMON_SIZE: u64 = 0x38;
const ISR: u64 = 0x1000;
const DEVICE: u64 = 0x2000;
const DEVICE_SIZE: u64 = 0x100;
const NOTIFY: u64 = 0x3000;
const NOTIFY_MULTIPLIER: u32 = 4;

const VENDOR_VIRTIO: u32 = 0x1af4;
const CMD_MEMORY: u16 = 1 << 1;
const CMD_INTX_DISABLE: u16 = 1 << 10;
/// Command bits gen keeps: memory space, bus master, INTx disable.
const CMD_WRITABLE: u16 = CMD_MEMORY | (1 << 2) | CMD_INTX_DISABLE;
const STATUS_CAP_LIST: u32 = 1 << 4;
const CAPS: u8 = 0x40;

/// The virtio vendor capabilities, as configuration space bytes from
/// `CAPS`: common, notify, ISR, device, each pointing at its part of BAR 0.
fn capabilities() -> [u8; 0x44] {
    let mut c = [0u8; 0x44];
    let mut put = |at: usize, cfg_type: u8, len: u8, next: u8, offset: u64, length: u64| {
        c[at..at + 4].copy_from_slice(&[0x09, next, len, cfg_type]);
        c[at + 4] = 0; // BAR 0
        c[at + 8..at + 12].copy_from_slice(&(offset as u32).to_le_bytes());
        c[at + 12..at + 16].copy_from_slice(&(length as u32).to_le_bytes());
    };
    put(0x00, 1, 16, CAPS + 0x10, COMMON, COMMON_SIZE);
    put(0x10, 2, 20, CAPS + 0x24, NOTIFY, NOTIFY_MULTIPLIER as u64 * 64);
    put(0x24, 3, 16, CAPS + 0x34, ISR, 1);
    put(0x34, 4, 16, 0, DEVICE, DEVICE_SIZE);
    c[0x20..0x24].copy_from_slice(&NOTIFY_MULTIPLIER.to_le_bytes());
    c
}

pub struct Slot {
    pub dev: Virtio,
    command: u16,
    bar: [u32; 2],
    line: u8,
}

impl Slot {
    fn device_id(&self) -> u32 {
        self.dev.backend.device_id() as u32
    }

    /// Where BAR 0 is, while the guest has memory decoding on.
    fn bar_base(&self) -> Option<u64> {
        if self.command & CMD_MEMORY == 0 {
            return None;
        }
        Some((((self.bar[1] as u64) << 32) | self.bar[0] as u64) & !(BAR_SIZE - 1))
    }

    fn config_dword(&self, reg: u64) -> u32 {
        let class = match self.device_id() {
            2 => 0x01_0000, // mass storage, SCSI (as QEMU's virtio-blk)
            3 => 0x07_8000, // simple communication, other
            _ => 0xff_0000,
        };
        match reg {
            0x00 => VENDOR_VIRTIO | ((0x1040 + self.device_id()) << 16),
            0x04 => self.command as u32 | (STATUS_CAP_LIST << 16),
            0x08 => 1 | (class << 8), // revision 1: a modern device
            0x10 => (self.bar[0] & !(BAR_SIZE as u32 - 1)) | 0b100, // 64-bit memory
            0x14 => self.bar[1],
            0x2c => VENDOR_VIRTIO | (self.device_id() << 16),
            0x34 => CAPS as u32,
            0x3c => self.line as u32 | (1 << 8), // INTA
            r if (CAPS as u64..CAPS as u64 + 0x44).contains(&r) => {
                let i = (r - CAPS as u64) as usize;
                u32::from_le_bytes(capabilities()[i..i + 4].try_into().unwrap())
            }
            _ => 0,
        }
    }

    fn config_write(&mut self, reg: u64, value: u32) {
        match reg {
            0x04 => self.command = value as u16 & CMD_WRITABLE,
            0x10 => self.bar[0] = value,
            0x14 => self.bar[1] = value,
            0x3c => self.line = value as u8,
            _ => {} // read-only, or not implemented: ignored
        }
    }

    fn common_read(&self, offset: u64) -> u32 {
        let v = &self.dev;
        let queue = v.queues.get(v.queue_sel as usize).copied();
        let q = queue.unwrap_or_default();
        let lo = |x: u64| x as u32;
        let hi = |x: u64| (x >> 32) as u32;
        match offset {
            0 => v.device_features_sel,
            4 => v.device_features(),
            8 => v.driver_features_sel,
            12 => match v.driver_features_sel {
                0 => v.driver_features as u32,
                1 => (v.driver_features >> 32) as u32,
                _ => 0,
            },
            16 => 0xffff,                     // msix_config: no vector
            18 => v.queues.len() as u32,      // num_queues
            20 => v.status as u32,            // device_status
            21 => 0,                          // config_generation
            22 => v.queue_sel as u32,
            24 => match queue {
                None => 0, // no such queue
                Some(q) if q.num != 0 => q.num,
                Some(_) => crate::vqueue::QUEUE_MAX,
            },
            26 => 0xffff,                     // queue_msix_vector: none
            28 => q.ready as u32,
            30 => v.queue_sel as u32,         // queue_notify_off
            32 => lo(q.desc),
            36 => hi(q.desc),
            40 => lo(q.avail),
            44 => hi(q.avail),
            48 => lo(q.used),
            52 => hi(q.used),
            _ => 0,
        }
    }

    fn common_write(&mut self, offset: u64, value: u32) {
        let v = &mut self.dev;
        let set_lo = |x: &mut u64| *x = (*x & !0xffff_ffff) | value as u64;
        let set_hi = |x: &mut u64| *x = (*x & 0xffff_ffff) | ((value as u64) << 32);
        match offset {
            0 => v.device_features_sel = value,
            8 => v.driver_features_sel = value,
            12 => v.set_driver_features(value),
            20 => v.set_status(value as u8),
            22 => v.queue_sel = value as u16,
            24 | 28 | 32..=52 => {
                let Some(q) = v.queue() else { return };
                if q.ready {
                    return; // a live queue's layout cannot change
                }
                match offset {
                    24 => q.num = value & 0xffff,
                    28 if value == 1 => {
                        if q.num == 0 {
                            q.num = crate::vqueue::QUEUE_MAX;
                        }
                        if Queue::size_ok(q.num) {
                            q.ready = true;
                        } else {
                            v.fail();
                        }
                    }
                    32 => set_lo(&mut q.desc),
                    36 => set_hi(&mut q.desc),
                    40 => set_lo(&mut q.avail),
                    44 => set_hi(&mut q.avail),
                    48 => set_lo(&mut q.used),
                    52 => set_hi(&mut q.used),
                    _ => {}
                }
            }
            _ => {} // read-only or vectors gen does not have
        }
    }

    fn bar_read(&mut self, offset: u64, size: u64) -> u64 {
        if offset < COMMON + COMMON_SIZE {
            // Reading the common configuration has no side effects: lay it
            // out and cut out the bytes asked for, whatever their width.
            const FIELDS: [(u64, usize); 19] = [
                (0, 4), (4, 4), (8, 4), (12, 4), (16, 2), (18, 2), (20, 1), (21, 1), (22, 2), (24, 2),
                (26, 2), (28, 2), (30, 2), (32, 4), (36, 4), (40, 4), (44, 4), (48, 4), (52, 4),
            ];
            let mut bytes = [0u8; COMMON_SIZE as usize + 8];
            for (at, width) in FIELDS {
                let v = self.common_read(at).to_le_bytes();
                let at = at as usize;
                bytes[at..at + width].copy_from_slice(&v[..width]);
            }
            let at = offset as usize;
            let mut v = [0u8; 8];
            v[..size as usize].copy_from_slice(&bytes[at..at + size as usize]);
            return u64::from_le_bytes(v);
        }
        if offset == ISR {
            return self.dev.take_isr() as u64;
        }
        if (DEVICE..DEVICE + DEVICE_SIZE).contains(&offset) {
            let mut v = 0u64;
            for i in 0..size {
                v |= (self.dev.backend.config_read((offset - DEVICE + i) as usize) as u64) << (8 * i);
            }
            return v;
        }
        0
    }

    fn bar_write(&mut self, offset: u64, size: u64, value: u64) {
        if offset < COMMON + COMMON_SIZE {
            self.common_write(offset, value as u32);
            if size == 8 && offset >= 32 {
                self.common_write(offset + 4, (value >> 32) as u32);
            }
        } else if offset >= NOTIFY && (offset - NOTIFY) % NOTIFY_MULTIPLIER as u64 == 0 {
            let q = ((offset - NOTIFY) / NOTIFY_MULTIPLIER as u64) as usize;
            if q < self.dev.queues.len() {
                self.dev.notify(Some(q));
            }
        }
    }
}

#[derive(Default)]
pub struct Pci {
    pub slots: Vec<Slot>,
}

impl Pci {
    /// Plug a device into the next free slot; returns the slot number.
    pub fn add(&mut self, backend: Box<dyn Backend>) -> usize {
        assert!(self.slots.len() < SLOTS_MAX);
        self.slots.push(Slot { dev: Virtio::new(backend), command: 0, bar: [0; 2], line: 0 });
        self.slots.len() - 1
    }

    pub fn irq(slot: usize) -> u32 {
        FIRST_IRQ + slot as u32
    }

    /// The interrupts the devices assert now.
    pub fn asserted(&self) -> impl Iterator<Item = u32> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.dev.interrupt() && s.command & CMD_INTX_DISABLE == 0)
            .map(|(n, _)| Self::irq(n))
    }

    /// Give every device a chance to deliver what it has waiting.
    pub fn pump(&mut self) {
        for s in &mut self.slots {
            s.dev.notify(None);
        }
    }

    /// Which slot's BAR holds `ipa`, and at what offset.
    fn bar_hit(&self, ipa: u64) -> Option<(usize, u64)> {
        self.slots.iter().enumerate().find_map(|(n, s)| {
            let base = s.bar_base()?;
            (ipa >= base && ipa - base < BAR_SIZE).then(|| (n, ipa - base))
        })
    }

    /// Is `ipa` one of the bridge's or a device's registers?
    pub fn claims(&self, ipa: u64) -> bool {
        (ECAM_IPA..ECAM_IPA + ECAM_SIZE).contains(&ipa) || self.bar_hit(ipa).is_some()
    }

    /// The slot that configuration space address `offset` addresses, if
    /// there is a device there (function 0 only).
    fn ecam_slot(&self, offset: u64) -> Option<usize> {
        let device = (offset >> 15) as usize & 31;
        let function = (offset >> 12) & 7;
        (function == 0 && device < self.slots.len()).then_some(device)
    }

    pub fn read(&mut self, ipa: u64, size: u64) -> u64 {
        if (ECAM_IPA..ECAM_IPA + ECAM_SIZE).contains(&ipa) {
            let offset = ipa - ECAM_IPA;
            let Some(n) = self.ecam_slot(offset) else { return mask(size) }; // no device: all ones
            let reg = offset & 0xfff;
            let dword = self.slots[n].config_dword(reg & !3) as u64;
            return (dword >> ((reg & 3) * 8)) & mask(size);
        }
        match self.bar_hit(ipa) {
            Some((n, offset)) => self.slots[n].bar_read(offset, size),
            None => mask(size),
        }
    }

    pub fn write(&mut self, ipa: u64, size: u64, value: u64) {
        if (ECAM_IPA..ECAM_IPA + ECAM_SIZE).contains(&ipa) {
            let offset = ipa - ECAM_IPA;
            let Some(n) = self.ecam_slot(offset) else { return };
            let reg = offset & 0xfff;
            let aligned = reg & !3;
            let shift = (reg & 3) * 8;
            let m = (mask(size.min(4)) << shift) as u32;
            let slot = &mut self.slots[n];
            // Writes narrower than a register keep its other bytes.
            let merged = (slot.config_dword(aligned) & !m) | (((value << shift) as u32) & m);
            slot.config_write(aligned, merged);
            return;
        }
        if let Some((n, offset)) = self.bar_hit(ipa) {
            self.slots[n].bar_write(offset, size, value);
        }
    }
}

fn mask(size: u64) -> u64 {
    if size >= 8 { u64::MAX } else { (1 << (size * 8)) - 1 }
}
