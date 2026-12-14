//! A virtio GPU that gen gives a guest: a 2D display with one scanout and
//! no 3D (virtio 1.2 specification, section 5.7). Android insists on a
//! display: without `/dev/dri/card0` its compositor (SurfaceFlinger) aborts
//! and takes the rest of the system down with it, again and again.
//!
//! gen answers every 2D command and shows nothing: the guest renders into
//! its own memory and gen never reads it. Commands that need 3D or blobs
//! (features gen does not offer) get an error; a malformed request breaks
//! the device.

use crate::vdev::Backend;
use crate::vqueue::{read_guest, write_guest, Buffer, Queue};

/// The display's size, a phone's (Cuttlefish's default too).
pub const WIDTH: u32 = 720;
pub const HEIGHT: u32 = 1280;

const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_RESOURCE_DETACH_BACKING: u32 = 0x0107;
const CMD_UPDATE_CURSOR: u32 = 0x0300;
const CMD_MOVE_CURSOR: u32 = 0x0301;
const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const RESP_ERR_UNSPEC: u32 = 0x1200;
const FLAG_FENCE: u32 = 1;
const FLAG_INFO_RING_IDX: u32 = 2;
/// Every request and response starts with this header.
const HEADER: usize = 24;
const MAX_SCANOUTS: usize = 16;

pub struct VirtioGpu;

/// The response to the request with header `request`: the fence (and its
/// context and ring) is echoed, so the driver's fence signals.
fn response(request: &[u8; HEADER], kind: u32) -> [u8; HEADER] {
    let mut r = *request;
    r[0..4].copy_from_slice(&kind.to_le_bytes());
    let flags = u32::from_le_bytes(request[4..8].try_into().unwrap()) & (FLAG_FENCE | FLAG_INFO_RING_IDX);
    r[4..8].copy_from_slice(&flags.to_le_bytes());
    r
}

/// The control command `kind`'s answer, as long as it gets.
fn answer(request: &[u8; HEADER], kind: u32) -> alloc::vec::Vec<u8> {
    match kind {
        CMD_GET_DISPLAY_INFO => {
            let mut r = response(request, RESP_OK_DISPLAY_INFO).to_vec();
            r.resize(HEADER + MAX_SCANOUTS * 24, 0);
            // Scanout 0: rect (0, 0, WIDTH, HEIGHT), enabled.
            let mode = &mut r[HEADER..HEADER + 24];
            mode[8..12].copy_from_slice(&WIDTH.to_le_bytes());
            mode[12..16].copy_from_slice(&HEIGHT.to_le_bytes());
            mode[16..20].copy_from_slice(&1u32.to_le_bytes());
            r
        }
        CMD_RESOURCE_CREATE_2D..=CMD_RESOURCE_DETACH_BACKING => response(request, RESP_OK_NODATA).to_vec(),
        _ => response(request, RESP_ERR_UNSPEC).to_vec(),
    }
}

/// The first `HEADER` bytes the driver wrote, across buffers.
fn header(readable: &[Buffer]) -> Option<[u8; HEADER]> {
    let mut h = [0u8; HEADER];
    let mut at = 0;
    for b in readable {
        let n = (b.len as usize).min(HEADER - at);
        read_guest(b.addr, &mut h[at..at + n])?;
        at += n;
        if at == HEADER {
            return Some(h);
        }
    }
    None
}

impl Backend for VirtioGpu {
    fn device_id(&self) -> u16 {
        16
    }

    /// controlq and cursorq.
    fn num_queues(&self) -> usize {
        2
    }

    /// events_read, events_clear, num_scanouts (1), num_capsets (0).
    fn config_read(&self, offset: usize) -> u8 {
        if offset == 8 { 1 } else { 0 }
    }

    fn process(&mut self, queues: &mut [Queue], _q: Option<usize>) -> Option<bool> {
        let mut used = false;
        for (index, q) in queues.iter_mut().enumerate() {
            while let Some(head) = q.next_available()? {
                let chain = q.chain(head)?;
                // What the driver wrote, then room for the answer.
                let split = chain.iter().position(|b| b.writable).unwrap_or(chain.len());
                let (readable, writable) = chain.split_at(split);
                if writable.iter().any(|b| !b.writable) {
                    return None;
                }
                let h = header(readable)?;
                let kind = u32::from_le_bytes(h[0..4].try_into().unwrap());
                let mut written = 0u32;
                if index == 0 {
                    let r = answer(&h, kind);
                    let room = writable.first().filter(|b| b.len as usize >= r.len())?;
                    write_guest(room.addr, &r)?;
                    written = r.len() as u32;
                } else if !matches!(kind, CMD_UPDATE_CURSOR | CMD_MOVE_CURSOR) {
                    return None;
                }
                q.put_used(head, written)?;
                used = true;
            }
        }
        Some(used)
    }
}
