//! virtio-blk: a disk of 512-byte sectors, used by the Store.

use alloc::vec;
use alloc::vec::Vec;

use crate::virtio::{Buf, Device, Queue};

const DEVICE_BLOCK: u32 = 2;
const CONFIG_CAPACITY: usize = 0x100; // u64, in sectors
const T_IN: u32 = 0;
const T_OUT: u32 = 1;
pub const SECTOR: usize = 512;

pub struct Disk {
    device: Device,
    queue: Queue,
    pub sectors: u64,
}

impl Disk {
    pub fn init() -> Option<Disk> {
        let device = Device::find(DEVICE_BLOCK)?;
        device.begin_init();
        let queue = device.queue(0, 8);
        device.finish_init();
        let sectors = device.read(CONFIG_CAPACITY) as u64 | (device.read(CONFIG_CAPACITY + 4) as u64) << 32;
        Some(Disk { device, queue, sectors })
    }

    fn request(&mut self, kind: u32, sector: u64, data: Buf) -> Result<(), &'static str> {
        let mut header = [0u8; 16];
        header[0..4].copy_from_slice(&kind.to_le_bytes());
        header[8..16].copy_from_slice(&sector.to_le_bytes());
        let mut status = [0xffu8];
        self.queue
            .request(&self.device, &mut [Buf::Out(&header), data, Buf::In(&mut status)]);
        if status[0] == 0 { Ok(()) } else { Err("disk I/O error") }
    }

    /// Read `count` sectors starting at `sector`.
    pub fn read(&mut self, sector: u64, count: usize) -> Result<Vec<u8>, &'static str> {
        let mut data = vec![0u8; count * SECTOR];
        self.request(T_IN, sector, Buf::In(&mut data))?;
        Ok(data)
    }

    /// Write whole sectors starting at `sector`; `data` is padded with zeros.
    pub fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), &'static str> {
        let mut padded = data.to_vec();
        padded.resize(data.len().div_ceil(SECTOR).max(1) * SECTOR, 0);
        if (sector + (padded.len() / SECTOR) as u64) > self.sectors {
            return Err("disk full");
        }
        self.request(T_OUT, sector, Buf::Out(&padded))
    }
}
