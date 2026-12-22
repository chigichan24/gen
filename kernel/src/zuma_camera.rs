//! Power for the Pixel 8's cameras, step by step (docs/camera.md,
//! "Pixel 8: the phone's own cameras").
//!
//! The image sensors are fed by a camera power chip, Dialog's SLG51002 on
//! I2C bus 14 at 0x75, whose own power and enable lines come from the
//! second PMIC (S2MPG15): its LDO12S ("CAMIO", 1.85 V) and its GPIOs 1
//! ("bb"), 3 ("buck") and 0 ("cs"). S2MPG15 is reached through the same
//! ACPM channel as the main PMIC, on bus 1 instead of 0. The order and the
//! waits follow Google's gs kernel: drivers/mfd/slg51002-core.c (probe),
//! drivers/mfd/s2mpg1415-gpio.c (direction_output) and
//! drivers/regulator/s2mpg15-regulator.c (LDO12S).
//!
//! Nothing here runs at boot: `adb shell campower ...` drives it, so each
//! step can be checked on the phone before the next one is written.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::zuma::{delay_us, Acpm, Dvfs, Pin, Pmic};

fn r32(addr: usize) -> u32 {
    // SAFETY: CMU_TOP is a device block in the mapped GiB.
    unsafe { (addr as *const u32).read_volatile() }
}

fn w32(addr: usize, value: u32) {
    // SAFETY: as for r32.
    unsafe { (addr as *mut u32).write_volatile(value) };
}

/// S2MPG15 through ACPM.
const S2MPG15: u32 = 1;
const BLOCK_REGULATORS: u32 = 0x01;
const BLOCK_GPIO: u32 = 0x0C;

/// LDO12S: bits 5:0 select 0.7 V + 25 mV x n, bit 7 enables.
const L12S_CTRL: u8 = 0x3A;
const L12S_1V85: u8 = 46;

/// GPIOn_SET = 0x08 + n: MODE 1:0, DRV_STR 2, PD 3, PU 4, OUT 5, OEN 6.
const GPIO0_SET: u8 = 0x08;
const GPIO_STATUS1: u8 = 0x06;
const GPIO_OUT: u8 = 1 << 5;
const GPIO_OEN: u8 = 1 << 6;
const GPIO_CS: u8 = 0;
const GPIO_BB: u8 = 1;
const GPIO_BUCK: u8 = 3;

/// SLG51002: 16-bit register addresses, 8-bit values.
const SLG_BUS: &str = "14";
const SLG_ADDR: u8 = 0x75;
const SLG_ID: u16 = 0x1105; // three bytes: 0xAFDA01 rev AA, 0xB13103 rev AB
const SLG_LDO_ENABLE: u16 = 0x110D; // bit n-1 = LDOn
const SLG_VSEL: [u16; 8] = [0x2000, 0x2200, 0x2300, 0x2500, 0x2700, 0x2900, 0x3100, 0x3200];
/// LDOn's status is VSEL + 0xC1; bit 1 = output in range.
const SLG_STATUS: u16 = 0xC1;
const SLG_VOUT_OK: u8 = 1 << 1;
/// The voltages the phone's device tree asks for, in mV (dtbo SHIBA MP).
const SLG_MV: [u32; 8] = [2250, 2800, 3000, 2950, 2900, 1100, 1100, 970];

/// The selector for `mv` on LDO `n` (1-based): 1.2 V + 10 mV x sel on
/// LDO1-5, 0.4 V + 5 mV x sel on LDO6-8 (selectors are absolute; the
/// part's MINV/MAXV only bound them).
fn slg_selector(n: usize, mv: u32) -> u8 {
    if n <= 5 {
        ((mv - 1200) / 10) as u8
    } else {
        ((mv - 400) / 5) as u8
    }
}

/// CMU_TOP's camera clocks CIS_CLK0..3: mux (parent in 2:0; 0 = 26 MHz
/// oscillator), divider (ratio + 1 in 4:0), gate (bit 20 manual, 21 on).
const CMU_TOP: usize = 0x2604_0000;
const CIS_MUX: usize = 0x1010;
const CIS_DIV: usize = 0x1810;
const CIS_GATE: usize = 0x2038;

fn pmic() -> Result<Pmic, String> {
    Acpm::pmic().map(Pmic).ok_or_else(|| String::from("campower: no usable ACPM channel"))
}

fn hex(v: Option<u8>) -> String {
    v.map(|v| format!("{v:#04x}")).unwrap_or_else(|| String::from("?"))
}

fn slg_read(reg: u16, n: usize) -> Result<Vec<u8>, String> {
    let bus = crate::zuma_i2c::bus(SLG_BUS).ok_or("no i2c14")?;
    bus.write_read(SLG_ADDR, &[(reg >> 8) as u8, reg as u8], n)
}

fn slg_write(reg: u16, value: u8) -> Result<(), String> {
    let bus = crate::zuma_i2c::bus(SLG_BUS).ok_or("no i2c14")?;
    bus.write_read(SLG_ADDR, &[(reg >> 8) as u8, reg as u8, value], 0).map(|_| ())
}

/// Set SLG51002 LDO `n` (1-based) to the device tree's voltage, check it
/// against the part's MINV/MAXV, turn it on and wait for VOUT_OK.
fn slg_ldo_on(n: usize) -> Result<String, String> {
    let vsel = SLG_VSEL[n - 1];
    let sel = slg_selector(n, SLG_MV[n - 1]);
    let range = slg_read(vsel + 0x60, 2)?;
    if sel < range[0] || sel > range[1] {
        return Err(format!("LDO{n}: selector {sel:#04x} outside {:#04x}..{:#04x}", range[0], range[1]));
    }
    slg_write(vsel, sel)?;
    let en = slg_read(SLG_LDO_ENABLE, 1)?[0];
    slg_write(SLG_LDO_ENABLE, en | 1 << (n - 1))?;
    let mut status = 0;
    // LDO8 once needed more than 2 ms.
    for _ in 0..100 {
        delay_us(100);
        status = slg_read(vsel + SLG_STATUS, 1)?[0];
        if status & SLG_VOUT_OK != 0 {
            break;
        }
    }
    let ok = if status & SLG_VOUT_OK != 0 { "ok" } else { "NOT ok" };
    Ok(format!("slg LDO{n} {} mV (sel {sel:#04x}) status {status:#04x} {ok}", SLG_MV[n - 1]))
}

/// What the camera power looks like now; reads only.
pub fn state() -> String {
    let mut out = Vec::new();
    match pmic() {
        Ok(mut p) => {
            out.push(format!("s2mpg15 L12S_CTRL {}", hex(p.read_in(S2MPG15, BLOCK_REGULATORS, L12S_CTRL))));
            for n in 0..4u8 {
                out.push(format!("s2mpg15 GPIO{n}_SET {}", hex(p.read_in(S2MPG15, BLOCK_GPIO, GPIO0_SET + n))));
            }
            out.push(format!("s2mpg15 GPIO STATUS1 {}", hex(p.read_in(S2MPG15, BLOCK_GPIO, GPIO_STATUS1))));
        }
        Err(e) => out.push(e),
    }
    for n in [0usize, 1, 3] {
        let at = |base: usize| r32(CMU_TOP + base + 4 * n);
        out.push(format!("CIS_CLK{n}: mux {:#x} div {:#x} gate {:#x}", at(CIS_MUX), at(CIS_DIV), at(CIS_GATE)));
    }
    match slg_read(SLG_ID, 3) {
        Ok(id) => {
            out.push(format!("slg51002 id {:02x}{:02x}{:02x}", id[0], id[1], id[2]));
            if let Ok(en) = slg_read(SLG_LDO_ENABLE, 1) {
                out.push(format!("slg51002 LDO enable {:#04x}", en[0]));
            }
            for (i, &vsel) in SLG_VSEL.iter().enumerate() {
                let v = slg_read(vsel, 1).ok().map(|b| b[0]);
                let m = slg_read(vsel + 0x60, 2).ok();
                out.push(format!(
                    "slg51002 LDO{} vsel {} minv/maxv {}",
                    i + 1,
                    hex(v),
                    m.map(|m| format!("{:#04x}/{:#04x}", m[0], m[1])).unwrap_or_else(|| String::from("?"))
                ));
            }
        }
        Err(e) => out.push(format!("slg51002: {e}")),
    }
    out.join("\n")
}

fn gpio_high(p: &mut Pmic, n: u8) -> Result<(), String> {
    let reg = GPIO0_SET + n;
    let now = p.read_in(S2MPG15, BLOCK_GPIO, reg).ok_or(format!("GPIO{n}: no answer"))?;
    if now & 3 != 0 {
        // Linux never writes MODE; anything but 0 may hand the pin to
        // hardware control, so stop rather than fight it.
        return Err(format!("GPIO{n}_SET is {now:#04x}: MODE is not 0, not touching it"));
    }
    let both = GPIO_OUT | GPIO_OEN;
    if !p.update_in(S2MPG15, BLOCK_GPIO, reg, GPIO_OUT, GPIO_OUT) || !p.update_in(S2MPG15, BLOCK_GPIO, reg, both, both) {
        return Err(format!("GPIO{n}: refused"));
    }
    Ok(())
}

/// Bring the SLG51002 up the way its Linux driver does and read its id.
pub fn power_pmic() -> String {
    let mut log = Vec::new();
    let result = (|| -> Result<(), String> {
        let mut p = pmic()?;
        let ok = p.update_in(S2MPG15, BLOCK_REGULATORS, L12S_CTRL, L12S_1V85, 0x3f)
            && p.update_in(S2MPG15, BLOCK_REGULATORS, L12S_CTRL, 0x80, 0x80);
        log.push(format!("L12S {} -> {}", if ok { "on" } else { "refused" }, hex(p.read_in(S2MPG15, BLOCK_REGULATORS, L12S_CTRL))));
        if !ok {
            return Err(String::from("LDO12S refused"));
        }
        for (name, n, wait) in [("bb", GPIO_BB, 2000), ("buck", GPIO_BUCK, 2000), ("cs", GPIO_CS, 10_000)] {
            gpio_high(&mut p, n)?;
            delay_us(wait);
            log.push(format!("GPIO{n} ({name}) high -> {}", hex(p.read_in(S2MPG15, BLOCK_GPIO, GPIO0_SET + n))));
        }
        log.push(format!("GPIO STATUS1 {}", hex(p.read_in(S2MPG15, BLOCK_GPIO, GPIO_STATUS1))));
        let bus = crate::zuma_i2c::bus(SLG_BUS).ok_or("no i2c14")?;
        bus.power_up();
        let id = slg_read(SLG_ID, 3)?;
        log.push(format!("slg51002 id {:02x}{:02x}{:02x}", id[0], id[1], id[2]));
        Ok(())
    })();
    if let Err(e) = result {
        log.push(format!("campower: {e}"));
    }
    log.join("\n")
}

// --- one sensor --------------------------------------------------------------

/// PERIC0's GPIO banks: gppN at 0x10840000 + 0x20 x N.
const fn gpp(bank: usize, pin: u32) -> Pin {
    Pin { bank: 0x1084_0000 + 0x20 * bank, pin }
}

/// A step of a sensor's power-up (the order of LWIS's
/// `power-up-seqs` in the device tree), followed by a wait in us.
#[derive(Clone, Copy)]
enum Step {
    Slg(usize),
    Gpio15(u8),
    CamIo,
    Mclk,
    Reset,
}

struct Sensor {
    name: &'static str,
    bus: &'static str,
    addr: u8,
    /// CIS_CLKn feeding the sensor, and the pin it leaves the SoC on
    /// (function 2 = clock out).
    clock: usize,
    mclk: Pin,
    reset: Pin,
    steps: &'static [(Step, u64)],
}

const SENSORS: [Sensor; 3] = [
    Sensor {
        // Ultra-wide ("sandworm"): 8-bit values, likely Sony (model id at 0x0016).
        name: "wide",
        bus: "3",
        addr: 0x1a,
        clock: 0,
        mclk: gpp(3, 0),
        reset: gpp(6, 3),
        steps: &[
            (Step::Slg(1), 500),
            (Step::Slg(8), 750),
            (Step::CamIo, 0),
            (Step::Slg(6), 0),
            (Step::Slg(4), 0),
            (Step::Slg(2), 100),
            (Step::Mclk, 1000),
            (Step::Reset, 10_000),
        ],
    },
    Sensor {
        // Main ("boitata"): Samsung, chip id at 0x0000.
        name: "main",
        bus: "1",
        addr: 0x3d,
        clock: 3,
        mclk: gpp(9, 0),
        reset: gpp(2, 2),
        steps: &[
            (Step::Slg(1), 500),
            (Step::Gpio15(2), 10),
            (Step::Slg(8), 750),
            (Step::CamIo, 0),
            (Step::Slg(4), 2000),
            (Step::Reset, 1000),
            (Step::Mclk, 9000),
        ],
    },
    Sensor {
        // Front ("dokkaebi"): Samsung, chip id at 0x0000.
        name: "front",
        bus: "2",
        addr: 0x10,
        clock: 1,
        mclk: gpp(5, 0),
        reset: gpp(4, 2),
        steps: &[
            (Step::Slg(1), 1000),
            (Step::Slg(8), 1000),
            (Step::CamIo, 1000),
            (Step::Slg(3), 1000),
            (Step::Slg(7), 1000),
            (Step::Mclk, 1000),
            (Step::Reset, 10_000),
        ],
    },
];

/// CIS_CLKn on: gate forced on (manual), mux and divider as the boot left
/// them (26 MHz oscillator, divider 1, as read on the phone).
fn clock_on(n: usize) -> String {
    let gate = CMU_TOP + CIS_GATE + 4 * n;
    w32(gate, r32(gate) | 3 << 20);
    format!(
        "CIS_CLK{n}: mux {:#x} div {:#x} gate {:#x}",
        r32(CMU_TOP + CIS_MUX + 4 * n),
        r32(CMU_TOP + CIS_DIV + 4 * n),
        r32(gate)
    )
}

fn power_sensor(s: &Sensor) -> String {
    let mut log = Vec::new();
    let result = (|| -> Result<(), String> {
        if slg_read(SLG_ID, 3).is_err() {
            log.push(power_pmic());
        }
        let mut p = pmic()?;
        s.reset.set_level(false);
        s.reset.set_function(1);
        for &(step, wait) in s.steps {
            match step {
                Step::Slg(n) => log.push(slg_ldo_on(n)?),
                Step::Gpio15(n) => {
                    gpio_high(&mut p, n)?;
                    log.push(format!("s2mpg15 GPIO{n} high"));
                }
                Step::CamIo => {
                    let v = p.read_in(S2MPG15, BLOCK_REGULATORS, L12S_CTRL);
                    if v != Some(0x80 | L12S_1V85) {
                        return Err(format!("LDO12S is {} (campower pmic first)", hex(v)));
                    }
                }
                Step::Mclk => {
                    log.push(clock_on(s.clock));
                    s.mclk.set_function(2);
                }
                Step::Reset => s.reset.set_level(true),
            }
            delay_us(wait);
        }
        let bus = crate::zuma_i2c::bus(s.bus).ok_or("no bus")?;
        bus.power_up();
        log.push(format!("i2c{} scan: {:x?}", s.bus, bus.scan()));
        for reg in [0x0000u16, 0x0016] {
            match bus.write_read(s.addr, &[(reg >> 8) as u8, reg as u8], 4) {
                Ok(b) => log.push(format!("{} {:#04x} reg {reg:#06x}: {:02x?}", s.name, s.addr, b)),
                Err(e) => log.push(format!("{} {:#04x} reg {reg:#06x}: {e}", s.name, s.addr)),
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        log.push(format!("campower: {e}"));
    }
    log.join("\n")
}

/// Power a sensor and check its chip ID: its log, or what failed.
fn power_checked(s: &Sensor, id: &str) -> Result<String, String> {
    let log = power_sensor(s);
    if log.contains("campower:") || !log.contains(id) {
        return Err(log);
    }
    Ok(log)
}

/// Power the main camera (`zuma_csis`): its log, or what failed.
pub fn power_main() -> Result<String, String> {
    power_checked(&SENSORS[1], "reg 0x0000: [08, ef")
}

/// Power the ultra wide camera (`zuma_csis`), the IMX386.
pub fn power_wide() -> Result<String, String> {
    power_checked(&SENSORS[0], "reg 0x0016: [03, 86")
}

/// Power the front camera (`zuma_csis`), the 3J1.
pub fn power_front() -> Result<String, String> {
    power_checked(&SENSORS[2], "reg 0x0000: [30, a1")
}

/// `adb shell campower ...` and `adb shell pmic ...`.
pub fn command(args: &[&str]) -> String {
    match args {
        ["state"] | [] => state(),
        ["pmic"] => power_pmic(),
        ["sensor", name] => match SENSORS.iter().find(|s| s.name == *name) {
            Some(s) => power_sensor(s),
            None => String::from("campower sensor wide|main|front"),
        },
        _ => String::from("campower state|pmic|sensor wide|main|front"),
    }
}

/// `pmic read BUS BLOCK REG` / `pmic update BUS BLOCK REG VALUE MASK`:
/// any PMIC register through ACPM (bus 0 S2MPG14, 1 S2MPG15).
pub fn pmic_command(args: &[&str]) -> String {
    let num = |s: &str| match s.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    };
    let usage = "pmic read BUS BLOCK REG | pmic update BUS BLOCK REG VALUE MASK";
    let nums: Option<Vec<u32>> = args.iter().skip(1).map(|a| num(a)).collect();
    let Some(n) = nums else { return String::from(usage) };
    let mut p = match pmic() {
        Ok(p) => p,
        Err(e) => return e,
    };
    match (args.first(), n.as_slice()) {
        (Some(&"read"), &[bus, block, reg]) if bus < 16 && block < 16 && reg < 256 => hex(p.read_in(bus, block, reg as u8)),
        (Some(&"update"), &[bus, block, reg, value, mask]) if bus < 16 && block < 16 && reg < 256 && value < 256 && mask < 256 => {
            let ok = p.update_in(bus, block, reg as u8, value as u8, mask as u8);
            format!("{} -> {}", if ok { "ok" } else { "refused" }, hex(p.read_in(bus, block, reg as u8)))
        }
        _ => String::from(usage),
    }
}

/// `dvfs get DOMAIN` / `dvfs set DOMAIN KHZ`: an ACPM DVFS domain's rate
/// (zuma: MIF 0, INT 1, INTCAM 10, CAM 12; see `zuma::Dvfs`). `set` asks
/// the firmware for a new operating point, voltage included.
pub fn dvfs_command(args: &[&str]) -> String {
    let num = |s: &str| match s.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    };
    let usage = "dvfs get DOMAIN [DOMAIN..] | dvfs set DOMAIN KHZ";
    let nums: Option<Vec<u32>> = args.iter().skip(1).map(|a| num(a)).collect();
    let Some(n) = nums else { return String::from(usage) };
    let Some(acpm) = Acpm::dvfs() else { return String::from("dvfs: no usable ACPM DVFS channel") };
    let mut d = Dvfs(acpm);
    let khz = |v: Option<u32>| v.map_or(String::from("no answer"), |k| format!("{k} kHz"));
    match (args.first(), n.as_slice()) {
        (Some(&"get"), domains) if !domains.is_empty() && domains.iter().all(|&x| x < 17) => {
            domains.iter().map(|&x| format!("domain {x}: {}", khz(d.get(x)))).collect::<Vec<_>>().join("\n")
        }
        (Some(&"set"), &[domain, rate]) if domain < 17 => {
            let answer = d.set(domain, rate).map_or(String::from("no answer"), |w| format!("{w:#x}"));
            format!("domain {domain} <- {rate} kHz: answer {answer}, now {}", khz(d.get(domain)))
        }
        _ => String::from(usage),
    }
}
