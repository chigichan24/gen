//! virtio-console: a byte pipe to the host, used for the model backend and
//! for an external provider (messages are lines of JSON), and for the
//! debug bridge (raw bytes; `debug_bridge.rs`).
//!
//! The debug bridge's console is told apart by its bus: QEMU is started
//! with `virtio-serial-device,max_ports=1` for it (`tools/qemu.py
//! --bridge`), and every other bus keeps QEMU's default of 31 ports. The
//! host links are counted without it, so adding the bridge does not move
//! them.

use alloc::alloc::{alloc_zeroed, Layout};
use alloc::string::String;
use alloc::vec::Vec;

use crate::virtio::{Buf, Device, Queue};

const DEVICE_CONSOLE: u32 = 3;
const RX_BUF: usize = 1024;
const RX_COUNT: u16 = 16;
/// Offset of `max_nr_ports` in the virtio-console configuration. QEMU
/// fills it in for every bus, and offers the multiport feature only when
/// it is more than one.
const CONFIG_MAX_NR_PORTS: usize = 4;
/// The bus size that marks the debug bridge's console.
const BRIDGE_PORTS: u32 = 1;

fn is_bridge(device: &Device) -> bool {
    device.config(CONFIG_MAX_NR_PORTS) == BRIDGE_PORTS
}

/// The `n`th console with (`bridge`) or without the bridge mark.
fn find(n: usize, bridge: bool) -> Option<Device> {
    (0..)
        .map_while(|i| Device::find_nth(DEVICE_CONSOLE, i))
        .filter(|d| is_bridge(d) == bridge)
        .nth(n)
}

pub struct Console {
    device: Device,
    rx: Queue,
    tx: Queue,
    pool: *mut u8,
    pending: Vec<u8>,
}

impl Console {
    /// The first console: the host link (model backend, toolchain).
    pub fn init() -> Option<Console> {
        Self::init_nth(0)
    }

    /// The `n`th console in QEMU command-line order. The second one, if
    /// present, is the external provider link (docs/providers.md).
    pub fn init_nth(n: usize) -> Option<Console> {
        Self::open(find(n, false)?)
    }

    /// The debug bridge's console, if QEMU was given one.
    pub fn init_bridge() -> Option<Console> {
        Self::open(find(0, true)?)
    }

    fn open(device: Device) -> Option<Console> {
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

    /// Send raw bytes.
    pub fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(4096) {
            self.tx.request(&self.device, &mut [Buf::Out(chunk)]);
        }
    }

    /// Append every byte that has arrived to `out`.
    pub fn read(&mut self, out: &mut Vec<u8>) {
        self.receive();
        out.append(&mut self.pending);
    }

    fn receive(&mut self) {
        while let Some((id, len)) = self.rx.pop_used() {
            // SAFETY: descriptor `id` covers slot `id` of the pool.
            let data = unsafe { core::slice::from_raw_parts(self.pool.add(id as usize * RX_BUF), len as usize) };
            self.pending.extend_from_slice(data);
            self.rx.recycle(&self.device, id);
        }
    }

    /// Return the next complete line, if one has arrived.
    pub fn try_line(&mut self) -> Option<String> {
        self.receive();
        let end = self.pending.iter().position(|&b| b == b'\n')?;
        let line: Vec<u8> = self.pending.drain(..=end).collect();
        Some(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned())
    }
}
