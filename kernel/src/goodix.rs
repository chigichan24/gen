//! The Pixel 8's touch screen: a Goodix Berlin-D controller on SPI
//! (`zuma::Spi`), powered through the PMIC. The IC runs its own firmware
//! from flash; gen only powers it, checks it answers, reads where its touch
//! events appear, and then polls them on every tick.

use alloc::vec;

use crate::goodix_proto::{self as proto, Event, IcInfo, Taps};
use crate::println;
use crate::zuma::{self, Spi};

pub struct Touch {
    spi: Spi,
    info: IcInfo,
    taps: Taps,
    buf: alloc::vec::Vec<u8>,
}

/// Show the log so far: if a step hangs the phone, the screen says which.
pub fn progress() {
    crate::screen_log::show("Pixel 8 touch bring-up", false);
}

impl Touch {
    pub fn init() -> Option<Touch> {
        println!("touch: starting");
        progress();
        let spi = Spi::init()?;
        progress();
        if !zuma::touch_power_on() {
            return None;
        }
        progress();
        let mut touch = Touch { spi, info: IcInfo::default(), taps: Taps::default(), buf: vec![] };
        let confirmed = (0..3).any(|_| {
            touch.write(proto::DEV_CONFIRM, &[0xAA; 8]);
            let ok = touch.read(proto::DEV_CONFIRM, 8).is_some_and(|d| d == [0xAA; 8]);
            if !ok {
                zuma::delay_us(5000);
            }
            ok
        });
        println!("touch: bus check {}", if confirmed { "ok" } else { "failed" });
        progress();
        zuma::delay_us(100_000);
        if let Some(v) = touch.read(proto::FW_VERSION, proto::FW_VERSION_LEN) {
            let text = |r: &[u8]| alloc::string::String::from_utf8_lossy(r).into_owned();
            println!(
                "touch: rom {} patch {} checksum {}",
                text(&v[0..6]),
                text(&v[10..18]),
                if proto::checksum_ok(&v) { "ok" } else { "bad" }
            );
        }
        let info = (0..3).find_map(|_| {
            let len = touch.read(proto::IC_INFO, 2).map(|d| u16::from_le_bytes([d[0], d[1]]) as usize)?;
            println!("touch: ic info {len} bytes");
            if !(32..=proto::IC_INFO_MAX).contains(&len) {
                zuma::delay_us(5000);
                return None;
            }
            let info = touch.read(proto::IC_INFO, len).and_then(|d| proto::parse_ic_info(&d));
            if info.is_none() {
                zuma::delay_us(5000);
            }
            info
        });
        let Some(info) = info else {
            println!("touch: no IC info");
            return None;
        };
        println!(
            "touch: events at {:#x}, {} bytes a point, screen {}x{}",
            info.touch_data_addr, info.point_struct_len, info.screen_max_x, info.screen_max_y
        );
        touch.info = info;
        touch.write(info.touch_data_addr, &[0]);
        Some(touch)
    }

    fn write(&mut self, addr: u32, data: &[u8]) -> bool {
        let mut frame = proto::write_frame(addr, data);
        self.spi.transfer(&mut frame)
    }

    fn read(&mut self, addr: u32, len: usize) -> Option<alloc::vec::Vec<u8>> {
        let mut frame = proto::read_frame(addr, len);
        self.spi.transfer(&mut frame).then(|| frame.split_off(proto::READ_PREFIX))
    }

    /// A finished tap since the last call, in panel pixels.
    pub fn poll(&mut self) -> Option<(u32, u32)> {
        let len = proto::event_len(&self.info);
        let mut frame = proto::read_frame(self.info.touch_data_addr, len);
        if !self.spi.transfer(&mut frame) {
            return None;
        }
        self.buf = frame.split_off(proto::READ_PREFIX);
        let event = proto::parse_event(&self.buf, self.info.point_struct_len as usize);
        match event {
            Event::None => return None,
            Event::Request(r) => println!("touch: request {r:#x}"),
            _ => {}
        }
        let addr = self.info.touch_data_addr;
        self.write(addr, &[0]);
        self.taps.feed(&event).map(|(x, y)| (x as u32, y as u32))
    }
}
