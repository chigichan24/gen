//! A disk of 512-byte sectors, like `kernel/src/blk.rs`, kept by the page
//! in localStorage instead of on virtio-blk.

use alloc::vec;
use alloc::vec::Vec;

pub const SECTOR: usize = 512;
const SECTORS: u64 = 2048; // 1 MiB

static mut IMAGE: Vec<u8> = Vec::new();

/// The page hands over the saved image (or nothing) before boot.
#[unsafe(no_mangle)]
pub extern "C" fn gen_set_disk(ptr: *const u8, len: usize) {
    let mut image = if len == 0 { Vec::new() } else { crate::web::take_bytes(ptr, len) };
    image.resize(SECTORS as usize * SECTOR, 0);
    // SAFETY: single thread, before boot.
    unsafe { IMAGE = image };
}

pub struct Disk {
    pub sectors: u64,
}

impl Disk {
    pub fn init() -> Option<Disk> {
        // SAFETY: single thread.
        unsafe {
            if IMAGE.is_empty() {
                IMAGE = vec![0; SECTORS as usize * SECTOR];
            }
        }
        Some(Disk { sectors: SECTORS })
    }

    pub fn read(&mut self, sector: u64, count: usize) -> Result<Vec<u8>, &'static str> {
        let start = sector as usize * SECTOR;
        let end = start + count * SECTOR;
        // SAFETY: single thread.
        let image = unsafe { &IMAGE };
        image.get(start..end).map(<[u8]>::to_vec).ok_or("disk I/O error")
    }

    pub fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), &'static str> {
        let mut padded = data.to_vec();
        padded.resize(data.len().div_ceil(SECTOR).max(1) * SECTOR, 0);
        if (sector + (padded.len() / SECTOR) as u64) > self.sectors {
            return Err("disk full");
        }
        let start = sector as usize * SECTOR;
        // SAFETY: single thread.
        unsafe {
            IMAGE[start..start + padded.len()].copy_from_slice(&padded);
            crate::web::disk_written(&IMAGE);
        }
        Ok(())
    }
}
