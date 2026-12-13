//! virtio-gpu in 2D mode: one framebuffer in RAM, shown on scanout 0.

use alloc::alloc::{alloc_zeroed, Layout};
use core::mem::size_of;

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

pub struct Gpu {
    device: Device,
    control: Queue,
    pub width: u32,
    pub height: u32,
    pixels: *mut u32,
}

impl Gpu {
    pub fn init(width: u32, height: u32) -> Option<Gpu> {
        let device = Device::find(DEVICE_GPU)?;
        device.begin_init();
        let control = device.queue(0, 16);
        device.finish_init();

        let bytes = (width * height * 4) as usize;
        // SAFETY: non-zero size; the framebuffer lives for the kernel's lifetime.
        let pixels = unsafe { alloc_zeroed(Layout::from_size_align(bytes, 4096).ok()?) } as *mut u32;
        let mut gpu = Gpu { device, control, width, height, pixels };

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
        self.control
            .request(&self.device, &mut [Buf::Out(bytes_of(cmd)), Buf::In(response_bytes)]);
        assert_eq!(response.kind, RESP_OK_NODATA, "virtio-gpu: command failed");
    }

    /// The framebuffer, one 0x00RRGGBB pixel per u32, row by row.
    pub fn pixels(&mut self) -> &mut [u32] {
        // SAFETY: the buffer holds width * height pixels and only we use it.
        unsafe { core::slice::from_raw_parts_mut(self.pixels, (self.width * self.height) as usize) }
    }

    /// Copy the framebuffer to the host and show it.
    pub fn present(&mut self) {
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
