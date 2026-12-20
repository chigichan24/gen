//! A virtio block device that gen gives a guest: the disk an Android guest
//! boots from, passed through from the host's disk with id
//! `blk::GUEST_DISK_ID` (virtio 1.2 specification, section 5.2).
//!
//! The guest's requests are served one buffer at a time from the disk's
//! `Storage` (gen's own virtio-blk driver under QEMU, a UFS partition with
//! a RAM overlay on the Pixel 8), synchronously, while the guest waits. Every buffer
//! address is checked like any other guest address (`vqueue.rs`), every
//! sector against the disk's size; a request gen does not know gets
//! "unsupported", a malformed chain breaks the device.

use alloc::vec::Vec;

use crate::overlay::{Storage, SECTOR};
use alloc::boxed::Box;
use crate::vdev::Backend;
use crate::vqueue::{read_guest, write_guest, Buffer, Queue};

const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;
/// The guest sees this id.
const ID: &[u8] = b"gen-android";
/// The most gen reads or writes in one request to its own disk.
const CHUNK: usize = 64 * 1024;

pub struct VirtioBlk {
    disk: Box<dyn Storage>,
}

/// The guest disk's traffic, for the debug bridge's `guest stats`:
/// requests, bytes and counter ticks spent, for reads and for writes.
#[derive(Default, Clone, Copy)]
pub struct DiskStats {
    pub reads: u64,
    pub read_bytes: u64,
    pub read_ticks: u64,
    pub writes: u64,
    pub write_bytes: u64,
    pub write_ticks: u64,
    pub flushes: u64,
}

static mut STATS: DiskStats = DiskStats { reads: 0, read_bytes: 0, read_ticks: 0, writes: 0, write_bytes: 0, write_ticks: 0, flushes: 0 };

pub fn stats() -> DiskStats {
    // SAFETY: one core.
    unsafe { *(&raw const STATS) }
}

fn now() -> u64 {
    let c: u64;
    // SAFETY: reading the physical counter has no side effects.
    unsafe { core::arch::asm!("mrs {}, cntpct_el0", out(reg) c) };
    c
}

impl VirtioBlk {
    pub fn new(disk: Box<dyn Storage>) -> VirtioBlk {
        VirtioBlk { disk }
    }

    /// Serve one request; returns its status and how many bytes gen wrote
    /// into the guest's buffers before the status byte.
    fn serve(&mut self, kind: u32, sector: u64, data: &[Buffer]) -> Option<(u8, u32)> {
        match kind {
            T_IN | T_OUT => {
                let mut sector = sector;
                let mut written = 0u32;
                for b in data {
                    if b.writable != (kind == T_IN) {
                        return None;
                    }
                    if b.len as usize % SECTOR != 0 {
                        return Some((S_IOERR, written));
                    }
                    let mut done = 0usize;
                    while done < b.len as usize {
                        let n = (b.len as usize - done).min(CHUNK);
                        let count = (n / SECTOR) as u64;
                        if sector.checked_add(count).is_none_or(|end| end > self.disk.sectors()) {
                            return Some((S_IOERR, written));
                        }
                        let ipa = b.addr + done as u64;
                        let start = now();
                        // SAFETY: one core.
                        let st = unsafe { &mut *(&raw mut STATS) };
                        if kind == T_IN {
                            st.reads += 1;
                            st.read_bytes += n as u64;
                            let Ok(bytes) = self.disk.read(sector, n / SECTOR) else { return Some((S_IOERR, written)) };
                            write_guest(ipa, &bytes)?;
                            written += n as u32;
                            st.read_ticks += now() - start;
                        } else {
                            st.writes += 1;
                            st.write_bytes += n as u64;
                            let mut bytes = alloc::vec![0; n];
                            read_guest(ipa, &mut bytes)?;
                            if self.disk.write(sector, &bytes).is_err() {
                                return Some((S_IOERR, written));
                            }
                            st.write_ticks += now() - start;
                        }
                        sector += count;
                        done += n;
                    }
                }
                Some((S_OK, written))
            }
            T_FLUSH => {
                // SAFETY: one core.
                unsafe { (*(&raw mut STATS)).flushes += 1 };
                Some((if self.disk.flush().is_ok() { S_OK } else { S_IOERR }, 0))
            }
            T_GET_ID => {
                let Some(b) = data.first().filter(|b| b.writable) else { return None };
                let n = ID.len().min(b.len as usize);
                write_guest(b.addr, &ID[..n])?;
                Some((S_OK, n as u32))
            }
            _ => Some((S_UNSUPP, 0)),
        }
    }
}

impl Backend for VirtioBlk {
    fn device_id(&self) -> u16 {
        2
    }

    fn num_queues(&self) -> usize {
        1
    }

    /// `capacity`, in 512-byte sectors, is the first field; the rest is 0.
    fn config_read(&self, offset: usize) -> u8 {
        if offset < 8 { (self.disk.sectors() >> (8 * offset)) as u8 } else { 0 }
    }

    fn process(&mut self, queues: &mut [Queue], _q: Option<usize>) -> Option<bool> {
        let q = &mut queues[0];
        let mut used = false;
        while let Some(head) = q.next_available()? {
            let chain = q.chain(head)?;
            // A header the device reads, data, and a status byte it writes.
            let (header, rest) = chain.split_first()?;
            let (status, data) = rest.split_last()?;
            if header.writable || header.len < 16 || !status.writable || status.len < 1 {
                return None;
            }
            let mut h = [0u8; 16];
            read_guest(header.addr, &mut h)?;
            let kind = u32::from_le_bytes(h[0..4].try_into().unwrap());
            let sector = u64::from_le_bytes(h[8..16].try_into().unwrap());
            let data: Vec<Buffer> = data.to_vec();
            let (result, written) = self.serve(kind, sector, &data)?;
            write_guest(status.addr, &[result])?;
            q.put_used(head, written + 1)?;
            used = true;
        }
        Some(used)
    }
}
