//! virtio-blk: a disk of 512-byte sectors, used by the Store, and the disk
//! a guest of the hypervisor boots from, which gen passes through
//! (`vblk.rs`). The two are told apart by the id the host gave each
//! (QEMU's `serial=`): the guest's is `GUEST_DISK_ID`, and the Store never
//! touches it.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::virtio::{Buf, Device, Queue};

const DEVICE_BLOCK: u32 = 2;
const CONFIG_CAPACITY: usize = 0x100; // u64, in sectors
const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_GET_ID: u32 = 8;
/// The id of the disk that belongs to the guest.
pub const GUEST_DISK_ID: &str = "gen-guest";
/// The id of the disk with gen's own model.
const MODEL_DISK_ID: &str = "gen-model";
pub const SECTOR: usize = 512;

pub struct Disk {
    device: Device,
    queue: Queue,
    pub sectors: u64,
    /// What the host calls this disk (empty if it gave no id).
    pub id: String,
}

/// Every disk, set up once (setting one up resets it, which must not
/// happen under a user), until the Store or the guest takes it.
static mut DISKS: Option<Vec<Disk>> = None;

fn take(wanted: impl Fn(&Disk) -> bool) -> Option<Disk> {
    let disks = disks();
    let i = disks.iter().position(wanted)?;
    Some(disks.remove(i))
}

fn disks() -> &'static mut Vec<Disk> {
    // SAFETY: one core; only gen's main flow sets up disks, and no caller
    // keeps the reference.
    unsafe { (*(&raw mut DISKS)).get_or_insert_with(|| (0..).map_while(Disk::nth).collect()) }
}

impl Disk {
    /// The Store's disk: the first with no other owner.
    pub fn init() -> Option<Disk> {
        take(|d| d.id != GUEST_DISK_ID && d.id != MODEL_DISK_ID)
    }

    #[cfg_attr(feature = "board-pixel8", allow(dead_code))]
    pub fn has_model() -> bool {
        disks().iter().any(|d| d.id == MODEL_DISK_ID)
    }

    /// The disk with gen's own model (local_model.rs), if any. Taken once.
    #[cfg_attr(feature = "board-pixel8", allow(dead_code))]
    pub fn model() -> Option<Disk> {
        take(|d| d.id == MODEL_DISK_ID)
    }

    /// The disk the host gave the guest, if any.
    pub fn guest() -> Option<Disk> {
        take(|d| d.id == GUEST_DISK_ID)
    }

    fn nth(n: usize) -> Option<Disk> {
        let device = Device::find_nth(DEVICE_BLOCK, n)?;
        device.begin_init();
        let queue = device.queue(0, 8);
        device.finish_init();
        let sectors = device.read(CONFIG_CAPACITY) as u64 | (device.read(CONFIG_CAPACITY + 4) as u64) << 32;
        let mut disk = Disk { device, queue, sectors, id: String::new() };
        let mut id = [0u8; 20];
        if disk.request(T_GET_ID, 0, Buf::In(&mut id)).is_ok() {
            let end = id.iter().position(|&b| b == 0).unwrap_or(id.len());
            disk.id = String::from_utf8_lossy(&id[..end]).into_owned();
        }
        Some(disk)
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

impl crate::overlay::Storage for Disk {
    fn sectors(&self) -> u64 {
        self.sectors
    }

    fn read(&mut self, sector: u64, count: usize) -> Result<Vec<u8>, &'static str> {
        Disk::read(self, sector, count)
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), &'static str> {
        Disk::write(self, sector, data)
    }
}
