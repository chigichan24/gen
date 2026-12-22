//! The Pixel 8's UFS storage, read-only (Tensor G3 "zuma": a Samsung
//! Exynos UFS host controller, UFSHCI 3.0, with a Samsung M-PHY).
//!
//! The bootloader hands over with the controller enabled but the link in
//! Hibern8, the device held in reset and its power (VCC) off, so gen initializes it again the
//! way mainline Linux does for zuma (VCC on, then drivers/ufs/host/ufs-exynos.c
//! `zuma_ufs_drvs`, drivers/phy/samsung/phy-zumapro-ufs.c, as in
//! github.com/derekross/linux-omarchy-mobile): controller and device reset,
//! UniPro and PHY set-up, link startup, then the UFS device's own start
//! (NOP, fDeviceInit). After that gen sends SCSI READ (10) commands, and
//! WRITE (10) / SYNCHRONIZE CACHE only for a guest disk on a partition
//! named in `WRITABLE` (`userdata`, which the user gave to the Android
//! guest), inside that partition's bounds.
//!
//! Memory: the request list, the command descriptor and the data buffer
//! live in the bootloader's own reserved region (`abl@f8800000`, which
//! nothing uses once gen runs). It lies in a device GiB of gen's map, so
//! gen's accesses are uncached and need no cache maintenance, and the UFS
//! DMA already reached it under the bootloader (its system MMU, S2MPU, is
//! left as the bootloader set it).
//!
//! Reached through the debug bridge: `adb shell ufs init`, `ufs gpt LUN`,
//! `ufs read LUN LBA BLOCKS` (docs/hardware.md).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::zuma::{delay_us, wait_for};

// The GPIO bank that switches the device's VCC (pinctrl@10840000, gpp0:
// CON at +0, DAT at +4).
const GPP0: usize = 0x1084_0000;
const VCC_PIN: u32 = 1;
// The UFS pads' bank (pinctrl@13060000, gph5: CON +0, DAT +4, PUD +8, DRV
// +0xc, 4 bits per pin).
const GPH5: usize = 0x1306_0000;

// Register blocks (the vendor device tree's `ufs@13200000`).
const HCI: usize = 0x1320_0000; // UFSHCI standard registers
const VS: usize = 0x1320_1100; // Exynos vendor HCI registers
const UNIPRO: usize = 0x1328_0000;
const PHY: usize = 0x1320_4000; // M-PHY PMA

// UFSHCI registers.
const IS: usize = 0x20;
const HCS: usize = 0x30;
const HCE: usize = 0x34;
const UECPA: usize = 0x38;
const UTRLBA: usize = 0x50;
const UTRLBAU: usize = 0x54;
const UTRLDBR: usize = 0x58;
const UTRLCLR: usize = 0x5c;
const UTRLRSR: usize = 0x60;
const UTMRLBA: usize = 0x70;
const UTMRLBAU: usize = 0x74;
const UTMRLRSR: usize = 0x80;
const UICCMD: usize = 0x90;
const UCMDARG1: usize = 0x94;
const UCMDARG2: usize = 0x98;
const UCMDARG3: usize = 0x9c;

const IS_UCCS: u32 = 1 << 10;
const HCS_DP: u32 = 1 << 0;
const HCS_UTRLRDY: u32 = 1 << 1;
const HCS_UCRDY: u32 = 1 << 3;

const UIC_DME_GET: u32 = 0x01;
const UIC_DME_PEER_GET: u32 = 0x03;
const UIC_DME_SET: u32 = 0x02;
const UIC_LINK_STARTUP: u32 = 0x16;

// Exynos vendor HCI registers (offsets from VS).
const HCI_TXPRDT_ENTRY_SIZE: usize = 0x00;
const HCI_RXPRDT_ENTRY_SIZE: usize = 0x04;
const HCI_1US_TO_CNT_VAL: usize = 0x0c;
const HCI_UTRL_NEXUS_TYPE: usize = 0x40;
const HCI_UTMRL_NEXUS_TYPE: usize = 0x44;
const HCI_SW_RST: usize = 0x50;
const HCI_DATA_REORDER: usize = 0x60;
const HCI_GPIO_OUT: usize = 0x70; // bit 0: the device's reset line, 1 = released
const HCI_ERR_EN_DL_LAYER: usize = 0x7c;
const HCI_ERR_EN_N_LAYER: usize = 0x80;
const HCI_ERR_EN_T_LAYER: usize = 0x84;
const HCI_V2P1_CTRL: usize = 0x8c;
const HCI_CLKSTOP_CTRL: usize = 0xb0;
const HCI_MISC: usize = 0xb4;
const HCI_IOP_ACG_DISABLE: usize = 0x100;
const CLK_STOP_MASK: u32 = 0x1f;
const CLK_CTRL_EN_MASK: u32 = 0xe0;
const HCI_CORECLK_CTRL_EN: u32 = 1 << 4;

// UniPro vendor registers.
const COMP_CLK_PERIOD: usize = 0x44;

// UniPro attributes (MIB ids).
const PA_AVAILTXDATALANES: u32 = 0x1520;
const PA_AVAILRXDATALANES: u32 = 0x1540;
const PA_LOCAL_TX_LCC_ENABLE: u32 = 0x155e;
const PA_TXTRAILINGCLOCKS: u32 = 0x1564;
const PA_SAVECONFIGTIME: u32 = 0x15a4;
const PA_DBG_MODE: u32 = 0x9529;
const PA_GS101_DBG_OPTION_SUITE1: u32 = 0x956a;
const PA_GS101_DBG_OPTION_SUITE2: u32 = 0x956d;
const N_DEVICEID: u32 = 0x3000;
const N_DEVICEID_VALID: u32 = 0x3001;
const T_CONNECTIONSTATE: u32 = 0x4020;
const T_PEERDEVICEID: u32 = 0x4021;
const T_PEERCPORTID: u32 = 0x4022;
const T_TRAFFICCLASS: u32 = 0x4023;
const T_CPORTFLAGS: u32 = 0x4025;
const VND_TX_CLK_PRD: u32 = 0xaa;
const VND_TX_CLK_PRD_EN: u32 = 0xa9;
const VND_TX_LINERESET_PVALUE0: u32 = 0xad;
const VND_TX_LINERESET_PVALUE1: u32 = 0xac;
const VND_TX_LINERESET_PVALUE2: u32 = 0xab;
const VND_RX_CLK_PRD: u32 = 0x12;
const VND_RX_CLK_PRD_EN: u32 = 0x11;
const VND_RX_LINERESET_VALUE0: u32 = 0x1d;
const VND_RX_LINERESET_VALUE1: u32 = 0x1c;
const VND_RX_LINERESET_VALUE2: u32 = 0x1b;

/// The UniPro main clock the bootloader leaves running (mainline's
/// zuma.dtsi stub: 178 MHz).
const MCLK_HZ: u64 = 178_000_000;
const LANES: u32 = 2;

// PHY calibration before link startup (mainline `zumapro_pre_init`, which
// zuma runs too): (word offset, value, per lane). Per-lane registers repeat
// 0x200 words further for lane 1.
const PHY_PRE_INIT: &[(usize, u32, bool)] = &[
    (0x050, 0x08, false),
    (0x005, 0x19, false),
    (0x00b, 0x44, false),
    (0x00c, 0xc4, false),
    (0x00d, 0xc3, false),
    (0x00f, 0x88, false),
    (0x016, 0x1a, false),
    (0x019, 0x04, false),
    (0x054, 0x88, false),
    (0x067, 0x4c, false),
    (0x068, 0x4c, false),
    (0x201, 0x44, true),
    (0x202, 0x44, true),
    (0x203, 0x00, true),
    (0x204, 0x18, true),
    (0x205, 0xc0, true),
    (0x207, 0x1c, true),
    (0x2ec, 0x8c, true),
    (0x27c, 0xd0, true),
    (0x288, 0xfa, true),
    (0x289, 0x60, true),
    (0x234, 0x30, true),
    (0x239, 0x05, true),
    (0x23d, 0x05, true),
    (0x24d, 0x1a, true),
    (0x24e, 0x12, true),
    (0x24f, 0x5e, true),
    (0x259, 0x2a, true),
    (0x260, 0x54, true),
    (0x266, 0x54, true),
    (0x273, 0x00, true),
    (0x274, 0x00, true),
    (0x2ab, 0x00, true),
    (0x2ac, 0x02, true),
    (0x050, 0x0c, false),
    (0x050, 0x00, false),
];
const PHY_LANE_WORDS: usize = 0x200;
const PHY_CAL_DONE: usize = 0xc74; // bytes; lane stride 0x800

// Memory in the bootloader's reserved region (abl@f8800000, 32 MiB).
const UTRL: usize = 0xfa01_0000; // 32 descriptors of 32 bytes
const UTMRL: usize = 0xfa01_1000;
pub const UCD: usize = 0xfa00_0000; // command, response at 0x20, PRDT at 0x60
const UCD_RESPONSE: usize = 0x20;
const UCD_PRDT: usize = 0x60;
const PRDT_MAX: usize = 256; // entries of 4 KiB: 1 MiB per command
pub const BUFFER: usize = 0xfa10_0000;
pub const BUFFER_SIZE: usize = PRDT_MAX * 4096;
const _: () = assert!(UCD + UCD_PRDT + PRDT_MAX * 16 <= UTRL);
const _: () = assert!(BUFFER + BUFFER_SIZE <= 0xfa80_0000);
const SLOT: usize = 0;

pub const BLOCK: usize = 4096;

fn r(addr: usize) -> u32 {
    // SAFETY: UFS registers and the bootloader's region lie in a device GiB
    // of gen's map; aligned 32-bit accesses.
    unsafe { (addr as *const u32).read_volatile() }
}

fn w(addr: usize, value: u32) {
    // SAFETY: as `r`.
    unsafe { (addr as *mut u32).write_volatile(value) }
}

fn rmw(addr: usize, clear: u32, set: u32) {
    w(addr, (r(addr) & !clear) | set);
}

static mut READY: bool = false;

/// The storage can no longer reach memory (`zuma_s2mpu`).
pub fn shut_out() {
    // SAFETY: one core.
    unsafe { *(&raw mut READY) = false };
}

pub fn ready() -> bool {
    // SAFETY: one core.
    unsafe { *(&raw const READY) }
}

/// A UIC command; returns UCMDARG3 (the value for DME_GET).
fn uic(cmd: u32, arg1: u32, arg3: u32) -> Result<u32, String> {
    if !wait_for(100_000, || r(HCI + HCS) & HCS_UCRDY != 0) {
        return Err(format!("UIC not ready (HCS {:#x})", r(HCI + HCS)));
    }
    w(HCI + IS, IS_UCCS);
    w(HCI + UCMDARG1, arg1);
    w(HCI + UCMDARG2, 0);
    w(HCI + UCMDARG3, arg3);
    w(HCI + UICCMD, cmd);
    if !wait_for(500_000, || r(HCI + IS) & IS_UCCS != 0) {
        return Err(format!("UIC command {cmd:#x} ({arg1:#x}) did not complete"));
    }
    w(HCI + IS, IS_UCCS);
    let result = r(HCI + UCMDARG2) & 0xff;
    if result != 0 {
        return Err(format!("UIC command {cmd:#x} ({arg1:#x}) failed: result {result}"));
    }
    Ok(r(HCI + UCMDARG3))
}

fn mib(attr: u32, sel: u32) -> u32 {
    (attr << 16) | sel
}

fn dme_set(attr: u32, value: u32) -> Result<(), String> {
    uic(UIC_DME_SET, mib(attr, 0), value).map(|_| ())
}

fn dme_set_sel(attr: u32, sel: u32, value: u32) -> Result<(), String> {
    uic(UIC_DME_SET, mib(attr, sel), value).map(|_| ())
}

fn dme_get(attr: u32) -> Result<u32, String> {
    uic(UIC_DME_GET, mib(attr, 0), 0)
}

fn dme_peer_get(attr: u32) -> Result<u32, String> {
    uic(UIC_DME_PEER_GET, mib(attr, 0), 0)
}

/// The link's speed after start-up.
#[derive(Clone, Copy, PartialEq)]
pub enum Speed {
    /// HS-G4 rate B, which the phone reaches.
    Auto,
    /// HS-Gn rate B. Needs the device's reference clock (the gph5-0 pad).
    Hs(u32),
    /// PWM-Gn (G4 fails on the phone: status 4, a capability error).
    Pwm(u32),
}

impl Speed {
    /// `auto`, `hsN` or `pwmN` (N 1-4), as the debug bridge's `ufs init`
    /// and the boot argument `gen.ufs_speed` take it; Auto if absent.
    pub fn from_arg(arg: Option<&str>) -> Speed {
        let gear = |p: &str| arg?.strip_prefix(p)?.parse::<u32>().ok().filter(|g| (1..=4).contains(g));
        match (gear("hs"), gear("pwm")) {
            (Some(g), _) => Speed::Hs(g),
            (_, Some(g)) => Speed::Pwm(g),
            _ => Speed::Auto,
        }
    }
}

/// The log of the last `init`, for `ufs status`.
static mut LAST_LOG: Vec<String> = Vec::new();

pub fn last_log() -> Vec<String> {
    // SAFETY: one core.
    unsafe { (*(&raw const LAST_LOG)).clone() }
}

/// Bring the controller, link and device up. Returns what it did, one line
/// per step. A failed speed change leaves the link unusable, so after one
/// gen starts over and stays in PWM-G1.
pub fn init(speed: Speed) -> Result<Vec<String>, (Vec<String>, String)> {
    let mut log = Vec::new();
    let result = init_at(speed, &mut log);
    // SAFETY: one core.
    unsafe { *(&raw mut LAST_LOG) = log.clone() };
    match result {
        Ok(()) => Ok(log),
        Err(e) => Err((log, e)),
    }
}

fn init_at(speed: Speed, log: &mut Vec<String>) -> Result<(), String> {
    if crate::zuma_s2mpu::confined() {
        return Err(String::from("the Wi-Fi chip's confinement shuts the storage out of memory until a restart"));
    }
    init_steps(log)?;
    capabilities(log);
    let change = match speed {
        Speed::Pwm(1) => None,
        Speed::Auto => Some((FAST_MODE, 4, String::from("HS-G4 rate B"))),
        Speed::Hs(g) => Some((FAST_MODE, g, format!("HS-G{g} rate B"))),
        Speed::Pwm(g) => Some((SLOW_MODE, g, format!("PWM-G{g}"))),
    };
    if let Some((mode, gear, name)) = change {
        match power_mode(mode, gear) {
            Ok(()) => {
                log.push(format!("link in {name}, {LANES} lanes"));
                return ready_now(log);
            }
            Err(e) => {
                let now = dme_get(PA_PWRMODE).map(|m| format!("{m:#x}")).unwrap_or_else(|e| e);
                log.push(format!("{name}: {e}; PA_PWRMODE now {now}"));
                log.push(String::from("starting over"));
                init_steps(log)?;
            }
        }
    }
    log.push(String::from("link in PWM-G1"));
    ready_now(log)
}

/// Wait until LUN 0 is ready (a device just reset may say NOT READY for a
/// while), then mark UFS usable.
fn ready_now(log: &mut Vec<String>) -> Result<(), String> {
    // SAFETY: one core.
    unsafe { *(&raw mut READY) = true };
    match scsi(0, &[0; 6], 0) {
        Ok(()) => {
            log.push(String::from("LUN 0 ready"));
            Ok(())
        }
        Err(e) => {
            // SAFETY: one core.
            unsafe { *(&raw mut READY) = false };
            Err(e)
        }
    }
}

/// Log the gears both ends of the link support.
fn capabilities(log: &mut Vec<String>) {
    const PA_MAXRXPWMGEAR: u32 = 0x1586;
    const PA_MAXRXHSGEAR: u32 = 0x1587;
    let show = |r: Result<u32, String>| r.map(|v| format!("{v}")).unwrap_or_else(|e| e);
    log.push(format!(
        "gears: host rx PWM {} HS {}; device rx PWM {} HS {}",
        show(dme_get(PA_MAXRXPWMGEAR)),
        show(dme_get(PA_MAXRXHSGEAR)),
        show(dme_peer_get(PA_MAXRXPWMGEAR)),
        show(dme_peer_get(PA_MAXRXHSGEAR)),
    ));
}

fn init_steps(log: &mut Vec<String>) -> Result<(), String> {
    // SAFETY: one core.
    unsafe { *(&raw mut READY) = false };
    log.push(format!(
        "before: HCE {:#x} HCS {:#x} IS {:#x} GPIO_OUT {:#x} UTRLBA {:#x}",
        r(HCI + HCE),
        r(HCI + HCS),
        r(HCI + IS),
        r(VS + HCI_GPIO_OUT),
        r(HCI + UTRLBA)
    ));

    // The pads: the device's reference clock (gph5-0) and reset (gph5-1)
    // in function 2, no pulls, the clock at 7.5 mA (mainline's zuma
    // `ufs_refclk_out`, `ufs_rst_n`). PWM needs no reference clock, HS
    // does: if the bootloader left the clock pad an input, only PWM works.
    log.push(format!("pads gph5: CON {:#x} PUD {:#x} DRV {:#x}", r(GPH5), r(GPH5 + 8), r(GPH5 + 0xc)));
    rmw(GPH5, 0xff, 0x22);
    rmw(GPH5 + 8, 0xff, 0);
    rmw(GPH5 + 0xc, 0xf, 2);

    // The device's power (VCC): a fixed regulator switched by GPIO gpp0-1,
    // which the bootloader turns off before it hands over (mainline's
    // zuma-husky.dts `ufs_0_fixed_vcc_reg`). Output, high; then let it rise.
    // If gen started the device before, it is powered off first, with its
    // reset line held: a device started again without a power cycle
    // answers LOGICAL UNIT NOT SUPPORTED for LUN 0.
    let vcc_was = r(GPP0 + 4) >> VCC_PIN & 1;
    rmw(GPP0, 0xf << (4 * VCC_PIN), 1 << (4 * VCC_PIN));
    if vcc_was == 1 {
        w(VS + HCI_GPIO_OUT, 0);
        rmw(GPP0 + 4, 1 << VCC_PIN, 0);
        delay_us(100_000);
    }
    rmw(GPP0 + 4, 1 << VCC_PIN, 1 << VCC_PIN);
    delay_us(20_000);
    log.push(format!("VCC (gpp0-1) was {vcc_was}, {}now on", if vcc_was == 1 { "switched off for 100 ms, " } else { "" }));

    // zuma_ufs_drv_init: no idle clock gating of the IOP.
    rmw(VS + HCI_IOP_ACG_DISABLE, 1, 0);

    // ufshcd_hba_stop.
    w(HCI + HCE, 0);
    if !wait_for(10_000, || r(HCI + HCE) & 1 == 0) {
        return Err(String::from("HCE did not clear"));
    }
    // exynos_ufs_hce_enable_notify, before: host reset, device reset pulse.
    let misc = r(VS + HCI_MISC);
    rmw(VS + HCI_MISC, HCI_CORECLK_CTRL_EN, 0);
    w(VS + HCI_SW_RST, 0b11);
    let reset = wait_for(1_000, || r(VS + HCI_SW_RST) & 0b11 == 0);
    w(VS + HCI_MISC, misc);
    if !reset {
        return Err(String::from("host software reset did not finish"));
    }
    w(VS + HCI_GPIO_OUT, 0);
    delay_us(5);
    w(VS + HCI_GPIO_OUT, 1);
    // ufshcd_hba_start, then wait for HCE.
    w(HCI + HCE, 1);
    delay_us(1_000);
    if !wait_for(50_000, || r(HCI + HCE) & 1 == 1) {
        return Err(String::from("HCE did not set"));
    }
    // After: automatic control of the core clock.
    rmw(VS + HCI_MISC, 0, HCI_CORECLK_CTRL_EN);
    log.push(format!("controller reset: HCS {:#x}", r(HCI + HCS)));

    // exynos_ufs_pre_link.
    const DFES_ERR_EN: u32 = 1 << 31;
    w(VS + HCI_ERR_EN_DL_LAYER, DFES_ERR_EN | 0x20 | 0x2000);
    w(VS + HCI_ERR_EN_N_LAYER, DFES_ERR_EN | 0x7);
    w(VS + HCI_ERR_EN_T_LAYER, DFES_ERR_EN | 0x1 | 0x2 | 0x4 | 0x10);
    rmw(VS + HCI_CLKSTOP_CTRL, CLK_STOP_MASK, 0);
    rmw(VS + HCI_MISC, CLK_CTRL_EN_MASK, 0);
    // exynos_ufs_config_unipro with gs101_uic_attr.
    dme_set(PA_TXTRAILINGCLOCKS, 0xff)?;
    dme_set(PA_GS101_DBG_OPTION_SUITE1, 0x9091_3c1c)?;
    dme_set(PA_GS101_DBG_OPTION_SUITE2, 0xe01c_115f)?;
    // zumapro_ufs_pre_link.
    let (rx, tx) = (dme_get(PA_AVAILRXDATALANES)?, dme_get(PA_AVAILTXDATALANES)?);
    log.push(format!("lanes available: rx {rx} tx {tx}"));
    if rx != LANES || tx != LANES {
        return Err(format!("expected {LANES} lanes each way"));
    }
    let period = (1_000_000_000 / MCLK_HZ + u64::from(1_000_000_000 % MCLK_HZ > MCLK_HZ / 2)) as u32;
    let rx_reset = (1_000 * MCLK_HZ / 1_000_000) as u32; // RX_LINE_RESET_TIME 1000
    let tx_reset = (3_200 * MCLK_HZ / 1_000_000) as u32; // TX_LINE_RESET_TIME 3200
    w(UNIPRO + COMP_CLK_PERIOD, (16_000_000_000 / MCLK_HZ) as u32);
    dme_set(0x200, 0x40)?;
    dme_set(0x202, 0x22)?;
    for lane in 0..LANES {
        dme_set_sel(VND_RX_CLK_PRD, lane, period)?;
        dme_set_sel(VND_RX_CLK_PRD_EN, lane, 0)?;
        dme_set_sel(VND_RX_LINERESET_VALUE2, lane, (rx_reset >> 16) & 0xff)?;
        dme_set_sel(VND_RX_LINERESET_VALUE1, lane, (rx_reset >> 8) & 0xff)?;
        dme_set_sel(VND_RX_LINERESET_VALUE0, lane, rx_reset & 0xff)?;
        dme_set_sel(0x2f, lane, 0x79)?;
        dme_set_sel(0x84, lane, 0x1)?;
        dme_set_sel(0x25, lane, 0xf6)?;
    }
    for lane in 0..LANES {
        dme_set_sel(VND_TX_CLK_PRD, lane, period)?;
        dme_set_sel(VND_TX_CLK_PRD_EN, lane, 0x02)?;
        dme_set_sel(VND_TX_LINERESET_PVALUE2, lane, (tx_reset >> 16) & 0xff)?;
        dme_set_sel(VND_TX_LINERESET_PVALUE1, lane, (tx_reset >> 8) & 0xff)?;
        dme_set_sel(VND_TX_LINERESET_PVALUE0, lane, tx_reset & 0xff)?;
        dme_set_sel(0x04, lane, 1)?;
        dme_set_sel(0x7f, lane, 0)?;
    }
    dme_set(0x200, 0x0)?;
    dme_set(PA_LOCAL_TX_LCC_ENABLE, 0)?;
    dme_set(N_DEVICEID, 0)?;
    dme_set(N_DEVICEID_VALID, 1)?;
    dme_set(T_PEERDEVICEID, 1)?;
    dme_set(T_CONNECTIONSTATE, 1)?;
    // The PHY: calibration before link startup (its isolation is already
    // off: the bootloader used it).
    for &(off, value, per_lane) in PHY_PRE_INIT {
        w(PHY + off * 4, value);
        if per_lane {
            w(PHY + (off + PHY_LANE_WORDS) * 4, value);
        }
    }
    for lane in 0..LANES as usize {
        let at = PHY + PHY_CAL_DONE + lane * 0x800;
        if !wait_for(4_000, || r(at) & 1 != 0) {
            return Err(format!("PHY lane {lane} calibration did not finish ({:#x})", r(at)));
        }
    }
    log.push(String::from("UniPro and PHY set up"));

    // Link startup, retried as Linux does.
    let mut started = false;
    for attempt in 1..=4 {
        match uic(UIC_LINK_STARTUP, 0, 0) {
            Ok(_) if r(HCI + HCS) & HCS_DP != 0 => {
                log.push(format!("link up (attempt {attempt}): HCS {:#x}", r(HCI + HCS)));
                started = true;
                break;
            }
            Ok(_) => log.push(format!("link startup {attempt}: no device (HCS {:#x})", r(HCI + HCS))),
            Err(e) => log.push(format!("link startup {attempt}: {e}")),
        }
        delay_us(1_000);
    }
    if !started {
        return Err(format!("link startup failed; UIC errors PA {:#x}", r(HCI + UECPA)));
    }

    // exynos_ufs_post_link.
    dme_set(T_CONNECTIONSTATE, 0)?;
    dme_set(N_DEVICEID, 0)?;
    dme_set(N_DEVICEID_VALID, 1)?;
    dme_set(T_PEERDEVICEID, 1)?;
    dme_set(T_PEERCPORTID, 0)?;
    dme_set(T_CPORTFLAGS, 0b110)?;
    dme_set(T_TRAFFICCLASS, 0)?;
    dme_set(T_CONNECTIONSTATE, 1)?;
    // exynos_ufs_fit_aggr_timeout: tick from the UniPro clock, 178 per µs
    // (the bootloader's value too).
    rmw(VS + HCI_V2P1_CTRL, 0, 1 << 16);
    w(VS + HCI_1US_TO_CNT_VAL, (MCLK_HZ / 1_000_000) as u32);
    w(VS + HCI_DATA_REORDER, 0xa);
    w(VS + HCI_TXPRDT_ENTRY_SIZE, 12);
    w(VS + HCI_RXPRDT_ENTRY_SIZE, 12);
    w(VS + HCI_UTRL_NEXUS_TYPE, u32::MAX);
    w(VS + HCI_UTMRL_NEXUS_TYPE, 0xf);
    // zumapro_ufs_post_link: round the PA adaptation lengths.
    for off in [0x3348, 0x334c] {
        let v = r(UNIPRO + off);
        if v & 0x80 != 0 {
            if v & 0x7f < 2 {
                w(UNIPRO + off, 0x82);
            }
        } else {
            w(UNIPRO + off, v | 3);
        }
    }
    // gs101_ufs_post_link (the AXI burst length stays as the bootloader set it).
    dme_set(PA_DBG_MODE, 1)?;
    dme_set(PA_SAVECONFIGTIME, 0x3e8)?;
    dme_set(PA_DBG_MODE, 0)?;

    // ufshcd_make_hba_operational.
    for i in (0..32 * 32).step_by(4) {
        w(UTRL + i, 0);
    }
    for i in (0..4 * 80).step_by(4) {
        w(UTMRL + i, 0);
    }
    w(HCI + UTRLBA, UTRL as u32);
    w(HCI + UTRLBAU, 0);
    w(HCI + UTMRLBA, UTMRL as u32);
    w(HCI + UTMRLBAU, 0);
    if r(HCI + HCS) & HCS_UTRLRDY == 0 {
        return Err(format!("request lists not ready (HCS {:#x})", r(HCI + HCS)));
    }
    w(HCI + UTRLRSR, 1);
    w(HCI + UTMRLRSR, 1);
    log.push(String::from("controller running"));

    // The device: NOP, then fDeviceInit until it clears.
    let mut nop_ok = false;
    for _ in 0..10 {
        if let Ok(resp) = transfer(Upiu::Nop) {
            if resp[0] == 0x20 {
                nop_ok = true;
                break;
            }
        }
        delay_us(10_000);
    }
    if !nop_ok {
        return Err(String::from("no NOP IN from the device"));
    }
    log.push(String::from("device answers NOP"));
    query_flag(0x06, 0x01)?; // SET FLAG fDeviceInit
    let mut done = false;
    for _ in 0..1500 {
        if query_flag(0x05, 0x01)? == 0 {
            done = true;
            break;
        }
        delay_us(1_000);
    }
    if !done {
        return Err(String::from("fDeviceInit did not clear"));
    }
    log.push(String::from("device initialized"));

    Ok(())
}

const PA_PWRMODE: u32 = 0x1571;
const FAST_MODE: u32 = 1;
const SLOW_MODE: u32 = 2;

/// ufshcd_change_power_mode with the Exynos zuma hooks
/// (zumapro_ufs_pre_pwr_change, exynos_ufs_pre_pwr_mode).
/// `mode` is FAST_MODE (HS, rate B) or SLOW_MODE (PWM), on both lanes.
fn power_mode(mode: u32, gear: u32) -> Result<(), String> {
    const PA_TXHSADAPTTYPE: u32 = 0x15d4;
    const PA_PWRMODEUSERDATA0: u32 = 0x15b0;
    const PA_ACTIVETXDATALANES: u32 = 0x1560;
    const PA_TXGEAR: u32 = 0x1568;
    const PA_TXTERMINATION: u32 = 0x1569;
    const PA_HSSERIES: u32 = 0x156a;
    const PA_ACTIVERXDATALANES: u32 = 0x1580;
    const PA_RXGEAR: u32 = 0x1583;
    const PA_RXTERMINATION: u32 = 0x1584;
    const DL_FC0PROTTIMEOUTVAL: u32 = 0x2041;
    const IS_UPMS: u32 = 1 << 4;
    const RATE_B: u32 = 2;
    let hs = mode == FAST_MODE;
    // Before: zumapro/gs101 pre_pwr_change, then the DL timeouts.
    if hs {
        dme_set(PA_TXHSADAPTTYPE, 1)?;
    }
    for (i, v) in [12000, 32000, 16000].into_iter().enumerate() {
        dme_set(PA_PWRMODEUSERDATA0 + i as u32, v)?;
    }
    for (off, v) in [(0x7888, 8064), (0x788c, 28224), (0x7890, 20160), (0x78b8, 12000), (0x78bc, 32000), (0x78c0, 16000)] {
        w(UNIPRO + off, v);
    }
    for (i, v) in [8064, 28224, 20160].into_iter().enumerate() {
        dme_set(DL_FC0PROTTIMEOUTVAL + i as u32, v)?;
    }
    dme_set(PA_RXGEAR, gear)?;
    dme_set(PA_ACTIVERXDATALANES, LANES)?;
    dme_set(PA_RXTERMINATION, hs as u32)?;
    dme_set(PA_TXGEAR, gear)?;
    dme_set(PA_ACTIVETXDATALANES, LANES)?;
    dme_set(PA_TXTERMINATION, hs as u32)?;
    if hs {
        dme_set(PA_HSSERIES, RATE_B)?;
    }
    w(HCI + IS, IS_UPMS);
    dme_set(PA_PWRMODE, (mode << 4) | mode)?;
    if !wait_for(1_000_000, || r(HCI + IS) & IS_UPMS != 0) {
        return Err(format!("no power mode change status (HCS {:#x})", r(HCI + HCS)));
    }
    w(HCI + IS, IS_UPMS);
    let status = (r(HCI + HCS) >> 8) & 7;
    if status != 1 {
        return Err(format!("power mode change status {status} (HCS {:#x}, PA errors {:#x})", r(HCI + HCS), r(HCI + UECPA)));
    }
    Ok(())
}

enum Upiu<'a> {
    Nop,
    /// opcode, IDN (flag queries).
    QueryFlag(u8, u8),
    /// LUN, CDB, data bytes, and whether they go to the device (a write).
    Scsi(u8, &'a [u8], usize, bool),
}

static mut TAG: u8 = 0;

/// Send one request through slot `SLOT` and wait for it. Returns the
/// response UPIU (64 bytes).
/// Requests sent and counter ticks spent in them, for `guest stats`.
pub static mut COMMANDS: (u64, u64) = (0, 0);

fn transfer(req: Upiu) -> Result<[u8; 64], String> {
    let start = crate::zuma::counter();
    let result = transfer_now(req);
    // SAFETY: one core.
    unsafe {
        let c = &mut *(&raw mut COMMANDS);
        c.0 += 1;
        c.1 += crate::zuma::counter() - start;
    }
    result
}

fn transfer_now(req: Upiu) -> Result<[u8; 64], String> {
    let tag = {
        // SAFETY: one core.
        let t = unsafe { &mut *(&raw mut TAG) };
        *t = t.wrapping_add(1);
        *t
    };
    let mut cmd = [0u8; 32];
    let (direction, data) = match req {
        Upiu::Nop => {
            cmd[0] = 0x00;
            (0u32, 0usize)
        }
        Upiu::QueryFlag(opcode, idn) => {
            cmd[0] = 0x16;
            // Query function: standard read (0x01) or write (0x81).
            cmd[5] = if opcode == 0x05 { 0x01 } else { 0x81 };
            cmd[12] = opcode;
            cmd[13] = idn;
            (0, 0)
        }
        Upiu::Scsi(lun, cdb, len, out) => {
            cmd[0] = 0x01;
            // Flags: R (0x40) device to host, W (0x20) host to device;
            // UTRD data direction 2 and 1.
            cmd[1] = match (len > 0, out) {
                (false, _) => 0,
                (true, false) => 0x40,
                (true, true) => 0x20,
            };
            cmd[2] = lun;
            cmd[12..16].copy_from_slice(&(len as u32).to_be_bytes());
            cmd[16..16 + cdb.len()].copy_from_slice(cdb);
            (if len == 0 { 0 } else if out { 1 } else { 2 }, len)
        }
    };
    cmd[3] = tag;
    if data > BUFFER_SIZE || data % 4 != 0 {
        return Err(format!("{data} bytes: at most {BUFFER_SIZE}, a multiple of 4"));
    }
    for i in (0..UCD_PRDT).step_by(4) {
        w(UCD + i, 0);
    }
    for (i, chunk) in cmd.chunks(4).enumerate() {
        w(UCD + 4 * i, u32::from_le_bytes(chunk.try_into().unwrap()));
    }
    let entries = data.div_ceil(4096);
    for e in 0..entries {
        let at = UCD + UCD_PRDT + 16 * e;
        let len = (data - e * 4096).min(4096);
        w(at, (BUFFER + e * 4096) as u32);
        w(at + 4, 0);
        w(at + 8, 0);
        w(at + 12, len as u32 - 1);
    }
    // Only SCSI commands are "nexus" requests on Exynos.
    let scsi = matches!(req, Upiu::Scsi(..));
    rmw(VS + HCI_UTRL_NEXUS_TYPE, 1 << SLOT, if scsi { 1 << SLOT } else { 0 });
    let d = UTRL + 32 * SLOT;
    w(d, (1 << 28) | (direction << 25) | (1 << 24));
    w(d + 4, 0);
    w(d + 8, 0xf); // OCS: invalid until the controller writes it
    w(d + 12, 0);
    w(d + 16, UCD as u32);
    w(d + 20, 0);
    w(d + 24, ((UCD_RESPONSE as u32 / 4) << 16) | 0x10);
    w(d + 28, ((UCD_PRDT as u32 / 4) << 16) | entries as u32);
    w(HCI + IS, 1); // UTRCS
    w(HCI + UTRLDBR, 1 << SLOT);
    if !wait_for(2_000_000, || r(HCI + UTRLDBR) & (1 << SLOT) == 0) {
        w(HCI + UTRLCLR, !(1u32 << SLOT));
        return Err(format!("request did not complete (IS {:#x}, HCS {:#x})", r(HCI + IS), r(HCI + HCS)));
    }
    w(HCI + IS, 1);
    let ocs = r(d + 8) & 0xff;
    let mut resp = [0u8; 64];
    for i in 0..16 {
        resp[4 * i..4 * i + 4].copy_from_slice(&r(UCD + UCD_RESPONSE + 4 * i).to_le_bytes());
    }
    if ocs != 0 {
        return Err(format!("OCS {ocs:#x}, response {:02x?}", &resp[..8]));
    }
    Ok(resp)
}

/// A flag query; returns the flag's value (for reads).
fn query_flag(opcode: u8, idn: u8) -> Result<u8, String> {
    let resp = transfer(Upiu::QueryFlag(opcode, idn))?;
    if resp[0] != 0x36 || resp[6] != 0 {
        return Err(format!("query {opcode:#x}/{idn:#x}: response {:02x?}", &resp[..8]));
    }
    // Flag value: last byte of the transaction-specific fields.
    Ok(resp[12 + 15])
}

fn scsi(lun: u8, cdb: &[u8], len: usize) -> Result<(), String> {
    scsi_dir(lun, cdb, len, false)
}

fn scsi_dir(lun: u8, cdb: &[u8], len: usize, out: bool) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..40 {
        let resp = transfer(Upiu::Scsi(lun, cdb, len, out))?;
        let (response, status) = (resp[6], resp[7]);
        if response == 0 && status == 0 {
            return Ok(());
        }
        // CHECK CONDITION: sense data after the 32-byte header (length,
        // then fixed-format sense). A unit attention right after reset is
        // expected once; NOT READY while the device starts: wait and retry.
        let key = resp[32 + 2 + 2] & 0xf;
        last = format!("LUN {lun}: response {response:#x} status {status:#x} sense key {key:#x} ASC {:#x}/{:#x}", resp[32 + 2 + 12], resp[32 + 2 + 13]);
        match (status, key) {
            (2, 6) => {}
            (2, 2) => delay_us(100_000),
            _ => break,
        }
    }
    Err(last)
}

/// Read `blocks` 4 KiB blocks of `lun` from `lba` into `BUFFER` (read it
/// back with `copy_out`: the buffer is device memory to gen).
pub fn read(lun: u8, lba: u32, blocks: u16) -> Result<(), String> {
    if !ready() {
        return Err(String::from("UFS not initialized: run `ufs init`"));
    }
    let len = blocks as usize * BLOCK;
    if len > BUFFER_SIZE {
        return Err(format!("at most {} blocks at once", BUFFER_SIZE / BLOCK));
    }
    let lba = lba.to_be_bytes();
    let n = blocks.to_be_bytes();
    let cdb = [0x28, 0, lba[0], lba[1], lba[2], lba[3], 0, n[0], n[1], 0];
    scsi(lun, &cdb, len)
}

/// Copy `len` bytes from the buffer, through a cached view of it
/// (`mmu::with_cached_view`; reading device memory directly costs about
/// 1 ms per 8 KiB).
pub fn copy_out(len: usize) -> Vec<u8> {
    let len = len.min(BUFFER_SIZE);
    crate::mmu::with_cached_view(BUFFER as u64, len, |p| {
        // SAFETY: the view maps `len` bytes of the buffer.
        unsafe { core::slice::from_raw_parts(p, len) }.to_vec()
    })
}

/// Copy `data` into the buffer with aligned word writes.
fn copy_in(data: &[u8]) {
    for (i, word) in data.chunks(4).enumerate() {
        let mut b = [0u8; 4];
        b[..word.len()].copy_from_slice(word);
        w(BUFFER + 4 * i, u32::from_le_bytes(b));
    }
}

/// Write `blocks` 4 KiB blocks from the buffer to `lun` at `lba` (WRITE
/// (10)). Only `Partition::write` calls this, inside a partition named in
/// `WRITABLE`.
fn write_blocks(lun: u8, lba: u32, blocks: u16) -> Result<(), String> {
    if !ready() {
        return Err(String::from("UFS not initialized"));
    }
    let len = blocks as usize * BLOCK;
    if len > BUFFER_SIZE {
        return Err(format!("at most {} blocks at once", BUFFER_SIZE / BLOCK));
    }
    let lba = lba.to_be_bytes();
    let n = blocks.to_be_bytes();
    let cdb = [0x2a, 0, lba[0], lba[1], lba[2], lba[3], 0, n[0], n[1], 0];
    scsi_dir(lun, &cdb, len, true)
}

/// TEST UNIT READY, then READ CAPACITY (10): (last LBA, block size).
pub fn capacity(lun: u8) -> Result<(u32, u32), String> {
    if !ready() {
        return Err(String::from("UFS not initialized: run `ufs init`"));
    }
    scsi(lun, &[0; 6], 0)?;
    scsi(lun, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8)?;
    let b = copy_out(8);
    Ok((u32::from_be_bytes(b[0..4].try_into().unwrap()), u32::from_be_bytes(b[4..8].try_into().unwrap())))
}

/// A partition in a LUN's GPT.
pub struct Entry {
    pub name: String,
    /// First and last 4 KiB block, inclusive.
    pub first: u64,
    pub last: u64,
}

/// The partitions in the GPT of `lun`.
pub fn partitions(lun: u8) -> Result<Vec<Entry>, String> {
    read(lun, 1, 1)?;
    let h = copy_out(BLOCK);
    if &h[..8] != b"EFI PART" {
        return Err(format!("LUN {lun}: no GPT header at LBA 1 ({:02x?})", &h[..8]));
    }
    let entries_lba = u64::from_le_bytes(h[72..80].try_into().unwrap()) as u32;
    let count = u32::from_le_bytes(h[80..84].try_into().unwrap()) as usize;
    let size = u32::from_le_bytes(h[84..88].try_into().unwrap()) as usize;
    if size < 128 || size > BLOCK {
        return Err(format!("LUN {lun}: odd GPT entry size {size}"));
    }
    let bytes = (count * size).min(BUFFER_SIZE);
    read(lun, entries_lba, bytes.div_ceil(BLOCK) as u16)?;
    let table = copy_out(bytes);
    let mut out = Vec::new();
    for e in table.chunks(size) {
        if e[..16].iter().all(|&b| b == 0) {
            continue;
        }
        let first = u64::from_le_bytes(e[32..40].try_into().unwrap());
        let last = u64::from_le_bytes(e[40..48].try_into().unwrap());
        let name: String = e[56..128]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .map(|c| char::from_u32(c as u32).unwrap_or('?'))
            .collect();
        out.push(Entry { name, first, last });
    }
    Ok(out)
}

/// The GPT of `lun`: one line per partition (name, first and last LBA).
pub fn gpt(lun: u8) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    if let Ok((last, size)) = capacity(lun) {
        out.push(format!("LUN {lun}: {} blocks of {size} bytes", last as u64 + 1));
    }
    for e in partitions(lun)? {
        out.push(format!("{}: LBA {}..={} ({} MiB)", e.name, e.first, e.last, (e.last + 1 - e.first) * BLOCK as u64 / (1024 * 1024)));
    }
    Ok(out)
}

/// The partitions gen may write: the one the user agreed to give the
/// Android guest (it holds the guest's whole disk, written there with
/// `fastboot flash userdata`). Every other partition is read-only.
const WRITABLE: &[&str] = &["userdata"];

/// One partition of LUN 0 as a guest's disk. Read-only unless its name is
/// in `WRITABLE`; a read-only one is used under an `overlay::Overlay`.
pub struct Partition {
    lun: u8,
    first: u64,
    blocks: u64,
    pub writable: bool,
}

impl Partition {
    /// The partition called `name` in LUN 0 (where Android's partitions
    /// are); initializes UFS first if needed.
    pub fn find(name: &str) -> Result<Partition, String> {
        if !ready() {
            init(Speed::from_arg(crate::guest::args().get("ufs_speed"))).map_err(|(_, e)| e)?;
        }
        let e = partitions(0)?
            .into_iter()
            .find(|e| e.name == name)
            .ok_or_else(|| format!("no partition {name} in LUN 0"))?;
        let writable = WRITABLE.contains(&name);
        Ok(Partition { lun: 0, first: e.first, blocks: e.last + 1 - e.first, writable })
    }
}

impl crate::overlay::Storage for Partition {
    fn sectors(&self) -> u64 {
        self.blocks * (BLOCK / crate::overlay::SECTOR) as u64
    }

    fn read(&mut self, sector: u64, count: usize) -> Result<Vec<u8>, &'static str> {
        const PER_BLOCK: u64 = (BLOCK / crate::overlay::SECTOR) as u64;
        let end = sector + count as u64;
        if end > self.sectors() {
            return Err("past the end of the partition");
        }
        // Whole 4 KiB blocks around the sectors, at most a buffer at a time.
        let (first, last) = (sector / PER_BLOCK, end.div_ceil(PER_BLOCK));
        let mut bytes = Vec::with_capacity(((last - first) as usize) * BLOCK);
        let mut b = first;
        while b < last {
            let n = (last - b).min((BUFFER_SIZE / BLOCK) as u64);
            let lba = u32::try_from(self.first + b).map_err(|_| "LBA out of range")?;
            if let Err(e) = read(self.lun, lba, n as u16) {
                crate::println!("ufs: read LBA {lba} x{n}: {e}");
                return Err("UFS read failed");
            }
            bytes.extend_from_slice(&copy_out(n as usize * BLOCK));
            b += n;
        }
        let skip = ((sector - first * PER_BLOCK) as usize) * crate::overlay::SECTOR;
        bytes.drain(..skip);
        bytes.truncate(count * crate::overlay::SECTOR);
        Ok(bytes)
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), &'static str> {
        const SECTOR: usize = crate::overlay::SECTOR;
        const PER_BLOCK: u64 = (BLOCK / SECTOR) as u64;
        if !self.writable {
            return Err("gen does not write this partition");
        }
        if data.len() % SECTOR != 0 {
            return Err("not whole sectors");
        }
        let end = sector + (data.len() / SECTOR) as u64;
        if end > self.sectors() {
            return Err("past the end of the partition");
        }
        // Whole 4 KiB blocks, a buffer at a time; a block the write only
        // partly covers is read first.
        let (first, last) = (sector / PER_BLOCK, end.div_ceil(PER_BLOCK));
        let mut b = first;
        while b < last {
            let n = (last - b).min((BUFFER_SIZE / BLOCK) as u64);
            // The sectors of this run, and where they are in `data`.
            let (from, to) = (sector.max(b * PER_BLOCK), end.min((b + n) * PER_BLOCK));
            let whole = from == b * PER_BLOCK && to == (b + n) * PER_BLOCK;
            let lba = self.first + b;
            // The partition's own bounds, checked again where it matters.
            if b + n > self.blocks || lba + n > u32::MAX as u64 {
                return Err("LBA out of range");
            }
            let mut bytes = if whole {
                alloc::vec![0u8; n as usize * BLOCK]
            } else {
                read(self.lun, lba as u32, n as u16).map_err(|_| "UFS read failed")?;
                copy_out(n as usize * BLOCK)
            };
            let at = ((from - b * PER_BLOCK) as usize) * SECTOR;
            let src = ((from - sector) as usize) * SECTOR;
            let len = ((to - from) as usize) * SECTOR;
            bytes[at..at + len].copy_from_slice(&data[src..src + len]);
            copy_in(&bytes);
            if let Err(e) = write_blocks(self.lun, lba as u32, n as u16) {
                crate::println!("ufs: write LBA {lba} x{n}: {e}");
                return Err("UFS write failed");
            }
            b += n;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), &'static str> {
        if !self.writable {
            return Ok(());
        }
        // SYNCHRONIZE CACHE (10), the whole LUN.
        scsi(self.lun, &[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0], 0).map_err(|e| {
            crate::println!("ufs: synchronize cache: {e}");
            "UFS flush failed"
        })
    }
}
