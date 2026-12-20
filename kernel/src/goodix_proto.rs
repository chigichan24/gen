//! The Goodix Berlin-D touch controller's SPI protocol, as pure functions
//! (no hardware access), so the host can test them (`verify`).
//!
//! Frames (from Google's goodix_brl_spi.c for the Pixel 8):
//! - write: `F0`, a 4-byte big-endian address, then the data;
//! - read: `F1`, the address, three `FF` dummy bytes, then as many clock
//!   bytes as data wanted; the data comes back from byte 8 on.
//!
//! The IC answers reads of its "IC info" block with the addresses of
//! everything else, notably where touch events appear. An event is an
//! 8-byte header (checksummed), then one fixed-size record per finger and a
//! checksum over the records. The host acknowledges an event by writing 0
//! to the first byte of the event area.

use alloc::vec::Vec;

pub const WRITE: u8 = 0xF0;
pub const READ: u8 = 0xF1;
/// Bytes before read data starts: flag, 4 address bytes, 3 dummy bytes.
pub const READ_PREFIX: usize = 8;

/// Boot option register: 8 bytes of 0xAA written and read back confirm the
/// IC answers on the bus.
pub const DEV_CONFIRM: u32 = 0x1_0000;
pub const FW_VERSION: u32 = 0x1_0014;
pub const FW_VERSION_LEN: usize = 28;
pub const IC_INFO: u32 = 0x1_0070;
pub const IC_INFO_MAX: usize = 1024;

pub const HEADER_LEN: usize = 8;
pub const MAX_TOUCHES: usize = 10;

pub fn write_frame(addr: u32, data: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(5 + data.len());
    f.push(WRITE);
    f.extend_from_slice(&addr.to_be_bytes());
    f.extend_from_slice(data);
    f
}

/// The bytes to clock out to read `len` bytes at `addr`; the data comes
/// back at `READ_PREFIX..`.
pub fn read_frame(addr: u32, len: usize) -> Vec<u8> {
    let mut f = Vec::with_capacity(READ_PREFIX + len);
    f.push(READ);
    f.extend_from_slice(&addr.to_be_bytes());
    f.extend_from_slice(&[0xFF; 3]);
    f.resize(READ_PREFIX + len, 0);
    f
}

/// Goodix's "U8 LE" checksum: the byte sum of all but the last two bytes
/// equals the little-endian u16 in the last two. All-zero and all-0xFF
/// buffers never pass (they are what a dead bus returns).
pub fn checksum_ok(data: &[u8]) -> bool {
    if data.len() < 3 || data.iter().all(|&b| b == 0) || data.iter().all(|&b| b == 0xFF) {
        return false;
    }
    let (body, tail) = data.split_at(data.len() - 2);
    let sum = body.iter().fold(0u16, |s, &b| s.wrapping_add(b as u16));
    sum == u16::from_le_bytes([tail[0], tail[1]])
}

fn u16_at(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*d.get(i)?, *d.get(i + 1)?]))
}

fn u32_at(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes([*d.get(i)?, *d.get(i + 1)?, *d.get(i + 2)?, *d.get(i + 3)?]))
}

/// What gen needs from the IC info block.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IcInfo {
    pub cmd_addr: u32,
    pub touch_data_addr: u32,
    pub point_struct_len: u16,
    pub esd_addr: u32,
    pub screen_max_x: u16,
    pub screen_max_y: u16,
}

/// Parse a whole IC info block (its first two bytes are its length).
/// The parameter part before the addresses has five counted lists of u16,
/// so the fixed fields after it are found by walking those counts.
pub fn parse_ic_info(d: &[u8]) -> Option<IcInfo> {
    let len = u16_at(d, 0)? as usize;
    if len != d.len() || len > IC_INFO_MAX || !checksum_ok(d) {
        return None;
    }
    // length (2) + version (16) + feature (10), then param: 4 counts of
    // channels, then five lists, each a count byte and that many u16.
    let mut at = 2 + 16 + 10 + 4;
    for _ in 0..5 {
        let n = *d.get(at)? as usize;
        if n > 8 {
            return None;
        }
        at += 1 + 2 * n;
    }
    let misc = at;
    let info = IcInfo {
        cmd_addr: u32_at(d, misc)?,
        touch_data_addr: u32_at(d, misc + 44)?,
        point_struct_len: u16_at(d, misc + 50)?,
        esd_addr: u32_at(d, misc + 110)?,
        screen_max_x: u16_at(d, misc + 122 + 16)?,
        screen_max_y: u16_at(d, misc + 122 + 18)?,
    };
    if info.cmd_addr == 0 || info.touch_data_addr == 0 || info.point_struct_len < 8 {
        return None;
    }
    Some(info)
}

/// The bytes to read for one event with up to `MAX_TOUCHES` fingers.
pub fn event_len(info: &IcInfo) -> usize {
    HEADER_LEN + info.point_struct_len as usize * MAX_TOUCHES + 2
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Nothing new since the last acknowledgement.
    None,
    /// Fingers down, at most `MAX_TOUCHES`; (id, x, y) in panel pixels.
    Touch { count: usize, points: [(u8, u16, u16); MAX_TOUCHES] },
    /// The IC asks for something (config, reset, ...): `request` byte.
    Request(u8),
    /// Something else, or a bad checksum.
    Other,
}

/// Decode an event read from the touch data address.
pub fn parse_event(d: &[u8], point_struct_len: usize) -> Event {
    let Some(head) = d.get(..HEADER_LEN) else { return Event::Other };
    let kind = head[0] >> 4;
    if kind == 0 {
        return Event::None;
    }
    if !checksum_ok(head) {
        return Event::Other;
    }
    if kind & 0x8 != 0 {
        let count = (head[2] & 0x0F) as usize;
        if count > MAX_TOUCHES {
            return Event::Other;
        }
        let mut points = [(0u8, 0u16, 0u16); MAX_TOUCHES];
        if count == 0 {
            // The lift frame still carries the last finger's record, with
            // no checksum: keep it as a hint (a tap shorter than one poll
            // shows only this frame).
            if let Some(r) = d.get(HEADER_LEN..HEADER_LEN + 6) {
                points[0] = (r[0] >> 4, u16::from_le_bytes([r[2], r[3]]), u16::from_le_bytes([r[4], r[5]]));
            }
        }
        if count > 0 {
            let Some(body) = d.get(HEADER_LEN..HEADER_LEN + count * point_struct_len + 2) else {
                return Event::Other;
            };
            if !checksum_ok(body) {
                return Event::Other;
            }
            for (i, p) in points.iter_mut().take(count).enumerate() {
                let r = &body[i * point_struct_len..];
                *p = (r[0] >> 4, u16::from_le_bytes([r[2], r[3]]), u16::from_le_bytes([r[4], r[5]]));
            }
        }
        return Event::Touch { count, points };
    }
    if kind & 0x4 != 0 {
        return Event::Request(head[2]);
    }
    Event::Other
}

/// Turns a stream of events into taps: a tap is where the first finger was
/// last seen when all fingers lift (or, if the finger was never seen down
/// between two polls, where the lift frame says it was).
#[derive(Default)]
pub struct Taps {
    last: Option<(u16, u16)>,
}

impl Taps {
    pub fn feed(&mut self, event: &Event) -> Option<(u16, u16)> {
        match *event {
            Event::Touch { count: 0, points } => {
                let hint = (points[0].1, points[0].2);
                self.last.take().or((hint != (0, 0)).then_some(hint))
            }
            Event::Touch { points, .. } => {
                self.last = Some((points[0].1, points[0].2));
                None
            }
            _ => None,
        }
    }
}
