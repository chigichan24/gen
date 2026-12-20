//! The display: gen draws into a buffer of `width` x `height` pixels and
//! `present` shows it.
//!
//! Two backends: virtio-gpu in 2D mode (QEMU; one framebuffer in RAM, shown
//! on scanout 0), and a framebuffer the bootloader left scanning out
//! (`board::FRAMEBUFFER`, phones), which gen fills by scaling its buffer up
//! by a whole factor and centering it.

use alloc::alloc::{alloc_zeroed, Layout};
use core::mem::size_of;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use crate::virtio::{Buf, Device, Queue, DEVICE_GPU};

const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const RESP_OK_NODATA: u32 = 0x1100;
const FORMAT_B8G8R8X8: u32 = 2;
const RESOURCE_ID: u32 = 1;

#[repr(C)]
#[derive(Default)]
struct Header {
    kind: u32,
    flags: u32,
    fence_id: u64,
    ctx_id: u32,
    ring_idx: u8,
    _pad: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
struct Create2d {
    header: Header,
    resource_id: u32,
    format: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
struct AttachBacking {
    header: Header,
    resource_id: u32,
    nr_entries: u32,
    addr: u64,
    length: u32,
    _pad: u32,
}

#[repr(C)]
struct SetScanout {
    header: Header,
    rect: Rect,
    scanout_id: u32,
    resource_id: u32,
}

#[repr(C)]
struct Transfer2d {
    header: Header,
    rect: Rect,
    offset: u64,
    resource_id: u32,
    _pad: u32,
}

#[repr(C)]
struct Flush {
    header: Header,
    rect: Rect,
    resource_id: u32,
    _pad: u32,
}

fn bytes_of<T>(value: &T) -> &[u8] {
    // SAFETY: T is a plain #[repr(C)] command struct.
    unsafe { core::slice::from_raw_parts(value as *const T as *const u8, size_of::<T>()) }
}

fn header(kind: u32) -> Header {
    Header { kind, ..Header::default() }
}

enum Backend {
    Virtio { device: Device, control: Queue },
    Framebuffer(crate::board::Framebuffer),
}

/// gen's own pixel buffer while it is on a virtio-gpu scanout: (address,
/// width, height). The debug bridge reads screenshots from here, since
/// the host's copy of the scanout is out of the guest's reach. On boards
/// with a framebuffer it reads the panel memory instead.
static SHOWN: AtomicUsize = AtomicUsize::new(0);
static SHOWN_WIDTH: AtomicU32 = AtomicU32::new(0);
static SHOWN_HEIGHT: AtomicU32 = AtomicU32::new(0);

/// The virtio-gpu buffer, if gen draws on one: (pixels, width, height).
pub fn shown() -> Option<(*const u32, u32, u32)> {
    let p = SHOWN.load(Ordering::Acquire);
    (p != 0).then(|| (p as *const u32, SHOWN_WIDTH.load(Ordering::Relaxed), SHOWN_HEIGHT.load(Ordering::Relaxed)))
}

pub struct Gpu {
    backend: Backend,
    pub width: u32,
    pub height: u32,
    pixels: *mut u32,
}

impl Gpu {
    /// The display at `width` x `height` logical pixels: virtio-gpu if
    /// there is one, else the board's framebuffer, if it is big enough.
    pub fn init(width: u32, height: u32) -> Option<Gpu> {
        Self::virtio(width, height).or_else(|| Self::framebuffer(width, height))
    }

    fn framebuffer(width: u32, height: u32) -> Option<Gpu> {
        let fb = crate::board::FRAMEBUFFER?;
        if fb.width < width || fb.height < height {
            return None;
        }
        let bytes = (width * height * 4) as usize;
        // SAFETY: non-zero size; the buffer lives for the kernel's lifetime.
        let pixels = unsafe { alloc_zeroed(Layout::from_size_align(bytes, 4096).ok()?) } as *mut u32;
        crate::framebuffer::clear(&fb, 0);
        Some(Gpu { backend: Backend::Framebuffer(fb), width, height, pixels })
    }

    fn virtio(width: u32, height: u32) -> Option<Gpu> {
        let device = Device::find(DEVICE_GPU)?;
        device.begin_init();
        let control = device.queue(0, 16);
        device.finish_init();

        let bytes = (width * height * 4) as usize;
        // SAFETY: non-zero size; the framebuffer lives for the kernel's lifetime.
        let pixels = unsafe { alloc_zeroed(Layout::from_size_align(bytes, 4096).ok()?) } as *mut u32;
        let mut gpu = Gpu { backend: Backend::Virtio { device, control }, width, height, pixels };

        let full = gpu.full();
        gpu.command(&Create2d {
            header: header(CMD_RESOURCE_CREATE_2D),
            resource_id: RESOURCE_ID,
            format: FORMAT_B8G8R8X8,
            width,
            height,
        });
        gpu.command(&AttachBacking {
            header: header(CMD_RESOURCE_ATTACH_BACKING),
            resource_id: RESOURCE_ID,
            nr_entries: 1,
            addr: pixels as u64,
            length: bytes as u32,
            _pad: 0,
        });
        gpu.command(&SetScanout {
            header: header(CMD_SET_SCANOUT),
            rect: full,
            scanout_id: 0,
            resource_id: RESOURCE_ID,
        });
        SHOWN_WIDTH.store(width, Ordering::Relaxed);
        SHOWN_HEIGHT.store(height, Ordering::Relaxed);
        SHOWN.store(pixels as usize, Ordering::Release);
        Some(gpu)
    }

    fn full(&self) -> Rect {
        Rect { x: 0, y: 0, width: self.width, height: self.height }
    }

    fn command<T>(&mut self, cmd: &T) {
        let mut response = Header::default();
        // SAFETY: Header is plain data; the device writes it whole.
        let response_bytes = unsafe {
            core::slice::from_raw_parts_mut(&mut response as *mut Header as *mut u8, size_of::<Header>())
        };
        let Backend::Virtio { device, control } = &mut self.backend else {
            unreachable!("virtio-gpu command without virtio-gpu");
        };
        control.request(device, &mut [Buf::Out(bytes_of(cmd)), Buf::In(response_bytes)]);
        assert_eq!(response.kind, RESP_OK_NODATA, "virtio-gpu: command failed");
    }

    /// The framebuffer, one 0x00RRGGBB pixel per u32, row by row.
    pub fn pixels(&mut self) -> &mut [u32] {
        // SAFETY: the buffer holds width * height pixels and only we use it.
        unsafe { core::slice::from_raw_parts_mut(self.pixels, (self.width * self.height) as usize) }
    }

    /// Show what was drawn.
    pub fn present(&mut self) {
        if let Backend::Framebuffer(fb) = self.backend {
            let (width, height) = (self.width, self.height);
            crate::framebuffer::blit_scaled(&fb, self.pixels(), width, height);
            crate::framebuffer::show();
            return;
        }
        let full = self.full();
        self.command(&Transfer2d {
            header: header(CMD_TRANSFER_TO_HOST_2D),
            rect: full,
            offset: 0,
            resource_id: RESOURCE_ID,
            _pad: 0,
        });
        self.command(&Flush {
            header: header(CMD_RESOURCE_FLUSH),
            rect: full,
            resource_id: RESOURCE_ID,
            _pad: 0,
        });
    }
}
