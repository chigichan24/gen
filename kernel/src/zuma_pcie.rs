//! The Pixel 8's second PCIe root complex (HSI2, one Gen3 lane), which the
//! Wi-Fi chip hangs on: from what the bootloader leaves (PHY isolated, link
//! down) to a trained link and the chip's vendor and device ID, read over
//! configuration space. No BAR of the chip is read or set here, and bus
//! mastering stays off on both ends, so the chip cannot reach memory, until
//! its driver (`zuma_wifi.rs`) asks and the S2MPU confines the chip.
//!
//! Runs only when the host asks (`adb shell pcie ...`), never at boot, and
//! in stages, so that a bus access that hangs the phone can be placed: each
//! stage prints before it touches a new block.
//!
//! The register addresses, values and their order are facts from Samsung's
//! and Google's drivers for this SoC: the PHY from omarchy's
//! `drivers/phy/samsung/phy-zuma-pcie.c` and Google's
//! `pcie-exynos-zuma-rc-cal.c` (channel 1), the controller from Google's
//! `pcie-exynos-rc.c` (`exynos_pcie_rc_establish_link`,
//! `exynos_pcie_setup_rc`), the pins from Google's `zuma-pcie.dtsi` and
//! `zuma-board-wlan.dtsi`. Most PHY registers have no public names.
//!
//! No clock is touched: HSI2 is powered and its gates are automatic when
//! gen starts, and Google's device tree lists no clocks for this controller
//! either. No regulator is touched. The one PMU write is the PHY's
//! isolation bit.

use alloc::format;
use alloc::string::String;
use core::arch::asm;

use core::sync::atomic::{AtomicBool, Ordering};

use crate::zuma::{delay_us, wait_for, Pin};

const ELBI: usize = 0x1312_0000;
const SOC: usize = 0x1313_0000;
const PCS: usize = 0x1314_0000;
const UDBG: usize = 0x1315_0000;
const PMA: usize = 0x1316_0000;
const DBI: usize = 0x1340_0000;
/// The CPU's window to configuration space, above the memory window.
const CONFIG: u64 = 0x60FF_E000;
const CONFIG_SIZE: u32 = 0x2000;

const PMU_PHY_ISO: usize = 0x1546_3EC8;

const PERST: Pin = Pin { bank: 0x1304_0000, pin: 0 }; // gph3-0, active low
const CLKREQ: Pin = Pin { bank: 0x1304_0000, pin: 1 }; // gph3-1
const WL_REG_ON: Pin = Pin { bank: 0x1304_0000, pin: 4 }; // gph3-4
const PIN_OUTPUT: u32 = 1;
const PIN_CLKREQ: u32 = 2;
const PULL_NONE: u32 = 0;
const PULL_UP: u32 = 3;

/// WL_REG_ON high to the first use of the chip: Google's `WIFI_TURNON_DELAY`.
const REG_ON_US: u64 = 200_000;
/// PERST# high to the start of training: `perst-delay-us` in the phone's DT.
const PERST_US: u64 = 15_000;

// ELBI: Samsung's control registers around the controller.
const LTSSM_ENABLE: usize = ELBI + 0x54;
const XFER_PENDING: usize = ELBI + 0x74;
const DEVICE_TYPE: usize = ELBI + 0x80;
const LINK_STATE: usize = ELBI + 0x2C8;
const LINKDOWN_RESET: usize = ELBI + 0x3A0;
const SOFT_RESET: usize = ELBI + 0x3A4;
const QCH_SEL: usize = ELBI + 0x3A8;
const EXIT_L1_MODE: usize = ELBI + 0x3BC;
const SLAVE_PEND_NAK: usize = ELBI + 0x3D8;
const MASTER_PEND_NAK: usize = ELBI + 0x474;
const DBI_L1_EXIT_OFF: usize = ELBI + 0x1078;
const PHY_RESET_COMMON: usize = ELBI + 0x1400;
const PHY_RESET_INIT: usize = ELBI + 0x1404;
const PHY_RESET_PORT: usize = ELBI + 0x1408;

/// `LINK_STATE` bits 5:0 when the link is up, and the last of the link's
/// power-saving states, which also mean "up".
const L0: u32 = 0x11;
const L1_IDLE: u32 = 0x14;

// The controller's own registers (Synopsys DesignWare), at DBI.
const PORT_LINK_CONTROL: usize = DBI + 0x710;
const LINK_WIDTH_SPEED: usize = DBI + 0x80C;
const GEN3_RELATED: usize = DBI + 0x890;
const MISC_CONTROL: usize = DBI + 0x8BC;
const AUX_CLOCK: usize = DBI + 0xB40;
const L1_SUBSTATES: usize = DBI + 0xB44;
const PM_CONTROL: usize = DBI + 0x44;
const LINK_CAP: usize = DBI + 0x7C;
const LINK_STATUS: usize = DBI + 0x80;
const DEVICE_CONTROL2: usize = DBI + 0x98;
const LINK_CONTROL2: usize = DBI + 0xA0;
/// Outbound address translation, region 0.
const ATU0: usize = DBI + 0x30_0000;

type Table = [(u16, u32)];

const PMA_COMMON: &Table = &[
    (0x000, 0x88), (0x01C, 0x66), (0x1F4, 0x00), (0x514, 0x59), (0x51C, 0x11), (0x62C, 0x0E),
    (0x644, 0x22), (0x688, 0x03), (0x6D4, 0x28), (0x788, 0x64), (0x78C, 0x64), (0x790, 0x50),
    (0x794, 0x50), (0x944, 0x05), (0x948, 0x05), (0x94C, 0x05), (0x950, 0x05),
    // The 38.4 MHz reference goes by the external PLL.
    (0x590, 0x02), (0x7F8, 0xB0), (0x730, 0x08),
    // L1.2: its delay, and no dependence on CLKREQ#.
    (0x344, 0xC0), (0x040, 0x04), (0x204, 0x03), (0x2D4, 0x1F), (0x358, 0x10),
    (0x018, 0x01),
    (0x514, 0x5B), (0x608, 0x0C), (0x60C, 0x0F), (0x610, 0x0F), (0x614, 0x0F), (0x618, 0x0F),
    (0x510, 0x80), (0x688, 0x03), (0x644, 0x23), (0x624, 0x11),
    // PLL margin at Gen1 and Gen2.
    (0x630, 0x0F), (0x6D0, 0x53),
];

const PMA_LANE: &Table = &[
    (0x1140, 0x04), (0x1144, 0x04), (0x1148, 0x04), (0x114C, 0x02), (0x1150, 0x00), (0x1154, 0x00),
    (0x1158, 0x00), (0x115C, 0x00), (0x12CC, 0x1C), (0x12DC, 0x6C), (0x130C, 0x29), (0x13B4, 0x2F),
    (0x1A64, 0x05), (0x1A68, 0x05), (0x1A84, 0x05), (0x1A88, 0x05), (0x1A98, 0x00), (0x1A9C, 0x00),
    (0x1AA8, 0x07), (0x1AB8, 0x00), (0x1ABC, 0x00), (0x1AF8, 0x90), (0x1B34, 0x03), (0x1BB0, 0x03),
    (0x1BB4, 0x03), (0x1BC0, 0x06), (0x1BC4, 0x06), (0x1BE8, 0x01), (0x1BF8, 0x04), (0x1C98, 0x00),
    (0x1CA4, 0x81),
    // For a Broadcom chip: leaving L1 substates drops the link without these.
    (0x1B20, 0x02), (0x1340, 0x23), (0x002C, 0x3C),
];

const PCS_TABLE: &Table = &[
    (0x190, 0x100B_0604), (0x154, 0x0007_00D5), (0x100, 0x1640_0000), (0x104, 0x0860_0000),
    (0x114, 0x1850_0000), (0x124, 0x6070_0000), (0x174, 0x7), (0x178, 0x100),
    // The Broadcom values of these two.
    (0x17C, 0x700), (0x110, 0x0160_0202),
];

/// The lane's power-down controls and the values that turn it off; 0 is on.
const LANE_OFF: &Table = &[(0x1044, 0x2A), (0x1048, 0xAA), (0x104C, 0xA8), (0x1050, 0x80), (0x185C, 0x0A)];

fn r32(addr: usize) -> u32 {
    // SAFETY: callers pass registers of the blocks named above, inside the
    // device GiB the kernel maps.
    unsafe { (addr as *const u32).read_volatile() }
}

fn w32(addr: usize, value: u32) {
    // SAFETY: as for r32. The barrier keeps writes to different blocks in
    // order, as Linux's writel does.
    unsafe {
        asm!("dsb st");
        (addr as *mut u32).write_volatile(value);
    }
}

fn update(addr: usize, clear: u32, set: u32) {
    w32(addr, (r32(addr) & !clear) | set);
}

fn write_table(base: usize, table: &Table) {
    for &(offset, value) in table {
        w32(base + offset as usize, value);
    }
}

fn set_pull(pin: Pin, pull: u32) {
    update(pin.bank + 8, 0xF << (4 * pin.pin), pull << (4 * pin.pin));
}

/// How far `up` has come. Each stage needs the one before it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Untouched,
    /// The PHY is out of isolation and powered down.
    Isolation,
    /// The chip has its WL_REG_ON, still in reset.
    Power,
    /// The PHY runs.
    Phy,
    /// The link is trained.
    Link,
    /// A stage went wrong; only a restart of the phone starts again.
    Failed,
}

static mut STAGE: Stage = Stage::Untouched;

fn stage() -> Stage {
    // SAFETY: only the boot core runs kernel code, never re-entrantly.
    unsafe { *(&raw const STAGE) }
}

fn set_stage(s: Stage) {
    // SAFETY: as for stage().
    unsafe { *(&raw mut STAGE) = s };
}

/// Into the kernel log before the step it names, so the log ends at the
/// step that hung.
fn step(what: &str) {
    crate::println!("pcie: {what}");
}

fn isolation_off() -> Result<String, String> {
    step("PMU: PHY isolation off");
    let before = r32(PMU_PHY_ISO);
    if before & 1 == 0 {
        // The monitor's atomic "set bit" alias (value: the bit's number),
        // as Linux's exynos-pmu does it. A plain write to an isolation
        // register reset the phone during the camera work.
        let alias = (PMU_PHY_ISO & !0xFFFF) | (PMU_PHY_ISO & 0x3FFF) | 0xC000;
        let r = pmu_set_bit(alias, 0);
        if r32(PMU_PHY_ISO) & 1 == 0 {
            return Err(format!("the PHY is still isolated (smc {r:#x}, {:#x})", r32(PMU_PHY_ISO)));
        }
    }
    let after = r32(PMU_PHY_ISO);

    step("PMA: PHY power-down (first PMA access)");
    update(PMA + 0x204, 0x3 << 2, 0);
    write_table(PMA, LANE_OFF);
    delay_us(1);
    w32(PMA + 0x208, 0xFF);
    delay_us(1);
    w32(PMA + 0x580, 0x0A);
    w32(PMA + 0x928, 0xAA);
    w32(PMA + 0x00C, 0x0A);
    delay_us(50);
    step("UDBG: external PLL off (first UDBG access)");
    update(UDBG + 0xC700, 1, 0);
    delay_us(10);
    Ok(format!("isolation: PMU {before:#x} -> {after:#x}, PHY powered down"))
}

fn pmu_set_bit(alias: usize, bit: u64) -> u64 {
    let r0: u64;
    // SAFETY: the PMU update call Linux's exynos-pmu makes; the monitor
    // changes only the named bit.
    unsafe {
        asm!(
            "smc #0",
            inout("x0") 0x8200_0504u64 => r0,
            inout("x1") alias as u64 => _,
            inout("x2") 1u64 => _,
            inout("x3") bit => _,
            out("x4") _, out("x5") _, out("x6") _, out("x7") _,
            options(nostack)
        );
    }
    r0
}

fn chip_power() -> Result<String, String> {
    step("pins: PERST# low, CLKREQ#, WL_REG_ON high");
    PERST.set_level(false);
    PERST.set_function(PIN_OUTPUT);
    set_pull(CLKREQ, PULL_UP);
    CLKREQ.set_function(PIN_CLKREQ);
    WL_REG_ON.set_level(false);
    WL_REG_ON.set_function(PIN_OUTPUT);
    set_pull(WL_REG_ON, PULL_NONE);
    WL_REG_ON.set_level(true);
    delay_us(REG_ON_US);
    Ok(format!(
        "power: WL_REG_ON {} for {} ms, PERST# {}, CLKREQ# {}",
        WL_REG_ON.level() as u8,
        REG_ON_US / 1000,
        PERST.level() as u8,
        CLKREQ.level() as u8
    ))
}

fn phy_on() -> Result<String, String> {
    step("SOC: PHY clock mode (first SOC access)");
    w32(SOC + 0x4000, 0x15);
    step("UDBG and PMA: power-downs cleared");
    update(UDBG + 0xC700, 0, 1);
    delay_us(100);
    w32(PMA + 0x00C, 0);
    w32(PMA + 0x928, 0x55);
    w32(PMA + 0x580, 0x02);
    w32(PMA + 0x208, 0);
    for &(offset, _) in LANE_OFF {
        w32(PMA + offset as usize, 0);
    }
    delay_us(10);

    step("DBI: de-emphasis (first DBI access)");
    update(LINK_WIDTH_SPEED, 1 << 20, 0);

    step("external PLL");
    w32(PMA + 0x32C, 3);
    update(UDBG + 0xC700, 0, 1);
    update(UDBG + 0xC700, 1 << 1, 0);
    let ext = wait_for(100_000, || r32(UDBG + 0xC734) & (1 << 2) != 0);
    if !ext {
        // Google goes on; switching the PHY to a clock that is not there
        // can hang the bus, so gen stops.
        return Err(format!("the external PLL does not lock (UDBG c734 = {:#x})", r32(UDBG + 0xC734)));
    }
    update(SOC + 0x4004, 1 << 2, 0);
    update(SOC + 0x4004, 0, 0x3 << 4);

    step("ELBI: root complex, soft reset, PHY reset");
    w32(DEVICE_TYPE, 4);
    w32(SOFT_RESET, 0xF);
    w32(SOFT_RESET, 0xD);
    delay_us(10);
    w32(SOFT_RESET, 0xF);
    delay_us(10);
    for level in [1, 0] {
        w32(PHY_RESET_INIT, level);
        w32(PHY_RESET_PORT, level);
        w32(PHY_RESET_COMMON, level);
    }
    w32(SLAVE_PEND_NAK, 1);

    step("PMA and PCS settings");
    write_table(PMA, PMA_COMMON);
    write_table(PMA, PMA_LANE);
    update(PMA + 0x1350, 0, 1);
    write_table(PCS, PCS_TABLE);

    step("PHY reset released");
    w32(PHY_RESET_INIT, 1);
    delay_us(10);
    w32(PHY_RESET_PORT, 1);
    w32(PHY_RESET_COMMON, 1);
    let pll = wait_for(100_000, || r32(PMA + 0xA80) & 1 != 0);
    let cdr = wait_for(100_000, || r32(PMA + 0x15C0) & (1 << 4) != 0);
    let calibrated = wait_for(100_000, || r32(PMA + 0x140C) & (1 << 7) != 0);
    w32(PMA + 0x32C, 0);
    w32(DBI_L1_EXIT_OFF, 1);
    let locks = format!("phy: external PLL {}, PLL {}, CDR {}, offset calibration {}", ext as u8, pll as u8, cdr as u8, calibrated as u8);
    if pll { Ok(locks) } else { Err(locks) }
}

/// The root port's own configuration, what Linux's `dw_pcie_setup_rc` and
/// Google's `exynos_pcie_setup_rc` leave, less the MSI block, and less bus
/// mastering: without it the port passes no memory request from the chip.
fn setup_root_port() {
    w32(MISC_CONTROL, 1); // the read-only registers become writable
    update(PORT_LINK_CONTROL, (0x3F << 16) | (1 << 7), (1 << 16) | (1 << 5)); // one lane
    update(LINK_WIDTH_SPEED, 0x1F << 8, 1 << 8);
    w32(DBI + 0x10, 0); // no BARs
    w32(DBI + 0x14, 0);
    update(DBI + 0x3C, 0xFF00, 0x0100); // INTA
    update(DBI + 0x18, 0x00FF_FFFF, 0x00FF_0100); // buses 0, 1..=0xff
    update(DBI + 0x04, 0xFFFF, 0x0102); // memory space and SERR#, no bus master
    update(DBI + 0x08, 0xFFFF_0000, 0x0604_0000); // a PCI bridge
    w32(DBI, 0xECED_144D); // Samsung's ID for this controller
    update(LINK_CAP, (0x7 << 15) | 0xF, (0x6 << 15) | 3); // L1 exit in 32..64 us, Gen3
    w32(AUX_CLOCK, 26);
    w32(L1_SUBSTATES, 0xEA);
    w32(PM_CONTROL, 0);
    update(LINK_CONTROL2, 0xF, 3);
    update(DEVICE_CONTROL2, 0xF, 5); // completion timeout 28..44 ms
    update(LINK_WIDTH_SPEED, 0, 1 << 17); // go for the higher speed after Gen1
}

fn link_up() -> Result<String, String> {
    step("root port set up");
    w32(UDBG + 0xC800, 0x421);
    w32(PMA + 0x32C, 0);
    w32(GEN3_RELATED, 0x1_2000); // no equalization
    PERST.set_level(true);
    delay_us(PERST_US);
    update(EXIT_L1_MODE, 0, 0x11);
    w32(LINKDOWN_RESET, 2);
    w32(XFER_PENDING, 1);
    update(QCH_SEL, 0xFFF, 0);
    w32(MASTER_PEND_NAK, 1);
    w32(DBI_L1_EXIT_OFF, 1);
    setup_root_port();

    step("link training");
    w32(LTSSM_ENABLE, 1);
    let mut deepest = 0;
    let up = wait_for(100_000, || {
        let s = r32(LINK_STATE) & 0x3F;
        deepest = s.max(deepest);
        s == L0
    });
    if !up {
        let s = r32(LINK_STATE);
        w32(LTSSM_ENABLE, 0);
        PERST.set_level(false);
        w32(XFER_PENDING, 0);
        return Err(format!("no link: state {:#x} (highest {deepest:#x})", s & 0x3F));
    }
    delay_us(3_000); // from Gen1 to the final speed
    wait_for(50_000, is_up);
    w32(XFER_PENDING, 0);
    Ok(link_text())
}

/// Before a restart: the link down and the chip off, as they were when gen
/// started, so that nothing on the bus is under way in the reset.
pub fn off() {
    if matches!(stage(), Stage::Untouched | Stage::Isolation) {
        return;
    }
    step("link and chip off");
    crate::zuma_wifi::let_go();
    let _ = bus_master(false);
    PERST.set_level(false);
    if stage() == Stage::Link {
        w32(XFER_PENDING, 1);
        w32(LTSSM_ENABLE, 0);
        w32(XFER_PENDING, 0);
    }
    WL_REG_ON.set_level(false);
    delay_us(10_000);
    set_stage(Stage::Failed); // no second start in this boot
}

fn is_up() -> bool {
    (L0..=L1_IDLE).contains(&(r32(LINK_STATE) & 0x3F))
}

fn link_text() -> String {
    let status = r32(LINK_STATUS);
    format!(
        "link: state {:#x}, Gen{} x{} (status {status:#010x})",
        r32(LINK_STATE) & 0x3F,
        (status >> 16) & 0xF,
        (status >> 20) & 0x3F
    )
}

/// Up to `last`, one stage after the other; stops at the first that fails.
fn up(last: Stage) -> String {
    let stages: [(Stage, fn() -> Result<String, String>); 4] = [
        (Stage::Isolation, isolation_off),
        (Stage::Power, chip_power),
        (Stage::Phy, phy_on),
        (Stage::Link, link_up),
    ];
    if stage() == Stage::Failed {
        return String::from("pcie: an earlier stage failed; restart the phone first");
    }
    let mut out = String::new();
    for (s, run) in stages {
        if s > last || s <= stage() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        match run() {
            Ok(line) => {
                step(&line);
                out.push_str(&line);
                set_stage(s);
            }
            Err(e) => {
                step(&format!("failed: {e}"));
                set_stage(Stage::Failed);
                out.push_str(&format!("failed: {e}"));
                return out;
            }
        }
    }
    if out.is_empty() { String::from("pcie: already there") } else { out }
}

/// What can be read at this stage: the PHY's and the controller's own
/// registers only once the PHY is out of isolation and clocked.
fn state() -> String {
    let mut out = format!(
        "PHY isolation {:#x}\nPERST# {} WL_REG_ON {} CLKREQ# {} (functions {} {} {})\nELBI: LTSSM enable {}, link state {:#x}, irq {:#x} {:#x} {:#x}",
        r32(PMU_PHY_ISO),
        PERST.level() as u8,
        WL_REG_ON.level() as u8,
        CLKREQ.level() as u8,
        PERST.function(),
        WL_REG_ON.function(),
        CLKREQ.function(),
        r32(LTSSM_ENABLE),
        r32(LINK_STATE) & 0x3F,
        r32(ELBI),
        r32(ELBI + 4),
        r32(ELBI + 8)
    );
    if matches!(stage(), Stage::Phy | Stage::Link) {
        out.push_str(&format!("\nroot port {:#010x}, {}", r32(DBI), link_text()));
    }
    out
}

// --- for the chip's driver (zuma_wifi.rs) ----------------------------------------

/// The CPU's window to the chip's memory space, in the phone's DT
/// (`ranges`), up to the configuration window.
pub const MEMORY: u32 = 0x6000_0000;
pub const MEMORY_END: u32 = 0x60FF_0000;

/// Is the link kept from saving power?
static HELD: AtomicBool = AtomicBool::new(false);

/// One outbound region: `from..from + size` to the same bus address, or,
/// for configuration, to bus 1, device 0.
fn translate(region: usize, from: u64, size: u32, kind: u32, target: u32) -> Result<(), String> {
    let at = ATU0 + region * 0x200;
    w32(at + 0x04, 0);
    w32(at + 0x08, from as u32);
    w32(at + 0x0C, (from >> 32) as u32);
    w32(at + 0x10, from as u32 + size - 1);
    w32(at + 0x14, target);
    w32(at + 0x18, 0);
    w32(at, kind);
    w32(at + 0x04, 1 << 31);
    if wait_for(10_000, || r32(at + 0x04) & (1 << 31) != 0) {
        Ok(())
    } else {
        Err(String::from("the address translation does not take effect"))
    }
}

fn map_config() -> Result<(), String> {
    // Type 0 configuration requests to bus 1, device 0, function 0.
    translate(0, CONFIG, CONFIG_SIZE, 4, 1 << 24)
}

/// The link up and kept awake, and both windows open. Bus mastering stays
/// off.
pub fn open() -> Result<(), String> {
    if stage() != Stage::Link {
        up(Stage::Link);
    }
    if stage() != Stage::Link || !is_up() {
        return Err(String::from("no PCIe link"));
    }
    HELD.store(true, Ordering::Relaxed);
    w32(XFER_PENDING, 1);
    map_config()?;
    w32(DBI + 0x20, (MEMORY_END - 1) & 0xFFF0_0000 | MEMORY >> 16);
    translate(1, MEMORY as u64, MEMORY_END - MEMORY, 0, MEMORY)
}

pub fn alive() -> bool {
    stage() == Stage::Link && is_up()
}

/// The chip's configuration space, after `open`.
pub fn config_read(offset: u32) -> u32 {
    assert!(offset % 4 == 0 && offset < 0x1000);
    crate::mmu::with_device_view(CONFIG + offset as u64, 4, |p| {
        // SAFETY: a word of the configuration window, mapped as device memory.
        unsafe { p.cast::<u32>().read_volatile() }
    })
}

pub fn config_write(offset: u32, value: u32) {
    assert!(offset % 4 == 0 && offset < 0x1000);
    crate::mmu::with_device_view(CONFIG + offset as u64, 4, |p| {
        // SAFETY: as in `config_read`.
        unsafe { p.cast_mut().cast::<u32>().write_volatile(value) }
    })
}

/// Let the chip reach memory, or stop it. Only once the S2MPU, asked again
/// here, holds it to its pool.
pub fn bus_master(on: bool) -> Result<(), String> {
    if on && !crate::zuma_s2mpu::pool_only() {
        return Err(String::from("the chip is not confined, so it gets no bus mastering"));
    }
    let bit = if on { 1 << 2 } else { 0 };
    if on || alive() {
        // The upper half are status bits that a one would clear.
        config_write(0x04, config_read(0x04) & 0xFFFB | bit);
    }
    w32(DBI + 0x04, r32(DBI + 0x04) & 0xFFFB | bit);
    Ok(())
}

/// The first 64 bytes of the chip's configuration space (bus 1, device 0,
/// function 0), read only.
fn config() -> String {
    if stage() != Stage::Link || !is_up() {
        return String::from("pcie: no link (`pcie up` first)");
    }
    step("config read of bus 1 device 0");
    w32(XFER_PENDING, 1);
    let mut words = [0u32; 16];
    let mapped = map_config();
    if mapped.is_ok() {
        for (i, w) in words.iter_mut().enumerate() {
            *w = config_read(i as u32 * 4);
        }
    }
    if !HELD.load(Ordering::Relaxed) {
        w32(XFER_PENDING, 0);
    }
    if let Err(e) = mapped {
        return format!("pcie: {e}");
    }
    let id = words[0];
    let mut out = format!(
        "bus 1 device 0: vendor {:04x} device {:04x}, class {:06x} revision {:02x}",
        id & 0xFFFF,
        id >> 16,
        words[2] >> 8,
        words[2] & 0xFF
    );
    step(&out);
    for (i, row) in words.chunks(4).enumerate() {
        out.push_str(&format!("\n{:02x}:", i * 16));
        for w in row {
            out.push_str(&format!(" {w:08x}"));
        }
    }
    out
}

/// `pcie state | up [isolation|power|phy|link] | config`.
pub fn command(args: &[&str]) -> String {
    match args {
        ["state"] => state(),
        ["up"] | ["up", "link"] => up(Stage::Link),
        ["up", "isolation"] => up(Stage::Isolation),
        ["up", "power"] => up(Stage::Power),
        ["up", "phy"] => up(Stage::Phy),
        ["config"] => config(),
        _ => String::from("pcie state | up [isolation|power|phy|link] | config"),
    }
}
