//! Taps on the screen: from virtio-input on QEMU (its virtio-tablet stands
//! in for a touch screen), or from the board's own touch controller. A tap
//! is reported when the button (or finger) is released, in the display's
//! logical pixels.

use alloc::alloc::{alloc_zeroed, Layout};
use core::sync::atomic::AtomicBool;

use crate::virtio::{Device, Queue, DEVICE_INPUT};

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const BTN_LEFT: u16 = 0x110;
const BTN_TOUCH: u16 = 0x14a;
const ABS_MAX: u32 = 0x7fff;

const EVENT_SIZE: usize = 8; // u16 type, u16 code, u32 value
const BUFFERS: u16 = 64;

/// Set while the screen shows a keyboard for a password: where the user
/// taps is then what the user types, and stays out of the log.
pub static PRIVATE: AtomicBool = AtomicBool::new(false);

pub enum Input {
    Virtio(Virtio),
    #[cfg(feature = "board-pixel8")]
    Goodix { touch: crate::goodix::Touch, width: u32, height: u32 },
}

impl Input {
    /// The pointer for a `width` x `height` display, if there is one.
    pub fn init(width: u32, height: u32) -> Option<Input> {
        #[cfg(feature = "board-pixel8")]
        if let Some(touch) = crate::goodix::Touch::init() {
            return Some(Input::Goodix { touch, width, height });
        }
        Virtio::init(width, height).map(Input::Virtio)
    }

    pub fn poll(&mut self) -> Option<(u32, u32)> {
        match self {
            Input::Virtio(v) => v.poll(),
            #[cfg(feature = "board-pixel8")]
            Input::Goodix { touch, width, height } => {
                // Panel pixels to the logical surface, as gpu.rs scales it.
                let (px, py) = touch.poll()?;
                let fb = crate::board::FRAMEBUFFER?;
                let (ox, oy, scale) = crate::framebuffer::fit(&fb, *width, *height);
                let (x, y) = (px.checked_sub(ox)? / scale, py.checked_sub(oy)? / scale);
                if !PRIVATE.load(core::sync::atomic::Ordering::Relaxed) {
                    crate::println!("touch: tap at {px},{py} -> {x},{y}");
                }
                (x < *width && y < *height).then_some((x, y))
            }
        }
    }
}

pub struct Virtio {
    device: Device,
    events: Queue,
    pool: *mut u8,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    released: bool,
}

impl Virtio {
    /// Find the pointer device; `width` and `height` are the screen size.
    pub fn init(width: u32, height: u32) -> Option<Virtio> {
        let device = Device::find(DEVICE_INPUT)?;
        device.begin_init();
        let mut events = device.queue(0, BUFFERS);
        device.finish_init();
        let layout = Layout::from_size_align(EVENT_SIZE * BUFFERS as usize, 4096).ok()?;
        // SAFETY: non-zero size; the pool lives as long as the device.
        let pool = unsafe { alloc_zeroed(layout) };
        events.post_receive_buffers(&device, pool, EVENT_SIZE, BUFFERS);
        Some(Virtio { device, events, pool, width, height, x: 0, y: 0, released: false })
    }

    /// Drain pending events. Returns a tap position when a press ends.
    pub fn poll(&mut self) -> Option<(u32, u32)> {
        let mut tap = None;
        while let Some((id, _len)) = self.events.pop_used() {
            // SAFETY: descriptor `id` points at slot `id` of the pool.
            let e = unsafe { self.pool.add(id as usize * EVENT_SIZE) };
            let (kind, code, value) = unsafe {
                (
                    (e as *const u16).read_volatile(),
                    (e.add(2) as *const u16).read_volatile(),
                    (e.add(4) as *const u32).read_volatile(),
                )
            };
            match (kind, code) {
                (EV_ABS, ABS_X) => self.x = value.min(ABS_MAX) * (self.width - 1) / ABS_MAX,
                (EV_ABS, ABS_Y) => self.y = value.min(ABS_MAX) * (self.height - 1) / ABS_MAX,
                (EV_KEY, BTN_LEFT | BTN_TOUCH) if value == 0 => self.released = true,
                (EV_SYN, _) if self.released => {
                    self.released = false;
                    tap = Some((self.x, self.y));
                }
                _ => {}
            }
            self.events.recycle(&self.device, id);
        }
        tap
    }
}
