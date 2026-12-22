//! The Pixel 8's cameras as frame sources inside gen (docs/camera.md,
//! "Pixel 8: the phone's own cameras", steps 4 and 5): the main GN2 on I2C
//! bus 1 with its C-PHY on CSIS link 1, the front 3J1 on bus 2 with its
//! D-PHY on link 6, the ultra wide IMX386 on bus 3 with its D-PHY on link
//! 0, the ISP front end's CSIS core writing RAW10 frames to
//! memory through LoCH 0, and `develop` turning one into a photo. The order
//! is the one `tools/csis_bringup.py` found on the phone.
//!
//! The sensors' register lists and the PHY's settings are Google's and are
//! not in this repository: `tools/camtable.py` hands them over the debug
//! bridge (`camtable put`) into `TABLES`, as "gn2-init", "gn2-mode",
//! "3j1-init", "3j1-mode", "imx386-init", "imx386-mode" and "dcphy". A camera whose tables are missing
//! is not offered.
//!
//! Bring-up limits, all measured: ABL leaves the ISP front end's NOC at
//! 110.6 MHz, which a 4080-pixel line overruns at the sensor's stock 1800
//! Msps (link ERR_DESKEW_OVER). Without touching a voltage, the sensor's
//! output clock goes to a quarter (0x0312 = 2), lines four times as long
//! (0x0342) and the link to 450 Msps: about two frames a second.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;

use crate::camera_tables::{self, Item, PhySection, Tables};
use crate::develop::{self, Cfa, Look, Raw10};
use crate::zuma::{delay_us, wait_for};

fn r32(addr: usize) -> u32 {
    // SAFETY: the ISP front end, its PHY, sysreg and S2MPUs and the PMU are
    // device blocks in gen's device mapping.
    unsafe { (addr as *const u32).read_volatile() }
}

fn w32(addr: usize, value: u32) {
    // SAFETY: as for r32.
    unsafe { (addr as *mut u32).write_volatile(value) };
}

fn update(addr: usize, mask: u32, value: u32) {
    w32(addr, (r32(addr) & !mask) | (value & mask));
}

// --- the tables ---------------------------------------------------------------

static mut TABLES: Tables = Tables::new();

fn tables() -> &'static mut Tables {
    // SAFETY: only the boot core runs kernel code, never re-entrantly.
    unsafe { &mut *(&raw mut TABLES) }
}

const PHY_FILE: &str = "dcphy";

/// Has the host handed gen everything camera `i` needs?
fn ready_cam(i: usize) -> bool {
    [CAMS[i].init, CAMS[i].mode, PHY_FILE].iter().all(|n| tables().get(n).is_some())
}

/// Can the main camera take a photo?
pub fn ready_main() -> bool {
    ready_cam(MAIN)
}

/// Can the front camera take a photo?
pub fn ready_front() -> bool {
    ready_cam(FRONT)
}

/// A photo from the main camera (`shoot`).
pub fn shoot_main(max_w: u32, max_h: u32, log: &mut Vec<String>) -> Result<(u32, u32, Vec<u8>), String> {
    shoot(MAIN, max_w, max_h, log)
}

/// Can the ultra wide camera take a photo?
pub fn ready_wide() -> bool {
    ready_cam(WIDE)
}

/// A photo from the ultra wide camera (`shoot`).
pub fn shoot_wide(max_w: u32, max_h: u32, log: &mut Vec<String>) -> Result<(u32, u32, Vec<u8>), String> {
    shoot(WIDE, max_w, max_h, log)
}

/// A photo from the front camera (`shoot`).
pub fn shoot_front(max_w: u32, max_h: u32, log: &mut Vec<String>) -> Result<(u32, u32, Vec<u8>), String> {
    shoot(FRONT, max_w, max_h, log)
}

/// `camtable put NAME HEX | clear [NAME] | list`.
pub fn camtable_command(args: &[&str]) -> String {
    match args {
        ["put", name, hex] => match camera_tables::decode_hex(hex).and_then(|b| tables().append(name, &b)) {
            Ok(len) => format!("ok {len}"),
            Err(e) => format!("camtable: {e}"),
        },
        ["clear"] => {
            tables().clear(None);
            String::from("ok")
        }
        ["clear", name] => {
            tables().clear(Some(name));
            String::from("ok")
        }
        ["list"] | [] => {
            let lines: Vec<String> = tables().list().map(|(n, len)| format!("{n} {len}")).collect();
            if lines.is_empty() { String::from("no tables") } else { lines.join("\n") }
        }
        _ => String::from("camtable put NAME HEX | clear [NAME] | list"),
    }
}

// --- the receive PHY -------------------------------------------------------------

const PHY: usize = 0x1C10_0000;
const BIAS: usize = PHY + 0x1000;
const LANE: usize = 0x100;
const PMU_PHY_ISO: usize = 0x1546_3EBC;
const PD_ISPFE_STATUS: usize = 0x1546_2484;
const SYSREG_RESET: usize = 0x1C02_0500;
/// Every PHY slave in the phone's DT (offset, data lanes; 0 = clock only).
const SLAVES: [(usize, usize); 9] =
    [(0x1200, 4), (0x1700, 4), (0x2200, 4), (0x2700, 4), (0x2C00, 0), (0x3100, 4), (0x3600, 0), (0x3700, 4), (0x3C00, 0)];

fn smc(x: [u64; 4]) -> u64 {
    let r0: u64;
    // SAFETY: the PMU update call Linux's exynos_pmu_update makes; the
    // monitor changes only the named bit.
    unsafe {
        asm!(
            "smc #0",
            inout("x0") x[0] => r0,
            inout("x1") x[1] => _,
            inout("x2") x[2] => _,
            inout("x3") x[3] => _,
            out("x4") _, out("x5") _, out("x6") _, out("x7") _,
            options(nostack)
        );
    }
    r0
}

fn run_block(section: &PhySection, columns: &[u32], block: u8, base: usize) -> Result<(), String> {
    for op in section.ops.iter().filter(|o| o.block == block) {
        let value = PhySection::value(op, columns)?;
        let at = base + op.offset as usize;
        match op.op {
            0 => w32(at, value),
            _ => update(at, op.mask, value),
        }
    }
    Ok(())
}

/// The DC-PHY's isolation off and the camera's receive path set: for C-PHY
/// every slave out of reset and its trios set (as found on the phone), for
/// D-PHY the camera's slave, its clock lane and data lanes (omamobile's
/// phy-gs201-mipi-dcphy-rx.c), each with the bias block, at the camera's
/// rate.
fn phy_on(log: &mut Vec<String>) -> Result<(), String> {
    let c = cam();
    let [dphy, cphy] = camera_tables::phy_sections(tables().get(PHY_FILE).ok_or("no PHY file")?)?;
    if r32(PMU_PHY_ISO) & 1 == 0 {
        // The monitor's atomic "set" alias, as Linux's exynos_pmu_update.
        let alias = (PMU_PHY_ISO & !0xFFFF) | (PMU_PHY_ISO & 0x3FFF) | 0xC000;
        let r = smc([0x8200_0504, alias as u64, 1, 0]);
        log.push(format!("PHY isolation off: smc {r:#x}"));
        if r32(PMU_PHY_ISO) & 1 == 0 {
            return Err(String::from("the DC-PHY's isolation is still on"));
        }
    }
    match c.phy {
        Phy::C { trios: _ } => {
            let cphy = cphy.ok_or("the PHY file has no C-PHY section")?;
            let columns = cphy.columns(rate())?;
            update(SYSREG_RESET, 0x1FF, 0x1FF);
            run_block(&cphy, columns, 0, BIAS)?;
            for (offset, lanes) in SLAVES {
                for i in 0..lanes.min(3) {
                    run_block(&cphy, columns, 1, PHY + offset + LANE * (i + 1))?;
                }
            }
        }
        Phy::D { lanes, slave, partner, reset } => {
            let dphy = dphy.ok_or("the PHY file has no D-PHY section")?;
            let columns = dphy.columns(rate())?;
            let clk = PHY + slave;
            update(SYSREG_RESET, reset, reset);
            w32(clk, 0);
            if partner != 0 {
                w32(PHY + partner, 0);
            }
            for i in 0..lanes as usize {
                w32(clk + LANE * (i + 1), 0);
            }
            delay_us(1000);
            run_block(&dphy, columns, 0, BIAS)?;
            run_block(&dphy, columns, 2, clk)?;
            if partner != 0 && lanes > 2 {
                w32(PHY + partner, r32(clk));
            }
            for i in 0..lanes as usize {
                run_block(&dphy, columns, 1, clk + LANE * (i + 1))?;
            }
            delay_us(1000);
        }
    }
    Ok(())
}

// --- the CSIS link ---------------------------------------------------------------

const CMN_CTRL: usize = 0x04;
const UPD_SDW: usize = 0x0C;
const INT_MSK0: usize = 0x10;
const INT_SRC0: usize = 0x14;
const INT_MSK1: usize = 0x18;
const INT_SRC1: usize = 0x1C;
const LRTE_CONFIG: usize = 0x600;
const DBG_OPTION: usize = 0x690;
/// Packet-delimiter (EPD) enable, spacers at reset: the GN2 ends its C-PHY
/// packets with LRTE delimiters. The reset value without it.
const LRTE_EPD: u32 = 0xFFFF_7FFF;
const LRTE_DEFAULT: u32 = 0x7FFF;
const INT0_ERRORS: u32 = 0x7F | (0xFFF << 12);
const INT1_WANTED: u32 = (1 << 2) | (1 << 1) | (0xF << 3);

fn link_base(n: usize) -> usize {
    0x1C04_0000 + 0x10000 * n
}

/// The camera's link on: channel 0 = VC 0 RAW10 (DT 0x2b) at its size, the
/// others parked, its lanes or trios, LRTE delimiters if it sends them.
fn link_on() {
    let c = cam();
    let (width, height) = (c.width, c.height);
    let (lanes, cphy) = match c.phy {
        Phy::C { trios } => (trios, 1 << 21),
        Phy::D { lanes, .. } => (lanes, 0),
    };
    let b = link_base(c.link);
    w32(b + CMN_CTRL, r32(b + CMN_CTRL) | 2); // soft reset
    delay_us(2000);
    let keep = r32(b + CMN_CTRL) & !(1 | 2 | (3 << 8) | (3 << 10) | (7 << 13) | (1 << 21));
    w32(b + DBG_OPTION, 0);
    w32(b + INT_SRC0, 0xFFFF_FFFF);
    w32(b + INT_SRC1, 0xFFFF_FFFF);
    for ch in 0..4 {
        let (dt, vc, resol) = if ch == 0 { (0x2B, 0, height << 16 | width) } else { (0x3F, 15, 0) };
        w32(b + 0x40 + 0x10 * ch, (dt << 2) | (3 << 12) | (vc << 16));
        w32(b + 0x44 + 0x10 * ch, resol);
    }
    w32(b + LRTE_CONFIG, if c.epd { LRTE_EPD } else { LRTE_DEFAULT });
    w32(b + UPD_SDW, 0xF);
    w32(b + INT_MSK0, INT0_ERRORS);
    w32(b + INT_MSK1, INT1_WANTED);
    w32(b + CMN_CTRL, keep | 1 | ((lanes - 1) << 8) | (3 << 10) | (2 << 13) | (1 << 12) | cphy);
}

// --- the CSIS core's WDMA -----------------------------------------------------

const CORE: usize = 0x1C32_0000;
const LOCH_INT_ISR: usize = 0x8C;
const LOCH_INT_IMR: usize = 0x94;
const LOCH_EN_SET: usize = 0xA0;
const LOCH_EN_CLR: usize = 0xA4;
const LOCH_ABORT: usize = 0xAC;
const FRAME_ID_CLR: usize = 0xB0;
const LOCH: usize = 0;
const S2MPUS: [usize; 3] = [0x1C14_0000, 0x1C18_0000, 0x1C1C_0000];
const S2MPU_PROT_EN_CLR: usize = 0x54;

// LoCH image registers (omamobile zumapro-csis-core.h).
const ABORT_DONE_ISR: usize = 0x004;
const WDMA_CONTEXT_ENABLE: usize = 0x018;
const WDMA_CONFIG_ENABLE: usize = 0x01C;
const WDMA_CONFIG_MISS: usize = 0x020;
const PROC_ISR: usize = 0x024;
const PROC_IER: usize = 0x02C;
const PROC_IMR: usize = 0x030;
const ERR_ISR: usize = 0x038;
const ERR_IMR: usize = 0x044;
const MSK: [usize; 4] = [0x060, 0x064, 0x06C, 0x070];
const ISP_RESOL: usize = 0x074;
const AUTO_REC: [usize; 2] = [0x078, 0x07C];
const BATCH_CTL: usize = 0x088;
const CTL: usize = 0x08C;
const LOCH_EN_STATUS: usize = 0x0A8;
const SQ: [usize; 4] = [0x108, 0x10C, 0x110, 0x114];
const BAYER_ENABLE: usize = 0x140;
const BAYER_CROP_EN: usize = 0x144;
const BAYER_MEM_FORMAT: usize = 0x150;
const BAYER_STRIDE: usize = 0x154;
const ADDR_LSB0: usize = 0x1C0;
const ADDR_MSB0: usize = 0x1C4;
/// PROC_ISR's DMA-done bit.
const DMA_DONE: u32 = 1 << 4;

fn img(reg: usize) -> usize {
    CORE + 0x400 + 0x400 * LOCH + reg
}

/// LoCH 0 takes `link`'s channel 0 and writes one frame, packed RAW10 as on
/// the wire, to `addr` (omamobile's zp_core_route and zp_core_wdma_start).
fn dma_on(link: usize, addr: u64, sq: u64, raw: Raw10) {
    for base in S2MPUS {
        w32(base + S2MPU_PROT_EN_CLR, 0xFF);
    }
    w32(img(WDMA_CONFIG_ENABLE), 0);
    w32(img(WDMA_CONTEXT_ENABLE), 0);
    if r32(img(LOCH_EN_STATUS)) & 0x100 != 0 {
        w32(CORE + LOCH_EN_SET, 1 << LOCH);
    }
    w32(CORE + LOCH_ABORT, 1 << LOCH);
    delay_us(20_000);
    w32(CORE + LOCH_EN_CLR, 1 << LOCH);
    for reg in [ABORT_DONE_ISR, PROC_ISR, ERR_ISR] {
        w32(img(reg), r32(img(reg)));
    }
    w32(CORE + LOCH_INT_ISR, 1 << LOCH);
    w32(CORE + FRAME_ID_CLR, 1 << LOCH);
    for reg in AUTO_REC {
        w32(img(reg), 0);
    }
    for reg in MSK {
        w32(img(reg), 1);
    }
    w32(img(CTL), ((link as u32) << 24) | (2 << 8));
    w32(img(BATCH_CTL), 0);
    w32(img(ISP_RESOL), raw.height << 16 | raw.width);
    w32(img(PROC_IER), 0x1 | 0x2 | 0x8 | 0x10);
    w32(img(BAYER_MEM_FORMAT), 4);
    w32(img(BAYER_STRIDE), raw.stride);
    w32(img(BAYER_CROP_EN), 0);
    w32(img(BAYER_ENABLE), 1);
    w32(img(SQ[0]), 0);
    w32(img(SQ[1]), 0);
    w32(img(SQ[2]), sq as u32);
    w32(img(SQ[3]), (sq >> 32) as u32);
    w32(img(ADDR_LSB0), addr as u32 & 0xFFFF_FFE0);
    w32(img(ADDR_MSB0), (addr >> 32) as u32 & 0xF);
    for reg in [PROC_ISR, ERR_ISR] {
        w32(img(reg), r32(img(reg)));
    }
    w32(img(WDMA_CONFIG_MISS), 1);
    w32(img(PROC_IMR), 0x1 | 0x2 | 0x10 | 0x20);
    w32(img(ERR_IMR), 0x3FFF);
    w32(CORE + LOCH_INT_ISR, 1 << LOCH);
    w32(CORE + LOCH_INT_IMR, r32(CORE + LOCH_INT_IMR) | 1 << LOCH);
    w32(img(WDMA_CONFIG_ENABLE), 1);
    w32(img(WDMA_CONTEXT_ENABLE), 1);
    w32(CORE + LOCH_EN_SET, 1 << LOCH);
}

// --- the frame buffer -------------------------------------------------------------

/// Where the frame goes: DRAM gen does not use (it held power-on noise
/// until the first capture), mapped by gen's identity map, and its status
/// queue below it.
const FRAME: u64 = 0x9_4100_0000;
const STATUS_QUEUE: u64 = 0x9_40F2_0000;

/// Drop the CPU's cached lines of a buffer the WDMA writes: it is not
/// coherent with them.
fn dcinval(addr: u64, len: u64) {
    let mut line = addr & !63;
    while line < addr + len {
        // SAFETY: the buffer is DMA memory nothing in gen holds; mapped
        // writable (checked by `shoot`).
        unsafe { asm!("dc ivac, {}", in(reg) line) };
        line += 64;
    }
    // SAFETY: completes the invalidation.
    unsafe { asm!("dsb sy") };
}

// --- the sensor ---------------------------------------------------------------

/// How a camera's receive PHY is wired.
#[derive(Clone, Copy)]
enum Phy {
    /// C-PHY trios on the link's own slave.
    C { trios: u32 },
    /// D-PHY lanes on `slave`, with `partner`'s clock lane (0: none) and
    /// these SYSREG_RESET bits.
    D { lanes: u32, slave: usize, partner: usize, reset: u32 },
}

/// One of the phone's cameras.
struct Cam {
    id: &'static str,
    bus: &'static str,
    addr: u8,
    width: u32,
    height: u32,
    /// Its tables' names.
    init: &'static str,
    mode: &'static str,
    /// Written after the mode, before each stream.
    overrides: &'static [(u16, u16)],
    /// Written after those unless at full speed (`FULL`): a slower output
    /// clock with longer lines, which the ISP front end keeps up with at
    /// its boot clocks.
    slow: &'static [(u16, u16)],
    /// 8-bit registers (Sony), not 16-bit ones with a page (Samsung)?
    val8: bool,
    cfa: Cfa,
    look: Look,
    link: usize,
    phy: Phy,
    /// Msps a trio, or Mbps a lane: slowed, and at full speed (the HAL's).
    rate: u32,
    full_rate: u32,
    /// Does it end packets with LRTE delimiters?
    epd: bool,
    power: fn() -> Result<String, String>,
    /// Its focus lens's driver on the same bus, if it has one (`lens_move`).
    lens: Option<u8>,
}

const MAIN: usize = 0;
const FRONT: usize = 1;
const WIDE: usize = 2;
const CAMS: [Cam; 3] = [
    // The GN2: the HAL's 4080x3072 mode, then no PDAF lines (0x0720), no
    // embedded data (0x0118; the link's channel takes DT 0x2b only), the
    // output clock at a quarter (0x0312) with lines four times as long
    // (0x0342), and a longer exposure than the mode's 20 lines (0x0202,
    // coarse integration time in lines).
    Cam {
        id: "main",
        bus: "1",
        addr: 0x3D,
        width: 4080,
        height: 3072,
        init: "gn2-init",
        mode: "gn2-mode",
        overrides: &[(0x0720, 0), (0x0118, 0), (0x0202, 0x2800)],
        slow: &[(0x0312, 2), (0x0342, 0x62C0)],
        val8: false,
        cfa: Cfa::Grbg,
        look: Look::PHONE,
        link: 1,
        phy: Phy::C { trios: 3 },
        rate: 450,
        full_rate: 1800,
        epd: true,
        power: crate::zuma_camera::power_main,
        lens: Some(0x0C),
    },
    // The 3J1: the HAL's 1920x1368 binned mode (D-PHY, four lanes, 1665
    // Mbps stock), the output clock halved (0x0312) with lines twice as
    // long (0x0342), no embedded data, and a longer exposure than its 256
    // lines (measured: noisy and dark indoors). Fixed focus.
    Cam {
        id: "front",
        bus: "2",
        addr: 0x10,
        width: 1920,
        height: 1368,
        init: "3j1-init",
        mode: "3j1-mode",
        overrides: &[(0x0118, 0), (0x0202, 0x0900)],
        slow: &[(0x0312, 2), (0x0342, 0x2CA0)],
        val8: false,
        cfa: Cfa::Grbg,
        look: Look::PHONE,
        link: 6,
        phy: Phy::D { lanes: 4, slave: 0x3100, partner: 0x3600, reset: (1 << 5) | (1 << 6) },
        rate: 832,
        full_rate: 1665,
        epd: false,
        power: crate::zuma_camera::power_front,
        lens: None,
    },
    // The IMX386: the HAL's 2016x1508 binned mode as it is (D-PHY, four
    // lanes, 1548 Mbps; measured: no overrun at this size). Its lens driver
    // is the same AK7375 type at 0x0f (stock "act-cornerfolk-sandworm").
    Cam {
        id: "wide",
        bus: "3",
        addr: 0x1A,
        width: 2016,
        height: 1508,
        init: "imx386-init",
        mode: "imx386-mode",
        overrides: &[],
        slow: &[],
        val8: true,
        cfa: Cfa::Rggb,
        look: Look::PHONE,
        link: 0,
        phy: Phy::D { lanes: 4, slave: 0x1200, partner: 0, reset: 1 << 0 },
        rate: 1548,
        full_rate: 1548,
        epd: false,
        power: crate::zuma_camera::power_wide,
        lens: Some(0x0F),
    },
];

/// The camera the functions below work on (`select`).
static mut CURRENT: usize = MAIN;
/// Has each camera's sensor been powered and loaded?
static mut LOADED: [bool; 3] = [false; 3];

fn cam() -> &'static Cam {
    // SAFETY: as in `tables`.
    &CAMS[unsafe { CURRENT }]
}

fn select(i: usize) {
    // SAFETY: as in `tables`.
    unsafe { CURRENT = i };
}

fn i2c() -> Result<&'static crate::zuma_i2c::Bus, String> {
    crate::zuma_i2c::bus(cam().bus).ok_or_else(|| format!("no I2C bus {}", cam().bus))
}

fn write16(reg: u16, value: u16) -> Result<(), String> {
    let [a, b] = reg.to_be_bytes();
    let [c, d] = value.to_be_bytes();
    i2c()?.write_read(cam().addr, &[a, b, c, d], 0).map(|_| ()).map_err(|e| format!("{} {reg:#06x}: {e}", cam().id))
}

/// Single 8-bit registers (0x0100 stream on/off) take one byte: a 16-bit
/// write would also set the next register.
fn write8(reg: u16, value: u8) -> Result<(), String> {
    let [a, b] = reg.to_be_bytes();
    i2c()?.write_read(cam().addr, &[a, b, value], 0).map(|_| ()).map_err(|e| format!("{} {reg:#06x}: {e}", cam().id))
}

fn run_table(name: &str) -> Result<usize, String> {
    let items = camera_tables::sensor_items(tables().get(name).ok_or_else(|| format!("no table {name}"))?)?;
    for item in &items {
        match *item {
            Item::Write { reg, value } if cam().val8 => write8(reg, value as u8)?,
            Item::Write { reg, value } => write16(reg, value)?,
            Item::WaitUs(us) => delay_us(us as u64),
        }
    }
    Ok(items.len())
}

/// Power the sensor and load its tables, once (they stay until gen
/// restarts, or a capture fails).
fn sensor_on(log: &mut Vec<String>) -> Result<(), String> {
    // SAFETY: as in `tables`.
    if unsafe { LOADED[CURRENT] } {
        return Ok(());
    }
    log.push((cam().power)()?);
    // Powered afresh, the lens is asleep again.
    // SAFETY: as in `tables`.
    unsafe { LENS_AT[CURRENT] = None };
    if !cam().val8 {
        write16(0xFCFC, 0x4000)?;
    }
    for name in [cam().init, cam().mode] {
        log.push(format!("{name}: {} items", run_table(name)?));
    }
    // SAFETY: as in `tables`.
    unsafe { LOADED[CURRENT] = true };
    Ok(())
}

// --- the lens ---------------------------------------------------------------------

/// The main and ultra wide cameras' focus actuators: AKM AK7375-type VCM
/// drivers on the sensor's bus (stock "act-cornerfolk" at 0x0c and
/// "act-cornerfolk-sandworm" at 0x0f), powered with the sensor (LDO12S and
/// the camera PMIC's LDO1, LDO4 and LDO8). Register 0x02 is the mode (0x20
/// asleep after power-up, 0 active), 0x00-0x01 the target, 12 bits from
/// bit 4. omamobile's ak7375 driver. They read back one register a read.
const LENS_MODE: u8 = 0x02;
const LENS_TARGET: u8 = 0x00;
pub const LENS_MAX: u16 = 4095;
/// Larger moves go in steps this big, a millisecond apart (quieter, and
/// the lens does not ring).
const LENS_STEP: u16 = 256;

/// Where each camera's lens is, once it was woken.
static mut LENS_AT: [Option<u16>; 3] = [None; 3];
/// Each camera's fixed focus position (`camera focus N`), or None to focus
/// by contrast.
static mut FOCUS: [Option<u16>; 3] = [None; 3];

fn lens_write(bytes: &[u8]) -> Result<(), String> {
    let addr = cam().lens.ok_or_else(|| format!("{} has no lens", cam().id))?;
    i2c()?.write_read(addr, bytes, 0).map(|_| ()).map_err(|e| format!("lens: {e}"))
}

/// Move the lens to `pos` (0..=LENS_MAX), waking it first.
fn lens_move(pos: u16) -> Result<(), String> {
    let pos = pos.min(LENS_MAX);
    // SAFETY: as in `tables`.
    let mut at = match unsafe { LENS_AT[CURRENT] } {
        Some(at) => at,
        None => {
            lens_write(&[LENS_MODE, 0])?;
            delay_us(1000);
            pos
        }
    };
    loop {
        at = if at < pos { (at + LENS_STEP).min(pos) } else { at.saturating_sub(LENS_STEP).max(pos) };
        let [hi, lo] = (at << 4).to_be_bytes();
        lens_write(&[LENS_TARGET, hi, lo])?;
        delay_us(1000);
        // SAFETY: as in `tables`.
        unsafe { LENS_AT[CURRENT] = Some(at) };
        if at == pos {
            return Ok(());
        }
    }
}

// --- a photo ---------------------------------------------------------------------

/// The camera's frame as the WDMA lays it out.
fn raw() -> Raw10 {
    let c = cam();
    Raw10 { width: c.width, height: c.height, stride: (c.width * 10 / 8).div_ceil(64) * 64, cfa: c.cfa }
}

fn frame_len() -> u64 {
    raw().stride as u64 * raw().height as u64
}

/// The camera whose PHY, link and WDMA are set: its frames need only the
/// WDMA re-armed.
static mut SET: Option<(usize, bool)> = None;

/// The sensor, PHY, links and WDMA set for a frame into `FRAME`; the
/// sensor not streaming yet.
fn setup(log: &mut Vec<String>) -> Result<(), String> {
    // SAFETY: as in `tables`.
    if !ready_cam(unsafe { CURRENT }) {
        return Err(String::from("the camera's tables are not loaded (tools/camtable.py)"));
    }
    if r32(PD_ISPFE_STATUS) & 1 == 0 {
        return Err(String::from("the ISP front end's power domain is off"));
    }
    if !crate::debug_bridge::range_mapped(FRAME, frame_len(), true) || !crate::debug_bridge::range_mapped(STATUS_QUEUE, 0x1000, true) {
        return Err(String::from("the frame buffer is not mapped"));
    }
    sensor_on(log)?;
    write8(0x0100, 0)?;
    if !cam().val8 {
        write16(0xFCFC, 0x4000)?;
    }
    let slow: &[(u16, u16)] = if full() { &[] } else { cam().slow };
    for &(reg, value) in cam().overrides.iter().chain(slow) {
        write16(reg, value)?;
    }
    phy_on(log)?;
    link_on();
    dcinval(FRAME, frame_len());
    dcinval(STATUS_QUEUE, 0x1000);
    dma_on(cam().link, FRAME, STATUS_QUEUE, raw());
    // SAFETY: as in `tables`.
    unsafe { SET = Some((CURRENT, full())) };
    Ok(())
}

// --- full speed ------------------------------------------------------------------

/// Stream at the HAL's rates (`camera speed full|slow`)? Needs the clocks
/// up while streaming (`clocks_up`), back down after. Measured: the GN2 at
/// 1800 Msps and the 3J1 at 1665 Mbps reach memory whole, without link or
/// WDMA errors, the GN2 at 30 fps (7.5 slowed).
static mut FULL: bool = true;
/// INT's rate before `clocks_up`, to go back to.
static mut INT_WAS: Option<u32> = None;

/// Is the current camera streaming at its full rate?
fn full() -> bool {
    // SAFETY: as in `tables`.
    let full = unsafe { FULL };
    full && cam().full_rate != cam().rate
}

fn rate() -> u32 {
    if full() { cam().full_rate } else { cam().rate }
}

const DVFS_INT: u32 = 1;
/// INT's level that the ISP front end's faster NOC clock needs
/// (omamobile's zuma camera driver: INT first, then the clock).
const INT_FULL_KHZ: u32 = 533_000;
/// The ISP front end's NOC clock divider (of SHARED3, 663.552 MHz): 5 at
/// boot (110.6 MHz), 1 at full speed (331.8 MHz).
const NOC_DIV: usize = 0x2604_18B4;
const NOC_DIV_BOOT: u32 = 5;
const NOC_DIV_FULL: u32 = 1;

/// Raise INT through the firmware's DVFS (its voltage with it), then the
/// front end's NOC clock; refuse unless INT reads back as raised.
fn clocks_up(log: &mut Vec<String>) -> Result<(), String> {
    let mut d = crate::zuma::Dvfs(crate::zuma::Acpm::dvfs().ok_or("no ACPM DVFS channel")?);
    // SAFETY: as in `tables`.
    if unsafe { INT_WAS }.is_none() {
        let was = d.get(DVFS_INT).ok_or("INT's rate: no answer")?;
        unsafe { INT_WAS = Some(was) };
    }
    d.set(DVFS_INT, INT_FULL_KHZ);
    let now = d.get(DVFS_INT);
    if now != Some(INT_FULL_KHZ) {
        clocks_down();
        return Err(format!("INT did not rise: {now:?} kHz"));
    }
    w32(NOC_DIV, NOC_DIV_FULL);
    log.push(format!("INT {INT_FULL_KHZ} kHz, ISP front end NOC divider {NOC_DIV_FULL}"));
    Ok(())
}

/// The NOC clock back first, then INT.
fn clocks_down() {
    w32(NOC_DIV, NOC_DIV_BOOT);
    // SAFETY: as in `tables`.
    let was = unsafe { INT_WAS };
    unsafe { INT_WAS = None };
    if let Some(was) = was {
        if let Some(acpm) = crate::zuma::Acpm::dvfs() {
            crate::zuma::Dvfs(acpm).set(DVFS_INT, was);
        }
    }
}

/// Let the WDMA take the next frame that starts: clear its status and
/// enable its configuration again (it takes one frame per enable).
fn rearm() {
    for reg in [PROC_ISR, ERR_ISR] {
        w32(img(reg), r32(img(reg)));
    }
    w32(img(WDMA_CONFIG_ENABLE), 1);
}

/// A session of frames: the sensor streams while it lives.
struct Stream;

impl Stream {
    /// Start streaming, setting everything up unless it already is.
    fn start(log: &mut Vec<String>) -> Result<Stream, String> {
        // SAFETY: as in `tables`.
        if full() {
            clocks_up(log)?;
        }
        // From here on, dropping the stream puts the clocks back.
        let stream = Stream;
        if unsafe { SET != Some((CURRENT, full())) } {
            setup(log)?;
        }
        write8(0x0100, 1)?;
        Ok(stream)
    }

    /// The next frame that starts from now, in `FRAME`: valid until the
    /// next call.
    fn frame(&mut self, log: &mut Vec<String>) -> Result<&'static [u8], String> {
        rearm();
        let done = wait_for(3_000_000, || r32(img(PROC_ISR)) & DMA_DONE != 0);
        let (proc_, err) = (r32(img(PROC_ISR)), r32(img(ERR_ISR)));
        if !done || err & !0x10 != 0 {
            let link = cam().link;
            let b = link_base(link);
            log.push(format!(
                "link {link}: SRC0 {:#x} SRC1 {:#x}; LoCH {LOCH}: PROC {proc_:#x} ERR {err:#x}",
                r32(b + INT_SRC0),
                r32(b + INT_SRC1)
            ));
        }
        if !done {
            return Err(String::from("no frame reached memory in 3 s"));
        }
        dcinval(FRAME, frame_len());
        // SAFETY: mapped (checked by `setup`), written by the WDMA and
        // invalidated; it writes no more until the next `rearm`.
        Ok(unsafe { core::slice::from_raw_parts(FRAME as *const u8, frame_len() as usize) })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        write8(0x0100, 0).ok();
        // A D-PHY link takes no frame after its sensor stops and starts
        // again (measured on the 3J1: link errors 0xa, no frame in 3 s)
        // until it is set up afresh; nor does the C-PHY one after the
        // clocks went down and up again (measured on the GN2: no frame,
        // link SRC1 0x6).
        let again = full() || matches!(cam().phy, Phy::D { .. });
        if full() {
            clocks_down();
        }
        if again {
            // SAFETY: as in `tables`.
            unsafe { SET = None };
        }
    }
}

/// Run `f` on a stream; if it fails, set everything up afresh next time.
fn with_stream<T>(log: &mut Vec<String>, f: impl FnOnce(&mut Stream, &mut Vec<String>) -> Result<T, String>) -> Result<T, String> {
    let r = Stream::start(log).and_then(|mut s| f(&mut s, log));
    if r.is_err() {
        // SAFETY: as in `tables`.
        unsafe {
            SET = None;
            LOADED[CURRENT] = false;
        }
    }
    r
}

/// The sharpness of the next frame with the lens at `pos`. That frame's
/// first lines were already exposing while the lens moved (measured: after
/// a jump from 1920 to 704 the next frame scores a third of a settled one),
/// which matters little for the sweep's small steps.
fn sharpness_at(stream: &mut Stream, pos: u16, log: &mut Vec<String>) -> Result<u64, String> {
    lens_move(pos)?;
    let s = develop::sharpness(stream.frame(log)?, raw())?;
    log.push(format!("lens {pos}: sharpness {s}"));
    Ok(s)
}

/// Focus by contrast: the sharpest of a coarse sweep, then of finer steps
/// around it. Returns the position. The peak is narrow (measured on the
/// GN2: about 300 of 4096 wide close up), so the coarse steps are 256.
fn autofocus(stream: &mut Stream, log: &mut Vec<String>) -> Result<u16, String> {
    let mut best = (0u64, 0u16);
    for pos in (0..=LENS_MAX).step_by(256) {
        best = best.max((sharpness_at(stream, pos, log)?, pos));
    }
    let around = best.1;
    for pos in [around.saturating_sub(128), around.saturating_sub(64), around + 64, around + 128] {
        if pos <= LENS_MAX {
            best = best.max((sharpness_at(stream, pos, log)?, pos));
        }
    }
    log.push(format!("focused at {}", best.1));
    Ok(best.1)
}

/// Develop without corrections (`camera look plain`), to compare?
static mut PLAIN_LOOK: bool = false;

fn look() -> Look {
    // SAFETY: as in `tables`.
    if unsafe { PLAIN_LOOK } { Look::PLAIN } else { cam().look }
}

/// Take one frame with camera `i` and develop it to at most `max_w` x
/// `max_h`. Returns the photo's size and RGB, with a log of the steps.
fn shoot(i: usize, max_w: u32, max_h: u32, log: &mut Vec<String>) -> Result<(u32, u32, Vec<u8>), String> {
    if !ready_cam(i) {
        return Err(String::from("the camera's tables are not loaded (tools/camtable.py)"));
    }
    select(i);
    let start = crate::zuma::counter();
    let raw = raw();
    let (w, h) = crate::photo::fit(raw.width / 2, raw.height / 2, max_w, max_h);
    let rgb = with_stream(log, |stream, log| {
        if cam().lens.is_some() {
            // SAFETY: as in `tables`.
            let pos = match unsafe { FOCUS[CURRENT] } {
                Some(pos) => pos,
                None => autofocus(stream, log)?,
            };
            lens_move(pos)?;
        }
        // The next frame was already exposing while the lens moved (and the
        // first after the sensor starts may be dark).
        stream.frame(log)?;
        Ok(develop::develop(stream.frame(log)?, raw, look(), w, h)?)
    })?;
    log.push(format!("developed {w}x{h} in {} ms", (crate::zuma::counter() - start) * 1000 / crate::zuma::frequency()));
    Ok((w, h, rgb))
}

/// `camera burst N`: N frames in a row, the lens alternating between two
/// positions so they tell apart; their times and sharpness.
fn burst(n: u32, log: &mut Vec<String>) -> Result<(), String> {
    let ms = |c: u64| c * 1000 / crate::zuma::frequency();
    select(MAIN);
    with_stream(log, |stream, log| {
        let t0 = crate::zuma::counter();
        for i in 0..n {
            let s = sharpness_at(stream, if i % 2 == 0 { 704 } else { 1920 }, log)?;
            log.push(format!("frame {i}: {} ms, sharpness {s}", ms(crate::zuma::counter() - t0)));
        }
        Ok(())
    })
}

/// `camera shoot`: a photo into gen's album.
pub fn camera_command(args: &[&str]) -> String {
    match args {
        ["shoot"] | ["shoot", _] => {
            let Some(i) = by_name(args.get(1)) else { return String::from("camera shoot [main|front|wide]") };
            let mut log = Vec::new();
            let r = shoot(i, crate::photo::MAX_WIDTH, crate::photo::MAX_HEIGHT, &mut log)
                .and_then(|(w, h, rgb)| crate::photo::album().add(w, h, rgb, CAMS[i].id).map(|p| p.url()).map_err(String::from));
            log.push(match r {
                Ok(url) => format!("camera: {url}"),
                Err(e) => format!("camera: {e}"),
            });
            log.join("\n")
        }
        ["focus", n] | ["focus", n, _] => {
            let Some(i) = by_name(args.get(2)).filter(|&i| CAMS[i].lens.is_some()) else {
                return String::from("focus N|auto [main|wide]");
            };
            let focus = match (*n, n.parse::<u16>()) {
                ("auto", _) => None,
                (_, Ok(pos)) if pos <= LENS_MAX => Some(pos),
                _ => return format!("focus takes 0..={LENS_MAX} or auto"),
            };
            // SAFETY: as in `tables`.
            unsafe { FOCUS[i] = focus };
            match focus {
                Some(pos) => format!("{} focus fixed at {pos}", CAMS[i].id),
                None => format!("{} focuses by contrast", CAMS[i].id),
            }
        }
        ["sweep", step] | ["sweep", step, _] => {
            let Ok(step) = step.parse::<u16>() else { return String::from("sweep STEP [main|wide]") };
            let Some(i) = by_name(args.get(2)).filter(|&i| CAMS[i].lens.is_some()) else {
                return String::from("sweep STEP [main|wide]");
            };
            let mut log = Vec::new();
            select(i);
            let r = with_stream(&mut log, |stream, log| {
                for pos in (0..=LENS_MAX).step_by(step.max(16) as usize) {
                    sharpness_at(stream, pos, log)?;
                }
                Ok(())
            });
            if let Err(e) = r {
                log.push(format!("camera: {e}"));
            }
            log.join("\n")
        }
        ["burst", n] => {
            let Ok(n) = n.parse::<u32>() else { return String::from("burst N") };
            let mut log = Vec::new();
            if let Err(e) = burst(n.min(64), &mut log) {
                log.push(format!("camera: {e}"));
            }
            log.join("\n")
        }
        ["look", "plain"] | ["look", "phone"] => {
            // SAFETY: as in `tables`.
            unsafe { PLAIN_LOOK = args[1] == "plain" };
            format!("photos developed with the {} look", args[1])
        }
        ["speed", "full"] | ["speed", "slow"] => {
            // SAFETY: as in `tables`.
            unsafe { FULL = args[1] == "full" };
            format!("cameras at {} speed", args[1])
        }
        ["state"] | [] => format!(
            "main {}, front {}, wide {}; full speed {}; lens {:?}; focus {:?}",
            if ready_main() { "ready" } else { "tables missing" },
            if ready_front() { "ready" } else { "tables missing" },
            if ready_wide() { "ready" } else { "tables missing" },
            // SAFETY: as in `tables`.
            unsafe { FULL },
            unsafe { LENS_AT },
            unsafe { FOCUS }
        ),
        _ => String::from("camera shoot [main|front|wide]|focus N|auto [main|wide]|sweep STEP [main|wide]|burst N|speed full|slow|look phone|plain|state"),
    }
}

/// A camera by its id ("main" when none is given).
fn by_name(name: Option<&&str>) -> Option<usize> {
    match name {
        None => Some(MAIN),
        Some(n) => CAMS.iter().position(|c| c.id == *n),
    }
}
