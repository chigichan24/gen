//! virtio-console: a byte pipe to the host, used for the model backend.
//! Messages are lines of JSON.

use alloc::alloc::{alloc_zeroed, Layout};
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;

use crate::virtio::{Buf, Device, Queue};

const DEVICE_CONSOLE: u32 = 3;
const RX_BUF: usize = 1024;
const RX_COUNT: u16 = 16;

pub struct Console {
    device: Device,
    rx: Queue,
    tx: Queue,
    pool: *mut u8,
    pending: Vec<u8>,
}

impl Console {
    pub fn init() -> Option<Console> {
        let device = Device::find(DEVICE_CONSOLE)?;
        device.begin_init();
        let mut rx = device.queue(0, RX_COUNT);
        let tx = device.queue(1, 4);
        device.finish_init();
        let layout = Layout::from_size_align(RX_BUF * RX_COUNT as usize, 4096).ok()?;
        // SAFETY: non-zero size; the pool lives as long as the device.
        let pool = unsafe { alloc_zeroed(layout) };
        rx.post_receive_buffers(&device, pool, RX_BUF, RX_COUNT);
        Some(Console { device, rx, tx, pool, pending: Vec::new() })
    }

    /// Send one line (a newline is added).
    pub fn send_line(&mut self, line: &str) {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        // The device reads at most a few KiB per buffer on some hosts; send
        // in chunks to stay safe.
        for chunk in bytes.chunks(4096) {
            self.tx.request(&self.device, &mut [Buf::Out(chunk)]);
        }
    }

    /// Return the next complete line, if one has arrived.
    pub fn try_line(&mut self) -> Option<String> {
        while let Some((id, len)) = self.rx.pop_used() {
            // SAFETY: descriptor `id` covers slot `id` of the pool.
            let data = unsafe { core::slice::from_raw_parts(self.pool.add(id as usize * RX_BUF), len as usize) };
            self.pending.extend_from_slice(data);
            self.rx.recycle(&self.device, id);
        }
        let end = self.pending.iter().position(|&b| b == b'\n')?;
        let line: Vec<u8> = self.pending.drain(..=end).collect();
        Some(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned())
    }

    /// Wait for the next line, sleeping between timer ticks.
    pub fn read_line(&mut self) -> String {
        loop {
            if let Some(line) = self.try_line() {
                return line;
            }
            // SAFETY: sleeps until the next interrupt.
            unsafe { asm!("wfi") };
        }
    }
}
