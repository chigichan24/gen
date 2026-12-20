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
        let spi_ok = spi.selftest();
        println!("spi: self test {}", if spi_ok { "ok" } else { "FAILED" });
        progress();
        if !zuma::touch_power_on() {
            return None;
        }
        progress();
        let mut touch = Touch { spi, info: IcInfo::default(), taps: Taps::default(), buf: vec![] };
        let confirmed = (0..3).any(|_| {
            let wrote = touch.write(proto::DEV_CONFIRM, &[0xAA; 8]);
            let back = touch.read(proto::DEV_CONFIRM, 8);
            println!("touch: confirm write {wrote}, read {back:02x?}");
            let ok = back.is_some_and(|d| d == [0xAA; 8]);
            if !ok {
                zuma::delay_us(5000);
            }
            ok
        });
        println!("touch: bus check {}", if confirmed { "ok" } else { "failed" });
        crate::debug_bridge::smc_probe("goodix confirm");
        progress();
        zuma::delay_us(100_000);
        zuma::log_touch_pins("after 100 ms");
        let raw = touch.read(proto::FW_VERSION, proto::FW_VERSION_LEN);
        println!("touch: version raw {raw:02x?}");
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
            let head = touch.read(proto::IC_INFO, 2);
            println!("touch: ic info head {head:02x?}");
            let len = head.map(|d| u16::from_le_bytes([d[0], d[1]]) as usize)?;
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

    /// Bring-up screen: show every raw event the IC posts until a volume
    /// key is pressed (or `seconds` pass), so a tap can be checked by eye.
    pub fn show_events(&mut self, seconds: u64) {
        println!("touch test: tap the screen 8 times (or a volume key after 20 s)");
        progress();
        let (up, down) = (zuma::KEY_VOLUME_UP, zuma::KEY_VOLUME_DOWN);
        zuma::wait_for(5_000_000, || !zuma::pressed(up) && !zuma::pressed(down));
        let len = proto::event_len(&self.info);
        let mut shown = 0u32;
        let mut polls = 0u32;
        // Keys only end the test after 20 s, so a long press that
        // continued past the log does not skip it; 8 events also end it.
        let mut quiet_polls = 0u32;
        zuma::wait_for(seconds * 1_000_000, || {
            quiet_polls += 1;
            if shown >= 8 || (quiet_polls > 2000 && (zuma::pressed(up) || zuma::pressed(down))) {
                return true;
            }
            polls += 1;
            let mut frame = proto::read_frame(self.info.touch_data_addr, len);
            if !self.spi.transfer(&mut frame) {
                println!("touch: event read failed");
                progress();
                zuma::delay_us(500_000);
                return false;
            }
            let d = frame.split_off(proto::READ_PREFIX);
            if d[0] != 0 {
                let event = proto::parse_event(&d, self.info.point_struct_len as usize);
                shown += 1;
                println!("ev {shown} (poll {polls}): {:02x?}", &d[..24.min(d.len())]);
                println!("  -> {event:?}");
                let addr = self.info.touch_data_addr;
                self.write(addr, &[0]);
                progress();
            }
            zuma::delay_us(10_000);
            false
        });
        println!("touch test: {shown} events in {polls} polls");
    }
}
