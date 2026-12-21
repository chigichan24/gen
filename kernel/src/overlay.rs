//! Storage a guest's disk is made of, and a copy-on-write layer that lets a
//! guest write a disk gen must not change.
//!
//! On the Pixel 8 the guest's disk is a partition of the phone's own flash
//! (`ufs.rs`). gen reads it and never writes it: `Overlay` keeps whatever
//! the guest writes in RAM, in 4 KiB chunks, and serves later reads from
//! there. The writes are gone when gen restarts, which is what a first
//! boot of Android from the phone's partitions needs; nothing on the phone
//! changes. Pure logic over `Storage`, so verify/ tests it on the host.

// Only the Pixel 8 has a read-only guest disk; verify/ tests it everywhere.
#![cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// The unit a guest's disk is addressed in (virtio-blk sectors).
pub const SECTOR: usize = 512;
/// The unit the overlay keeps.
pub const CHUNK: usize = 4096;
const PER_CHUNK: u64 = (CHUNK / SECTOR) as u64;

/// Something sector-addressed a guest's disk can be.
pub trait Storage {
    /// How many sectors there are.
    fn sectors(&self) -> u64;
    /// Read `count` sectors from `sector`; the caller checked the range.
    fn read(&mut self, sector: u64, count: usize) -> Result<Vec<u8>, &'static str>;
    /// Write whole sectors at `sector`; the caller checked the range.
    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), &'static str>;
    /// Make finished writes durable.
    fn flush(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
}

/// `base`, read-only, with the guest's writes kept in RAM.
pub struct Overlay<S> {
    base: S,
    chunks: BTreeMap<u64, Box<[u8; CHUNK]>>,
    /// The most chunks kept; a write that needs more fails (an I/O error
    /// to the guest) rather than run gen out of memory.
    limit: usize,
}

impl<S: Storage> Overlay<S> {
    pub fn new(base: S, limit_bytes: usize) -> Overlay<S> {
        Overlay { base, chunks: BTreeMap::new(), limit: limit_bytes / CHUNK }
    }

    /// The chunk `c`, read from `base` the first time it is written.
    fn chunk(&mut self, c: u64) -> Result<&mut [u8; CHUNK], &'static str> {
        if !self.chunks.contains_key(&c) {
            if self.chunks.len() >= self.limit {
                return Err("the overlay is full");
            }
            let first = c * PER_CHUNK;
            // The disk may end inside its last chunk.
            let count = PER_CHUNK.min(self.base.sectors() - first) as usize;
            let mut bytes = Box::new([0u8; CHUNK]);
            bytes[..count * SECTOR].copy_from_slice(&self.base.read(first, count)?);
            self.chunks.insert(c, bytes);
        }
        Ok(self.chunks.get_mut(&c).expect("inserted above"))
    }
}

impl<S: Storage> Storage for Overlay<S> {
    fn sectors(&self) -> u64 {
        self.base.sectors()
    }

    fn read(&mut self, sector: u64, count: usize) -> Result<Vec<u8>, &'static str> {
        let mut out = self.base.read(sector, count)?;
        let end = sector + count as u64;
        for (&c, bytes) in self.chunks.range(sector / PER_CHUNK..end.div_ceil(PER_CHUNK)) {
            // The sectors chunk `c` and the request share.
            let from = sector.max(c * PER_CHUNK);
            let to = end.min((c + 1) * PER_CHUNK);
            let src = ((from - c * PER_CHUNK) as usize) * SECTOR;
            let dst = ((from - sector) as usize) * SECTOR;
            let len = ((to - from) as usize) * SECTOR;
            out[dst..dst + len].copy_from_slice(&bytes[src..src + len]);
        }
        Ok(out)
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), &'static str> {
        if data.len() % SECTOR != 0 {
            return Err("not whole sectors");
        }
        let end = sector + (data.len() / SECTOR) as u64;
        let mut s = sector;
        while s < end {
            let c = s / PER_CHUNK;
            let to = end.min((c + 1) * PER_CHUNK);
            let at = ((s - c * PER_CHUNK) as usize) * SECTOR;
            let from = ((s - sector) as usize) * SECTOR;
            let len = ((to - s) as usize) * SECTOR;
            self.chunk(c)?[at..at + len].copy_from_slice(&data[from..from + len]);
            s = to;
        }
        Ok(())
    }
}

/// `base` with the last few `CACHE_CHUNK`-sized pieces it read kept in RAM:
/// reads ahead in big pieces, which costs a storage like UFS about as much
/// as a small read. Writes go through to `base` and into the cache.
pub struct ReadCache<S> {
    base: S,
    /// (first sector, bytes), most recently used last.
    chunks: Vec<(u64, Vec<u8>)>,
    max_chunks: usize,
}

/// Sectors in one cached piece: 256 KiB.
pub const CACHE_CHUNK: u64 = 512;

impl<S: Storage> ReadCache<S> {
    pub fn new(base: S, max_bytes: usize) -> ReadCache<S> {
        ReadCache { base, chunks: Vec::new(), max_chunks: (max_bytes / (CACHE_CHUNK as usize * SECTOR)).max(1) }
    }

    /// The cached piece starting at `first`, read now if it is not cached.
    fn chunk(&mut self, first: u64) -> Result<&Vec<u8>, &'static str> {
        if let Some(i) = self.chunks.iter().position(|(f, _)| *f == first) {
            let c = self.chunks.remove(i);
            self.chunks.push(c);
        } else {
            let count = CACHE_CHUNK.min(self.base.sectors() - first) as usize;
            let bytes = self.base.read(first, count)?;
            if self.chunks.len() >= self.max_chunks {
                self.chunks.remove(0);
            }
            self.chunks.push((first, bytes));
        }
        Ok(&self.chunks.last().expect("pushed").1)
    }
}

impl<S: Storage> Storage for ReadCache<S> {
    fn sectors(&self) -> u64 {
        self.base.sectors()
    }

    fn read(&mut self, sector: u64, count: usize) -> Result<Vec<u8>, &'static str> {
        let end = sector + count as u64;
        let mut out = Vec::with_capacity(count * SECTOR);
        let mut s = sector;
        while s < end {
            let first = s / CACHE_CHUNK * CACHE_CHUNK;
            let to = end.min(first + CACHE_CHUNK);
            let bytes = self.chunk(first)?;
            out.extend_from_slice(&bytes[((s - first) as usize) * SECTOR..((to - first) as usize) * SECTOR]);
            s = to;
        }
        Ok(out)
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), &'static str> {
        self.base.write(sector, data)?;
        let end = sector + (data.len() / SECTOR) as u64;
        for (first, bytes) in self.chunks.iter_mut() {
            let last = *first + (bytes.len() / SECTOR) as u64;
            let (from, to) = (sector.max(*first), end.min(last));
            if from < to {
                let dst = ((from - *first) as usize) * SECTOR;
                let src = ((from - sector) as usize) * SECTOR;
                let len = ((to - from) as usize) * SECTOR;
                bytes[dst..dst + len].copy_from_slice(&data[src..src + len]);
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), &'static str> {
        self.base.flush()
    }
}
