//! A virtio device gen emulates for a guest, independent of the transport
//! (`vpci.rs`): feature negotiation, status, queues and the interrupt
//! status. What the device does with its queues is its `Backend`.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::vqueue::Queue;

pub const FEATURE_VERSION_1: u64 = 1 << 32;
const STATUS_NEEDS_RESET: u8 = 64;

/// What a device does: the part that differs between a console, a block
/// device and the rest.
pub trait Backend {
    /// The virtio device id (3: console, 2: block, ...).
    fn device_id(&self) -> u16;
    /// Feature bits beyond VERSION_1, which every device offers.
    fn features(&self) -> u64 {
        0
    }
    fn num_queues(&self) -> usize;
    /// One byte of the device-specific configuration space.
    fn config_read(&self, _offset: usize) -> u8 {
        0
    }
    /// The driver notified queue `q`, or gen is giving the device a chance
    /// to make progress (`q` = None). Returns whether it used buffers
    /// (`Some(true)`: interrupt the driver), or `None` if the driver broke
    /// the rules.
    fn process(&mut self, queues: &mut [Queue], q: Option<usize>) -> Option<bool>;
    /// The driver reset the device.
    fn reset(&mut self) {}
}

pub struct Virtio {
    pub backend: Box<dyn Backend>,
    pub status: u8,
    pub device_features_sel: u32,
    pub driver_features_sel: u32,
    pub driver_features: u64,
    pub queue_sel: u16,
    pub queues: Vec<Queue>,
    /// Bit 0: used buffers; bit 1: configuration change.
    pub isr: u8,
}

impl Virtio {
    pub fn new(backend: Box<dyn Backend>) -> Virtio {
        let n = backend.num_queues();
        Virtio {
            backend,
            status: 0,
            device_features_sel: 0,
            driver_features_sel: 0,
            driver_features: 0,
            queue_sel: 0,
            queues: alloc::vec![Queue::default(); n],
            isr: 0,
        }
    }

    pub fn offered(&self) -> u64 {
        FEATURE_VERSION_1 | self.backend.features()
    }

    pub fn device_features(&self) -> u32 {
        match self.device_features_sel {
            0 => self.offered() as u32,
            1 => (self.offered() >> 32) as u32,
            _ => 0,
        }
    }

    pub fn set_driver_features(&mut self, value: u32) {
        match self.driver_features_sel {
            0 => self.driver_features = (self.driver_features & !0xffff_ffff) | value as u64,
            1 => self.driver_features = (self.driver_features & 0xffff_ffff) | ((value as u64) << 32),
            _ => {}
        }
    }

    pub fn set_status(&mut self, value: u8) {
        if value == 0 {
            self.status = 0;
            self.isr = 0;
            self.driver_features = 0;
            self.queue_sel = 0;
            for q in &mut self.queues {
                q.reset();
            }
            self.backend.reset();
        } else if self.driver_features & !self.offered() != 0 {
            self.fail(); // features gen never offered
        } else {
            self.status = value;
        }
    }

    pub fn queue(&mut self) -> Option<&mut Queue> {
        self.queues.get_mut(self.queue_sel as usize)
    }

    fn broken(&self) -> bool {
        self.status & STATUS_NEEDS_RESET != 0
    }

    /// Mark the device broken: the driver must reset it.
    pub fn fail(&mut self) {
        self.status |= STATUS_NEEDS_RESET;
        self.isr |= 2; // a configuration change tells the driver
    }

    /// The driver notified queue `q` (or `None`: on every exit, so a device
    /// with data waiting delivers it as soon as there is room).
    pub fn notify(&mut self, q: Option<usize>) {
        if self.broken() || self.status & 4 == 0 {
            return; // not DRIVER_OK yet
        }
        match self.backend.process(&mut self.queues, q) {
            Some(true) => self.isr |= 1,
            Some(false) => {}
            None => self.fail(),
        }
    }

    /// Does the device want its interrupt raised?
    pub fn interrupt(&self) -> bool {
        self.isr != 0
    }

    /// The driver read the interrupt status, which clears it.
    pub fn take_isr(&mut self) -> u8 {
        core::mem::take(&mut self.isr)
    }
}
