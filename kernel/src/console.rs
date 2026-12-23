//! virtio-console: a byte pipe to the host, used for the model backend and
//! for an external provider (messages are lines of JSON), and for the
//! debug bridge (raw bytes; `debug_bridge.rs`).
//!
//! The consoles of the debug bridge, the camera and the microphone are told
//! apart by their bus: QEMU is started with
//! `virtio-serial-device,max_ports=1` for the bridge
//! (`tools/qemu.py --bridge`), `max_ports=2` for the camera (`--camera`) and
//! `max_ports=3` for the microphone (`--mic`), and every other bus keeps
//! QEMU's default of 31 ports. The host links are counted without them, so
//! adding one does not move the others.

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

/// What a console is for, by the size of its bus.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// A host link: the model, then the external provider.
    Host,
    /// The debug bridge (`max_ports=1`).
    Bridge,
    /// A camera's frame source (`max_ports=2`, docs/camera.md).
    Camera,
    /// A microphone's sound source (`max_ports=3`, docs/voice.md).
    Mic,
}

fn role(device: &Device) -> Role {
    match device.config(CONFIG_MAX_NR_PORTS) {
        1 => Role::Bridge,
        2 => Role::Camera,
        3 => Role::Mic,
        _ => Role::Host,
    }
}

/// The `n`th console with this role.
fn find(n: usize, wanted: Role) -> Option<Device> {
    (0..)
        .map_while(|i| Device::find_nth(DEVICE_CONSOLE, i))
        .filter(|d| role(d) == wanted)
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
        Self::open(find(n, Role::Host)?)
    }

    /// The debug bridge's console, if QEMU was given one.
    pub fn init_bridge() -> Option<Console> {
        Self::open(find(0, Role::Bridge)?)
    }

    /// The camera's console, if QEMU was given one.
    pub fn init_camera() -> Option<Console> {
        Self::open(find(0, Role::Camera)?)
    }

    /// The microphone's console, if QEMU was given one.
    pub fn init_mic() -> Option<Console> {
        Self::open(find(0, Role::Mic)?)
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
