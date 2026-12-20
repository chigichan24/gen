//! A streaming PNG encoder for screenshots, as pure code so the host can
//! test it (`verify`).
//!
//! The image is 8-bit RGB with no filtering, and the zlib stream uses
//! stored (uncompressed) deflate blocks: simple and fast, at about the size
//! of the raw pixels. It is produced piece by piece, so a 1080 x 2400
//! panel never needs a second copy in memory. A PNG may split its image
//! data over any number of IDAT chunks, so each piece is one IDAT chunk
//! holding one deflate block.

use alloc::vec::Vec;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
/// A stored deflate block holds at most this many bytes.
const BLOCK_MAX: usize = 65535;
/// Bytes around a block's data: chunk length, type and CRC (12), block
/// header (5), zlib header (2) and Adler-32 (4).
const OVERHEAD: usize = 12 + 5 + 2 + 4;

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

pub fn crc32(parts: &[&[u8]]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for part in parts {
        for &b in *part {
            c = CRC_TABLE[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
        }
    }
    !c
}

fn chunk(kind: &[u8; 4], data: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

#[derive(PartialEq, Eq)]
enum State {
    Header,
    Data,
    End,
    Done,
}

/// Encodes a `width` x `height` image whose rows `row` fills in, as RGB
/// bytes (3 per pixel).
pub struct Encoder<F: FnMut(u32, &mut [u8])> {
    width: u32,
    height: u32,
    row: F,
    y: u32,
    /// Filtered rows not yet sent.
    pending: Vec<u8>,
    adler: (u32, u32),
    state: State,
    zlib_header_sent: bool,
}

impl<F: FnMut(u32, &mut [u8])> Encoder<F> {
    pub fn new(width: u32, height: u32, row: F) -> Self {
        Encoder { width, height, row, y: 0, pending: Vec::new(), adler: (1, 0), state: State::Header, zlib_header_sent: false }
    }

    fn row_bytes(&self) -> usize {
        1 + 3 * self.width as usize
    }

    /// The next piece of the file, at most `max` bytes (`max` should be at
    /// least a few hundred), or `None` once it is all out.
    pub fn next_chunk(&mut self, max: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        match self.state {
            State::Header => {
                out.extend_from_slice(&SIGNATURE);
                let mut ihdr = Vec::with_capacity(13);
                ihdr.extend_from_slice(&self.width.to_be_bytes());
                ihdr.extend_from_slice(&self.height.to_be_bytes());
                // 8-bit RGB, deflate, no filter method extras, no interlace.
                ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
                chunk(b"IHDR", &ihdr, &mut out);
                self.state = State::Data;
            }
            State::Data => {
                let size = BLOCK_MAX.min(max.saturating_sub(OVERHEAD).max(1));
                while self.pending.len() < size && self.y < self.height {
                    let start = self.pending.len();
                    self.pending.resize(start + self.row_bytes(), 0);
                    // Filter type 0 (none), then the pixels.
                    (self.row)(self.y, &mut self.pending[start + 1..]);
                    self.y += 1;
                }
                let take = size.min(self.pending.len());
                let last = self.y == self.height && take == self.pending.len();
                let mut idat = Vec::with_capacity(take + 11);
                if !self.zlib_header_sent {
                    // Deflate, 32 KiB window, no dictionary, fastest.
                    idat.extend_from_slice(&[0x78, 0x01]);
                    self.zlib_header_sent = true;
                }
                idat.push(last as u8); // BFINAL, BTYPE 00 (stored)
                idat.extend_from_slice(&(take as u16).to_le_bytes());
                idat.extend_from_slice(&(!(take as u16)).to_le_bytes());
                let (mut a, mut b) = self.adler;
                for &byte in &self.pending[..take] {
                    a = (a + byte as u32) % 65521;
                    b = (b + a) % 65521;
                }
                self.adler = (a, b);
                idat.extend_from_slice(&self.pending[..take]);
                self.pending.drain(..take);
                if last {
                    idat.extend_from_slice(&((b << 16) | a).to_be_bytes());
                    self.state = State::End;
                }
                chunk(b"IDAT", &idat, &mut out);
            }
            State::End => {
                chunk(b"IEND", &[], &mut out);
                self.state = State::Done;
            }
            State::Done => return None,
        }
        Some(out)
    }
}
