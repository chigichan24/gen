//! The Pixel 8's I2C buses (Samsung "HSI2C" behind a USI block), polled.
//!
//! gen needs I2C for the camera: each image sensor, its EEPROM and its
//! focus motor sit on an I2C bus, and the camera power chip (SLG51002) on
//! another (docs/camera.md, "Pixel 8"). The controller is the one Linux
//! drives with drivers/i2c/busses/i2c-exynos5.c (Google's gs kernel); the
//! register layout, the init order and the polled transfer below follow
//! that file. Buses, clocks and pins come from the phone's device tree
//! (vkb.dts, dtbo SHIBA MP) and Google's CMU tables (cal-if/zuma).
//!
//! The clock is set to the oscillator (24.576 MHz, divider 1) so the
//! timing is known without trusting what the bootloader left. Every
//! transfer starts from a controller reset, as the device tree asks for
//! the camera buses (`samsung,reset-before-trans`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::zuma::{delay_us, wait_for, Pin};

fn r32(addr: usize) -> u32 {
    // SAFETY: the blocks below are device registers in the mapped GiB.
    unsafe { (addr as *const u32).read_volatile() }
}

fn w32(addr: usize, value: u32) {
    // SAFETY: as for r32.
    unsafe { (addr as *mut u32).write_volatile(value) };
}

fn rmw(addr: usize, mask: u32, value: u32) {
    w32(addr, (r32(addr) & !mask) | (value & mask));
}

// Controller registers (i2c-exynos5.c).
const CTL: usize = 0x00;
const FIFO_CTL: usize = 0x04;
const TRAILING_CTL: usize = 0x08;
const INT_ENABLE: usize = 0x20;
const INT_STATUS: usize = 0x24;
const FIFO_STATUS: usize = 0x30;
const TX_DATA: usize = 0x34;
const RX_DATA: usize = 0x38;
const CONF: usize = 0x40;
const AUTO_CONF: usize = 0x44;
const TIMEOUT: usize = 0x48;
const TRANS_STATUS: usize = 0x50;
const TIMING_FS1: usize = 0x60;
const TIMING_FS2: usize = 0x64;
const TIMING_FS3: usize = 0x68;
const ADDR: usize = 0x70;
const USI_CON: usize = 0xC4;

const CTL_MASTER: u32 = 1 << 3;
const CTL_RXCHON: u32 = 1 << 6;
const CTL_TXCHON: u32 = 1 << 7;
const CTL_NO_LOSE_ARBITRATION: u32 = 1 << 22;
const CTL_SW_RST: u32 = 1 << 31;
const FIFO_RX_EN: u32 = 1 << 0;
const FIFO_TX_EN: u32 = 1 << 1;
const INT_TRANSFER_DONE: u32 = 1 << 7;
const FIFO_RX_EMPTY: u32 = 1 << 24;
const FIFO_TX_EMPTY: u32 = 1 << 8;
const FIFO_TX_LEVEL: u32 = 0x7f;
const CONF_AUTO_MODE: u32 = 1 << 31;
const AUTO_READ: u32 = 1 << 16;
const AUTO_STOP: u32 = 1 << 17;
const AUTO_RUN: u32 = 1 << 31;
const TIMEOUT_EN: u32 = 1 << 31;
/// INT_STATUS: the target did not acknowledge (`HSI2C_INT_NODEV`), and
/// the error bits the kernel checks (`HSI2C_INT_CHK_TRANS_STATE`).
const INT_NODEV: u32 = 1 << 10;
const INT_CHK_TRANS_STATE: u32 = 0xf << 8;
/// TRANS_STATUS low nibble: the master's state; 0xb is "no ack".
const MASTER_ST_MASK: u32 = 0xf;
const MASTER_ST_NO_ACK: u32 = 0xb;
const TRAILING_COUNT: u32 = 0xff_ffff;
const FIFO_DEPTH: u32 = 16;

/// The USI block's mode register in the bus's sysreg: I2C is bit 2.
const USI_SW_CONF_MASK: u32 = 0x7;
const USI_I2C_SW_CONF: u32 = 1 << 2;

/// CMU gate fields: manual control, forced on.
const GATE_MANUAL: u32 = 1 << 20;
const GATE_ON: u32 = 1 << 21;
const MUX_SEL: u32 = 1 << 4;
const CMU_BUSY: u32 = 1 << 16;

/// The oscillator the USI clock is switched to.
const OSC_HZ: u32 = 24_576_000;

/// One bus: where its controller, clocks and pins are.
pub struct Bus {
    pub name: &'static str,
    base: usize,
    /// PLL_CON0_MUX_CLKCMU_*_USI*_USER (bit 4: 0 oscillator, 1 CMU_TOP).
    user_mux: usize,
    /// CLK_CON_DIV_DIV_CLK_*_USI*_USI (bits 3:0, rate / (n + 1)).
    div: usize,
    /// IPCLK, PCLK and RSTNSYNC gates, forced on.
    gates: [usize; 3],
    /// QCH_CON of the USI (left alone; logged).
    qch: usize,
    /// sysreg + samsung,usi-offset.
    usi_mode: usize,
    pins: [Pin; 2],
    function: u32,
}

const PERIC0: usize = 0x1080_0000;
const PERIC1: usize = 0x10C0_0000;
const SYSREG_PERIC0: usize = 0x1082_1000;
const SYSREG_PERIC1: usize = 0x10C2_1000;
const GPIO_PERIC0: usize = 0x1084_0000;
const GPIO_PERIC1: usize = 0x10C4_0000;

/// The buses gen knows. 1-3 hold the three cameras (main, front, ultra
/// wide), 14 the camera power chip, 11 the USB-C and charger chips (always
/// powered, so a first check that the driver works).
pub const BUSES: [Bus; 5] = [
    Bus {
        name: "1",
        base: 0x1088_0000,
        user_mux: PERIC0 + 0x650,
        div: PERIC0 + 0x1810,
        gates: [PERIC0 + 0x2070, PERIC0 + 0x2074, PERIC0 + 0x20d0],
        qch: PERIC0 + 0x3074,
        usi_mode: SYSREG_PERIC0,
        pins: [Pin { bank: GPIO_PERIC0 + 0x40, pin: 0 }, Pin { bank: GPIO_PERIC0 + 0x40, pin: 1 }], // gpp2-0/1
        function: 3,
    },
    Bus {
        name: "2",
        base: 0x1089_0000,
        user_mux: PERIC0 + 0x660,
        div: PERIC0 + 0x1814,
        gates: [PERIC0 + 0x2078, PERIC0 + 0x207c, PERIC0 + 0x20d4],
        qch: PERIC0 + 0x3078,
        usi_mode: SYSREG_PERIC0 + 0x04,
        pins: [Pin { bank: GPIO_PERIC0 + 0x80, pin: 0 }, Pin { bank: GPIO_PERIC0 + 0x80, pin: 1 }], // gpp4-0/1
        function: 3,
    },
    Bus {
        name: "3",
        base: 0x108A_0000,
        user_mux: PERIC0 + 0x670,
        div: PERIC0 + 0x1818,
        gates: [PERIC0 + 0x2080, PERIC0 + 0x2084, PERIC0 + 0x20d8],
        qch: PERIC0 + 0x307c,
        usi_mode: SYSREG_PERIC0 + 0x08,
        pins: [Pin { bank: GPIO_PERIC0 + 0xc0, pin: 0 }, Pin { bank: GPIO_PERIC0 + 0xc0, pin: 1 }], // gpp6-0/1
        function: 3,
    },
    Bus {
        name: "11",
        base: 0x10CB_0000,
        user_mux: PERIC1 + 0x640,
        div: PERIC1 + 0x1810,
        gates: [PERIC1 + 0x2048, PERIC1 + 0x204c, PERIC1 + 0x2094],
        qch: PERIC1 + 0x3040,
        usi_mode: SYSREG_PERIC1 + 0x0c,
        pins: [Pin { bank: GPIO_PERIC1 + 0x40, pin: 0 }, Pin { bank: GPIO_PERIC1 + 0x40, pin: 1 }], // gpp21-0/1
        function: 2,
    },
    Bus {
        name: "14",
        base: 0x1098_0000,
        user_mux: PERIC0 + 0x640,
        div: PERIC0 + 0x180c,
        gates: [PERIC0 + 0x2068, PERIC0 + 0x206c, PERIC0 + 0x20cc],
        qch: PERIC0 + 0x3070,
        usi_mode: SYSREG_PERIC0 + 0x28,
        pins: [Pin { bank: GPIO_PERIC0 + 0x220, pin: 0 }, Pin { bank: GPIO_PERIC0 + 0x220, pin: 1 }], // gpp16-0/1
        function: 2,
    },
];

pub fn bus(name: &str) -> Option<&'static Bus> {
    BUSES.iter().find(|b| b.name == name)
}

/// The FS timing registers for `scl_hz` from an `ipclk` input, as
/// `exynos5_i2c_set_timing` computes them for fast mode. Pure, so it is
/// checked on the host (`verify`).
pub fn fs_timing(ipclk: u32, scl_hz: u32) -> (u32, u32, u32) {
    let div = (ipclk / (scl_hz.max(1) * 16)).min(0xff);
    let mhz = ipclk / 1_000_000;
    let ones_from = |n: u32| if n >= 32 { 0 } else { (0xffff_ffffu32 >> n) << n } & 0xff;
    let scl_h = (9 * mhz) / ((div + 1) * 10);
    let start_hd = ((9 * mhz) / ((div + 1) * 10)).saturating_sub(1);
    // FS1 START_HD [23:16], FS2 TSCL_H [7:0], FS3 CLK_DIV [23:16].
    (ones_from(start_hd) << 16, ones_from(scl_h), div << 16)
}

impl Bus {
    /// Registers worth seeing when something does not answer.
    pub fn state(&self) -> String {
        format!(
            "i2c{}: mux {:#x} div {:#x} gates {:#x} {:#x} {:#x} qch {:#x} usi {:#x} pins f{} f{} ctl {:#x} conf {:#x} trans {:#x} fifo {:#x} usi_con {:#x}",
            self.name,
            r32(self.user_mux),
            r32(self.div),
            r32(self.gates[0]),
            r32(self.gates[1]),
            r32(self.gates[2]),
            r32(self.qch),
            r32(self.usi_mode),
            self.pins[0].function(),
            self.pins[1].function(),
            r32(self.base + CTL),
            r32(self.base + CONF),
            r32(self.base + TRANS_STATUS),
            r32(self.base + FIFO_STATUS),
            r32(self.base + USI_CON),
        )
    }

    /// Clocks on, USI in I2C mode, pins to the bus function. Safe to
    /// repeat.
    pub fn power_up(&self) {
        for g in self.gates {
            rmw(g, GATE_MANUAL | GATE_ON, GATE_MANUAL | GATE_ON);
        }
        // Oscillator, divider 1: 24.576 MHz.
        rmw(self.user_mux, MUX_SEL, 0);
        wait_for(100, || r32(self.user_mux) & CMU_BUSY == 0);
        rmw(self.div, 0xf, 0);
        wait_for(100, || r32(self.div) & CMU_BUSY == 0);
        rmw(self.usi_mode, USI_SW_CONF_MASK, USI_I2C_SW_CONF);
        for p in self.pins {
            p.set_function(self.function);
            // No pull: the board has pull-ups.
            rmw(p.bank + 8, 0xf << (4 * p.pin), 0);
        }
        // USI_RESET is active high and resets to 1.
        w32(self.base + USI_CON, 0);
        self.reset(400_000);
    }

    fn reset(&self, scl_hz: u32) {
        let b = self.base;
        rmw(b + CTL, CTL_SW_RST, CTL_SW_RST);
        rmw(b + CTL, CTL_SW_RST, 0);
        let (fs1, fs2, fs3) = fs_timing(OSC_HZ, scl_hz);
        rmw(b + TIMING_FS1, 0xff << 16, fs1);
        rmw(b + TIMING_FS2, 0xff, fs2);
        rmw(b + TIMING_FS3, 0xff << 16, fs3);
        w32(b + CTL, CTL_MASTER);
        w32(b + TRAILING_CTL, TRAILING_COUNT);
        let conf = r32(b + CONF);
        w32(b + CONF, conf | CONF_AUTO_MODE);
    }

    /// One message: write `data` or read into `data`, to 7-bit `addr`,
    /// ending with a stop if `stop`. Polled, as the kernel does for short
    /// messages.
    fn message(&self, addr: u8, data: &mut [u8], read: bool, stop: bool) -> Result<(), String> {
        let b = self.base;
        if data.is_empty() || data.len() > 0xffff {
            return Err(String::from("message length must be 1..65535"));
        }
        rmw(b + TIMEOUT, TIMEOUT_EN, 0);
        let trig = (data.len() as u32).min(FIFO_DEPTH / 2).max(1);
        w32(b + FIFO_CTL, FIFO_RX_EN | FIFO_TX_EN | trig << 4 | trig << 16);
        let mut ctl = r32(b + CTL) | CTL_NO_LOSE_ARBITRATION;
        let mut auto = r32(b + AUTO_CONF);
        if read {
            ctl = (ctl & !CTL_TXCHON) | CTL_RXCHON;
            auto |= AUTO_READ;
        } else {
            ctl = (ctl & !CTL_RXCHON) | CTL_TXCHON;
            auto &= !AUTO_READ;
        }
        w32(b + INT_STATUS, r32(b + INT_STATUS)); // clear pending
        if stop {
            auto |= AUTO_STOP;
        } else {
            auto &= !AUTO_STOP;
        }
        // Master id 7 (fast mode), the target in bits 19:10.
        let mut a = r32(b + ADDR) & !(0x3ff << 10) & !0x3ff & !(0xff << 24);
        a |= 0x7 << 24 | (addr as u32 & 0x7f) << 10;
        w32(b + ADDR, a);
        w32(b + CTL, ctl);
        // The interrupt is not routed (polled); enabling the error
        // sources makes them show in INT_STATUS.
        w32(b + INT_ENABLE, INT_TRANSFER_DONE | INT_CHK_TRANS_STATE);
        auto = (auto & !0xffff) | data.len() as u32;
        w32(b + AUTO_CONF, auto);
        w32(b + AUTO_CONF, r32(b + AUTO_CONF) | AUTO_RUN);

        let nack = || r32(b + INT_STATUS) & INT_NODEV != 0 || r32(b + TRANS_STATUS) & MASTER_ST_MASK == MASTER_ST_NO_ACK;
        let budget = 20_000 + data.len() as u64 * 100;
        let mut done = 0;
        if read {
            let ok = wait_for(budget, || {
                while done < data.len() && r32(b + FIFO_STATUS) & FIFO_RX_EMPTY == 0 {
                    data[done] = r32(b + RX_DATA) as u8;
                    done += 1;
                }
                done == data.len() || nack()
            });
            if nack() {
                return Err(format!("no ack from {addr:#04x} (int {:#x} trans {:#x})", r32(b + INT_STATUS), r32(b + TRANS_STATUS)));
            }
            if !ok {
                return Err(format!("read timeout after {done} bytes (int {:#x} trans {:#x})", r32(b + INT_STATUS), r32(b + TRANS_STATUS)));
            }
        } else {
            let ok = wait_for(budget, || {
                while done < data.len() && r32(b + FIFO_STATUS) & FIFO_TX_LEVEL < FIFO_DEPTH {
                    w32(b + TX_DATA, data[done] as u32);
                    done += 1;
                }
                (done == data.len()
                    && r32(b + INT_STATUS) & INT_TRANSFER_DONE != 0
                    && r32(b + FIFO_STATUS) & FIFO_TX_EMPTY != 0)
                    || nack()
            });
            if nack() {
                return Err(format!("no ack from {addr:#04x} (int {:#x} trans {:#x})", r32(b + INT_STATUS), r32(b + TRANS_STATUS)));
            }
            if !ok {
                return Err(format!("write timeout (int {:#x} trans {:#x})", r32(b + INT_STATUS), r32(b + TRANS_STATUS)));
            }
            w32(b + INT_STATUS, r32(b + INT_STATUS));
        }
        Ok(())
    }

    /// Write `out`, then (repeated start) read `len` bytes.
    pub fn write_read(&self, addr: u8, out: &[u8], len: usize) -> Result<Vec<u8>, String> {
        self.reset(400_000);
        let mut out = Vec::from(out);
        let mut back = alloc::vec![0u8; len];
        let result = (|| {
            if !out.is_empty() {
                self.message(addr, &mut out, false, len == 0)?;
            }
            if len > 0 {
                self.message(addr, &mut back, true, true)?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.reset(400_000);
            delay_us(10);
        }
        result.map(|_| back)
    }

    /// Addresses that acknowledge a one-byte read.
    pub fn scan(&self) -> Vec<u8> {
        (0x08..0x78u8).filter(|&a| self.write_read(a, &[], 1).is_ok()).collect()
    }
}

/// `adb shell i2c ...`: see the debug bridge's help.
pub fn command(args: &[&str]) -> String {
    let num = |s: &str| {
        let s = s.trim();
        match s.strip_prefix("0x") {
            Some(h) => u32::from_str_radix(h, 16).ok(),
            None => s.parse().ok(),
        }
    };
    let usage = "i2c BUS up|state|scan | i2c BUS read ADDR REG[/16] N | i2c BUS write ADDR REG[/16] BYTE.. | i2c BUS w16|w8 ADDR (REG VAL | d US).. (buses 1 2 3 11 14)";
    let Some(bus) = args.first().and_then(|n| bus(n)) else { return String::from(usage) };
    // REG or REG/16 for a 16-bit register address (camera sensors).
    let reg = |s: &str| -> Option<Vec<u8>> {
        match s.strip_suffix("/16") {
            Some(r) => num(r).filter(|r| *r <= 0xffff).map(|r| alloc::vec![(r >> 8) as u8, r as u8]),
            None => num(s).filter(|r| *r <= 0xff).map(|r| alloc::vec![r as u8]),
        }
    };
    match &args[1..] {
        ["up"] => {
            bus.power_up();
            bus.state()
        }
        ["state"] => bus.state(),
        ["scan"] => {
            let found = bus.scan();
            format!("i2c{}: {}", bus.name, found.iter().map(|a| format!("{a:#04x}")).collect::<Vec<_>>().join(" "))
        }
        ["read", addr, r, n] => {
            let (Some(addr), Some(r), Some(n)) = (num(addr).filter(|a| *a < 0x80), reg(r), num(n).filter(|n| (1..=256).contains(n))) else {
                return String::from(usage);
            };
            match bus.write_read(addr as u8, &r, n as usize) {
                Ok(bytes) => bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" "),
                Err(e) => format!("i2c{}: {e}\n{}", bus.name, bus.state()),
            }
        }
        ["write", addr, r, bytes @ ..] if !bytes.is_empty() => {
            let (Some(addr), Some(mut out)) = (num(addr).filter(|a| *a < 0x80), reg(r)) else {
                return String::from(usage);
            };
            for b in bytes.iter() {
                match num(b).filter(|b| *b <= 0xff) {
                    Some(b) => out.push(b as u8),
                    None => return String::from(usage),
                }
            }
            match bus.write_read(addr as u8, &out, 0) {
                Ok(_) => String::from("ok"),
                Err(e) => format!("i2c{}: {e}\n{}", bus.name, bus.state()),
            }
        }
        // A register list in one call: `w16 ADDR REG VAL ...` (16-bit
        // register addresses and values, big endian on the wire, as the
        // Samsung sensors) or `w8` (16-bit addresses, 8-bit values, as the
        // Sony ones); `d US` waits. Stops at the first error.
        [w @ ("w16" | "w8"), addr, list @ ..] if !list.is_empty() => {
            let Some(addr) = num(addr).filter(|a| *a < 0x80) else { return String::from(usage) };
            let wide = *w == "w16";
            let (mut i, mut done) = (0, 0);
            while i + 1 < list.len() {
                let (Some(a), Some(b)) = (num(list[i]), num(list[i + 1])) else {
                    if list[i] == "d" {
                        if let Some(us) = num(list[i + 1]).filter(|u| *u <= 1_000_000) {
                            delay_us(us as u64);
                            i += 2;
                            continue;
                        }
                    }
                    return format!("{w}: bad item {} after {done} writes", list[i]);
                };
                if a > 0xffff || b > if wide { 0xffff } else { 0xff } {
                    return format!("{w}: {a:#x}={b:#x} out of range after {done} writes");
                }
                let mut out = alloc::vec![(a >> 8) as u8, a as u8];
                if wide {
                    out.push((b >> 8) as u8);
                }
                out.push(b as u8);
                if let Err(e) = bus.write_read(addr as u8, &out, 0) {
                    return format!("i2c{}: {a:#06x}: {e} after {done} writes", bus.name);
                }
                done += 1;
                i += 2;
            }
            if i != list.len() {
                return format!("{w}: odd item count after {done} writes");
            }
            format!("ok {done}")
        }
        _ => String::from(usage),
    }
}
