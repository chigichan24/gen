//! Network interfaces: things that carry Ethernet frames.

use alloc::alloc::{alloc_zeroed, Layout};
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::virtio::{Buf, Device, Queue};

/// The largest frame, without its checksum: 1500 bytes of IP and a header.
pub const MAX_FRAME: usize = 1514;

pub trait Nic {
    /// The next frame that arrived, if any.
    fn receive(&mut self) -> Option<Vec<u8>>;
    fn send(&mut self, frame: &[u8]);
    /// Can frames go anywhere now?
    fn connected(&self) -> bool {
        true
    }
    /// The address its frames must carry, if gen cannot choose one.
    fn address(&self) -> Option<[u8; 6]> {
        None
    }
    /// Called while waiting for a frame.
    fn idle(&mut self) {
        core::hint::spin_loop();
    }
}

const DEVICE_NET: u32 = 1;
/// virtio-net puts this many bytes before every frame; all zero means "a
/// plain frame", the only kind there is without optional features.
const HEADER: usize = 12;
const RX_BUF: usize = 2048;
const RX_COUNT: u16 = 32;

/// QEMU's network card.
pub struct VirtioNet {
    device: Device,
    rx: Queue,
    tx: Queue,
    pool: *mut u8,
}

impl VirtioNet {
    pub fn init() -> Option<VirtioNet> {
        let device = Device::find(DEVICE_NET)?;
        device.begin_init();
        let mut rx = device.queue(0, RX_COUNT);
        let tx = device.queue(1, 4);
        device.finish_init();
        let layout = Layout::from_size_align(RX_BUF * RX_COUNT as usize, 4096).ok()?;
        // SAFETY: non-zero size; the pool lives as long as the device.
        let pool = unsafe { alloc_zeroed(layout) };
        if pool.is_null() {
            return None;
        }
        rx.post_receive_buffers(&device, pool, RX_BUF, RX_COUNT);
        Some(VirtioNet { device, rx, tx, pool })
    }
}

impl Nic for VirtioNet {
    fn receive(&mut self) -> Option<Vec<u8>> {
        let (id, len) = self.rx.pop_used()?;
        let len = (len as usize).min(RX_BUF);
        // SAFETY: descriptor `id` covers slot `id` of the pool.
        let data = unsafe { core::slice::from_raw_parts(self.pool.add(id as usize * RX_BUF), len) };
        let frame = data.get(HEADER..).unwrap_or(&[]).to_vec();
        self.rx.recycle(&self.device, id);
        Some(frame)
    }

    fn send(&mut self, frame: &[u8]) {
        self.tx.request(&self.device, &mut [Buf::Out(&[0; HEADER]), Buf::Out(frame)]);
    }
}

/// A host that passes frames on, over the debug bridge's
/// `localabstract:gen-net` stream (tools/net_host.py): how a phone reaches
/// the network before its own radio works. The host sees what any router
/// on the way sees, TLS records. Each frame follows its length, 4 bytes,
/// big endian, as on QEMU's `-netdev stream`.
pub struct BridgeNet {
    pipe: crate::debug_bridge::PipeLink,
    pending: Vec<u8>,
}

impl BridgeNet {
    pub fn init() -> Option<BridgeNet> {
        Some(BridgeNet { pipe: crate::debug_bridge::net_link()?, pending: Vec::new() })
    }
}

impl Nic for BridgeNet {
    fn receive(&mut self) -> Option<Vec<u8>> {
        self.pipe.read(&mut self.pending);
        let len = u32::from_be_bytes(self.pending.get(..4)?.try_into().ok()?) as usize;
        if len > MAX_FRAME {
            // Out of step with the host: drop what is here and start over.
            self.pending.clear();
            return None;
        }
        self.pending.get(..4 + len)?;
        let frame = self.pending[4..4 + len].to_vec();
        self.pending.drain(..4 + len);
        Some(frame)
    }

    fn send(&mut self, frame: &[u8]) {
        self.pipe.write(&(frame.len() as u32).to_be_bytes());
        self.pipe.write(frame);
    }

    fn connected(&self) -> bool {
        use crate::model::LineLink;
        self.pipe.connected()
    }

    fn idle(&mut self) {
        crate::debug_bridge::service();
    }
}

/// The board's interfaces, best first.
pub fn find() -> Vec<Box<dyn Nic>> {
    let mut found: Vec<Box<dyn Nic>> = Vec::new();
    if let Some(n) = VirtioNet::init() {
        found.push(Box::new(n));
    }
    if let Some(n) = BridgeNet::init() {
        found.push(Box::new(n));
    }
    found
}
