//! Google Tensor G3 ("zuma", Pixel 8) peripherals that gen drives itself:
//! GPIO pins, the USI2 SPI port in the HSI0 block, the ACPM mailbox to the
//! power-management firmware (which owns the S2MPG14 PMIC), and the keys.
//!
//! Register facts come from Google's Pixel 8 kernel sources and the
//! phone's own device tree; notes/pixel8-findings.md (branch
//! notes/pixel8-findings) lists each with its source. Everything here
//! reads before it writes and logs what it found, because none of it can
//! be checked off the phone.

use core::arch::asm;

use crate::println;

fn r32(addr: usize) -> u32 {
    // SAFETY: callers pass registers of the blocks named in this file,
    // inside the device GiB the kernel maps.
    unsafe { (addr as *const u32).read_volatile() }
}

fn w32(addr: usize, value: u32) {
    // SAFETY: as for r32.
    unsafe { (addr as *mut u32).write_volatile(value) };
}

fn rmw(addr: usize, mask: u32, value: u32) {
    w32(addr, (r32(addr) & !mask) | (value & mask));
}

fn dsb() {
    // SAFETY: a barrier only.
    unsafe { asm!("dsb sy") };
}

pub fn counter() -> u64 {
    let c: u64;
    // SAFETY: the virtual counter is readable at EL1.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) c) };
    c
}

pub fn frequency() -> u64 {
    let f: u64;
    // SAFETY: no side effects.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) f) };
    f
}

pub fn delay_us(us: u64) {
    let end = counter() + frequency() * us / 1_000_000;
    while counter() < end {
        core::hint::spin_loop();
    }
}

/// Spin until `done` holds or `us` microseconds pass.
pub fn wait_for(us: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = counter() + frequency() * us / 1_000_000;
    loop {
        if done() {
            return true;
        }
        if counter() >= end {
            return false;
        }
        core::hint::spin_loop();
    }
}

// --- GPIO ------------------------------------------------------------------

/// One pin of an Exynos-style GPIO bank: CON (4 bits per pin) at +0, DAT
/// (1 bit) at +4, PUD (4 bits) at +8.
#[derive(Clone, Copy)]
pub struct Pin {
    pub bank: usize,
    pub pin: u32,
}

impl Pin {
    pub fn function(self) -> u32 {
        (r32(self.bank) >> (4 * self.pin)) & 0xf
    }
    pub fn set_function(self, f: u32) {
        rmw(self.bank, 0xf << (4 * self.pin), f << (4 * self.pin));
    }
    pub fn level(self) -> bool {
        r32(self.bank + 4) & (1 << self.pin) != 0
    }
    pub fn set_level(self, high: bool) {
        rmw(self.bank + 4, 1 << self.pin, (high as u32) << self.pin);
    }
}

const INPUT: u32 = 0;
const OUTPUT: u32 = 1;

pub const KEY_POWER: Pin = Pin { bank: 0x154D_0080, pin: 0 }; // gpa4-0
pub const KEY_VOLUME_DOWN: Pin = Pin { bank: 0x154D_0080, pin: 1 }; // gpa4-1
pub const KEY_VOLUME_UP: Pin = Pin { bank: 0x154D_00A0, pin: 2 }; // gpa6-2
const TOUCH_IRQ: Pin = Pin { bank: 0x1506_0000, pin: 0 }; // gpn0-0
const TOUCH_RESET: Pin = Pin { bank: 0x10C4_0040, pin: 2 }; // gpp21-2

/// The keys are active low.
pub fn pressed(key: Pin) -> bool {
    !key.level()
}

// --- HSI0 block: power domain, clocks, USI2 ---------------------------------

const PD_HSI0_STATUS: usize = 0x1546_2A84;
const CMU_HSI0: usize = 0x1100_0000;
const CMU_PERI_USER: usize = CMU_HSI0 + 0x680;
const CMU_USI2_MUX: usize = CMU_HSI0 + 0x101C;
const CMU_USI2_DIV: usize = CMU_HSI0 + 0x181C;
const CMU_USI2_GATES: [usize; 4] = [CMU_HSI0 + 0x2120, CMU_HSI0 + 0x20FC, CMU_HSI0 + 0x2100, CMU_HSI0 + 0x20BC];
const CMU_USI2_QCH: usize = CMU_HSI0 + 0x30CC;
const CMU_BUSY: u32 = 1 << 16;
const GATE_MANUAL: u32 = 1 << 20;
const GATE_ON: u32 = 1 << 21;
const GATE_HWACG: u32 = 1 << 28;
const SYSREG_USI2_MODE: usize = 0x1102_101C;
const USI_MODE_SPI: u32 = 0x2;

const SPI: usize = 0x111D_0000;
const CH_CFG: usize = SPI;
const MODE_CFG: usize = SPI + 0x08;
const CS_REG: usize = SPI + 0x0C;
const INT_EN: usize = SPI + 0x10;
const STATUS: usize = SPI + 0x14;
const TX_DATA: usize = SPI + 0x18;
const RX_DATA: usize = SPI + 0x1C;
const PACKET_CNT: usize = SPI + 0x20;
const PENDING_CLR: usize = SPI + 0x24;
const SWAP_CFG: usize = SPI + 0x28;
const FB_CLK_SEL: usize = SPI + 0x2C;
const USI_CON: usize = SPI + 0xC4;
const USI_OPTION: usize = SPI + 0xC8;
const TXCH_ON: u32 = 1 << 0;
const RXCH_ON: u32 = 1 << 1;
const SW_RST: u32 = 1 << 5;
const HS_EN: u32 = 1 << 6;
const FIFO: usize = 64;

fn tx_level() -> usize {
    ((r32(STATUS) >> 6) & 0x7f) as usize
}
fn rx_level() -> usize {
    ((r32(STATUS) >> 15) & 0x7f) as usize
}

/// The SPI port the touch controller sits on (USI2 of HSI0, "spi20").
pub struct Spi(());

impl Spi {
    /// Power, clock and reset the port. None if its power domain is off
    /// (turning it on needs the secure monitor; the bootloader leaves it on
    /// for USB).
    pub fn init() -> Option<Spi> {
        let pd = r32(PD_HSI0_STATUS);
        println!("zuma: pd_hsi0 status {pd:#x}");
        if pd & 1 == 0 {
            println!("zuma: HSI0 is powered off; no SPI");
            return None;
        }
        println!(
            "zuma: cmu peri_user {:#x} usi2 mux {:#x} div {:#x} qch {:#x}",
            r32(CMU_PERI_USER),
            r32(CMU_USI2_MUX),
            r32(CMU_USI2_DIV),
            r32(CMU_USI2_QCH)
        );
        for g in CMU_USI2_GATES {
            println!("zuma: gate {g:#x} = {:#x}", r32(g));
        }
        // As mainline Linux does on zuma (Pixel 8 Pro / 8a touch works
        // there): keep the firmware's mux (PLL_SHARED2 / 2, 399.36 MHz),
        // divide by 10 for a 40 MHz IP clock (10 MHz SCLK), and switch
        // only USI2's source, IP and PCLK gates to manual-on. RSTNSYNC
        // and the Q-channel keep their firmware settings.
        rmw(CMU_USI2_DIV, 0xf, 9);
        wait_for(100, || r32(CMU_USI2_DIV) & CMU_BUSY == 0);
        for g in &CMU_USI2_GATES[..3] {
            rmw(*g, GATE_MANUAL | GATE_ON | GATE_HWACG, GATE_MANUAL | GATE_ON);
        }
        println!("zuma: usi2 mux {:#x} div {:#x}", r32(CMU_USI2_MUX), r32(CMU_USI2_DIV));

        // exynos-usi: SW_CONF, leave reset, request the clock.
        println!("zuma: usi mode {:#x} con {:#x}", r32(SYSREG_USI2_MODE), r32(USI_CON));
        rmw(SYSREG_USI2_MODE, 0x7, USI_MODE_SPI);
        rmw(USI_CON, 1, 0);
        rmw(USI_OPTION, 0x6, 0x2);
        delay_us(2);
        println!("zuma: usi mode {:#x} con {:#x}", r32(SYSREG_USI2_MODE), r32(USI_CON));

        // s3c64xx_spi_hwinit, polled, mode 0, 8-bit words, manual CS.
        w32(CS_REG, 1);
        w32(INT_EN, 0);
        w32(MODE_CFG, 0);
        w32(PACKET_CNT, 0);
        w32(PENDING_CLR, 0x1e);
        w32(PENDING_CLR, 0);
        w32(SWAP_CFG, 0);
        w32(FB_CLK_SEL, 0);
        w32(MODE_CFG, 0x3ff << 19);
        w32(CH_CFG, 0);
        let spi = Spi(());
        spi.flush();
        Some(spi)
    }

    fn flush(&self) {
        rmw(CH_CFG, TXCH_ON | RXCH_ON, 0);
        w32(PACKET_CNT, 0);
        rmw(CH_CFG, SW_RST | HS_EN, SW_RST);
        wait_for(1000, || tx_level() == 0);
        wait_for(1000, || {
            if rx_level() == 0 {
                return true;
            }
            r32(RX_DATA);
            false
        });
        rmw(CH_CFG, SW_RST, 0);
        rmw(MODE_CFG, 0x6, 0);
    }

    /// Clock `buf` out and replace it with what came in, chip select held
    /// low for the whole buffer. False on a timeout.
    pub fn transfer(&self, buf: &mut [u8]) -> bool {
        self.transfer_mode(buf, 0)
    }

    fn transfer_mode(&self, buf: &mut [u8], mode_extra: u32) -> bool {
        let mut ok = true;
        // Keep chip select high for a while between frames: on the fast
        // core, back-to-back polls gave the touch IC too short a gap and
        // it answered with garbage.
        let gap = frequency() * CS_GAP_US / 1_000_000;
        while counter() < CS_HIGH_SINCE.load(core::sync::atomic::Ordering::Relaxed) + gap {
            core::hint::spin_loop();
        }
        w32(CS_REG, 0);
        for chunk in buf.chunks_mut(FIFO) {
            self.flush();
            let n = chunk.len();
            w32(PACKET_CNT, 0);
            w32(PACKET_CNT, (1 << 16) | n as u32);
            w32(MODE_CFG, (0x3ff << 19) | mode_extra);
            for &b in chunk.iter() {
                w32(TX_DATA, b as u32);
            }
            rmw(CH_CFG, 0x1f, TXCH_ON | RXCH_ON);
            if !wait_for(10_000, || rx_level() >= n) {
                if !TIMEOUT_LOGGED.swap(true, core::sync::atomic::Ordering::Relaxed) {
                    println!(
                        "spi: timeout, {n} bytes: status {:#x} ch {:#x} mode {:#x} cnt {:#x} cs {:#x}",
                        r32(STATUS),
                        r32(CH_CFG),
                        r32(MODE_CFG),
                        r32(PACKET_CNT),
                        r32(CS_REG)
                    );
                }
                ok = false;
                break;
            }
            for b in chunk.iter_mut() {
                *b = r32(RX_DATA) as u8;
            }
        }
        self.flush();
        w32(CS_REG, 1);
        CS_HIGH_SINCE.store(counter(), core::sync::atomic::Ordering::Relaxed);
        ok
    }
}

/// Microseconds chip select stays high between two transfers.
const CS_GAP_US: u64 = 50;
static CS_HIGH_SINCE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

static TIMEOUT_LOGGED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

impl Spi {
    /// Send a pattern with the controller's own loopback: proves it is
    /// clocked, without the touch IC.
    fn loopback_ok(&self) -> bool {
        let sent = [0x5a, 0xa5, 0x0f, 0xf0, 0x12, 0x34];
        let mut buf = sent;
        let done = self.transfer_mode(&mut buf, 1 << 3);
        println!("spi: loopback {} -> {:02x?}", if done { "done" } else { "timed out" }, buf);
        done && buf == sent
    }

    /// Check the port works with the controller's loopback.
    pub fn selftest(&self) -> bool {
        self.loopback_ok()
    }
}


/// Raw pin states for the bring-up log.
pub fn log_touch_pins(when: &str) {
    println!(
        "pins {when}: irq func {:#x} lvl {}, reset func {:#x} lvl {} dat {:#x}",
        TOUCH_IRQ.function(),
        TOUCH_IRQ.level() as u8,
        TOUCH_RESET.function(),
        TOUCH_RESET.level() as u8,
        r32(TOUCH_RESET.bank + 4)
    );
}

// --- ACPM: the power-management firmware's mailbox --------------------------

const MBOX: usize = 0x1511_0000;
const MBOX_AP_CLEAR: usize = MBOX + 0x24;
const MBOX_TO_APM: usize = MBOX + 0x40;
const SRAM: usize = 0x1570_0000;
const SRAM_SIZE: u32 = 0x5_8000;
const FRAMEWORK: usize = SRAM + 0xA000;
/// The channel the kernel uses for the PMICs.
const PMIC_CHANNEL: u32 = 2;
/// The channel for DVFS requests (omamobile's clk-acpm: mbox channel 0).
const DVFS_CHANNEL: u32 = 0;

/// One ACPM IPC channel: a request queue to the firmware and a response
/// queue back, in its SRAM; slot indices and bases are SRAM offsets.
pub struct Acpm {
    id: u32,
    len: u32,
    size: u32,
    tx_rear: usize,
    tx_front: usize,
    tx_base: usize,
    rx_rear: usize,
    rx_front: usize,
    rx_base: usize,
    seq: u32,
}

fn sram_offset(off: u32) -> Option<usize> {
    (off < SRAM_SIZE).then_some(SRAM + off as usize)
}

impl Acpm {
    /// Find the PMIC channel; None unless everything about it looks sane.
    pub fn pmic() -> Option<Acpm> {
        Self::channel(PMIC_CHANNEL)
    }

    /// Find the DVFS channel.
    pub fn dvfs() -> Option<Acpm> {
        Self::channel(DVFS_CHANNEL)
    }

    /// Find channel `id`; None unless everything about it looks sane.
    pub fn channel(id: u32) -> Option<Acpm> {
        let channels = r32(FRAMEWORK + 0x08);
        let count = r32(FRAMEWORK + 0x0C);
        let ap = r32(FRAMEWORK + 0x18);
        println!("acpm: channels at {channels:#x}, {count} in all, {ap} for the AP");
        let table = sram_offset(channels)?;
        if count == 0 || count > 64 {
            return None;
        }
        let d = (0..count as usize).map(|i| table + i * 0x48).find(|&d| r32(d) == id)?;
        let (len, size) = (r32(d + 0x34), r32(d + 0x38));
        println!("acpm: channel {id}: {len} slots of {size} bytes, poll {}", r32(d + 0x44));
        if !(3..=64).contains(&len) || !(16..=64).contains(&size) || size % 4 != 0 {
            return None;
        }
        Some(Acpm {
            id,
            len,
            size,
            tx_rear: sram_offset(r32(d + 0x10))?,
            tx_front: sram_offset(r32(d + 0x14))?,
            tx_base: sram_offset(r32(d + 0x18))?,
            rx_rear: sram_offset(r32(d + 0x28))?,
            rx_front: sram_offset(r32(d + 0x2C))?,
            rx_base: sram_offset(r32(d + 0x30))?,
            seq: 0,
        })
    }

    fn drain(&self) {
        w32(self.rx_rear, r32(self.rx_front));
        w32(MBOX_AP_CLEAR, 1 << self.id);
    }

    /// Send four words and wait for the firmware's answer to them.
    fn call(&mut self, mut cmd: [u32; 4]) -> Option<[u32; 4]> {
        self.drain();
        let front = r32(self.tx_front);
        if front >= self.len {
            return None;
        }
        let ready = wait_for(100_000, || {
            (front + 2) % self.len != r32(self.rx_front) && (front + 1) % self.len != r32(self.tx_rear)
        });
        if !ready {
            println!("acpm: queue full");
            return None;
        }
        self.seq = self.seq % 63 + 1;
        cmd[0] = (cmd[0] & !(0x3f << 16)) | (self.seq << 16);
        let slot = self.tx_base + (self.size * front) as usize;
        for k in 0..(self.size / 4) as usize {
            w32(slot + 4 * k, cmd.get(k).copied().unwrap_or(0));
        }
        dsb();
        w32(self.tx_front, (front + 1) % self.len);
        dsb();
        w32(MBOX_TO_APM, 1 << self.id);

        let mut answer = None;
        wait_for(100_000, || {
            let (mut rear, end) = (r32(self.rx_rear), r32(self.rx_front));
            while rear != end && rear < self.len {
                let s = self.rx_base + (self.size * rear) as usize;
                if (r32(s) >> 16) & 0x3f == self.seq {
                    answer = Some([r32(s), r32(s + 4), r32(s + 8), r32(s + 12)]);
                }
                rear = (rear + 1) % self.len;
            }
            w32(self.rx_rear, rear);
            w32(MBOX_AP_CLEAR, 1 << self.id);
            answer.is_some()
        });
        if answer.is_none() {
            println!("acpm: no answer to seq {}", self.seq);
        }
        answer
    }
}

/// The PMICs through ACPM. `read`/`update` reach the main PMIC (S2MPG14):
/// bus channel 0, register block type 1 (the regulators).
pub struct Pmic(pub Acpm);

const PMIC_BUS: u32 = 0;
const PMIC_TYPE: u32 = 1;
pub const LDO25M: u8 = 0x43; // touch logic, 1.8 V
pub const LDO4M: u8 = 0x2E; // touch analog, 3.3 V

impl Pmic {
    /// ACPM's first word: register, block ("type", the chip's I2C
    /// sub-address: 0 top, 1 regulators, 0x0C GPIO) and bus ("speedy"
    /// channel: 0 S2MPG14, 1 S2MPG15).
    fn word0(bus: u32, block: u32, reg: u8) -> u32 {
        reg as u32 | (block << 8) | (bus << 12)
    }

    pub fn read(&mut self, reg: u8) -> Option<u8> {
        self.read_in(PMIC_BUS, PMIC_TYPE, reg)
    }

    /// Change only the bits in `mask` (the firmware does the
    /// read-modify-write).
    pub fn update(&mut self, reg: u8, value: u8, mask: u8) -> bool {
        self.update_in(PMIC_BUS, PMIC_TYPE, reg, value, mask)
    }

    /// Read a register of any PMIC on the ACPM channel.
    pub fn read_in(&mut self, bus: u32, block: u32, reg: u8) -> Option<u8> {
        let r = self.0.call([Self::word0(bus, block, reg), 0, 0, 0])?;
        ((r[1] >> 24) & 0xff == 0).then_some((r[1] >> 8) as u8)
    }

    pub fn update_in(&mut self, bus: u32, block: u32, reg: u8, value: u8, mask: u8) -> bool {
        let cmd1 = 0x02 | (value as u32) << 8 | (mask as u32) << 16;
        self.0.call([Self::word0(bus, block, reg), cmd1, 0, 0]).is_some_and(|r| (r[1] >> 24) & 0xff == 0)
    }

    /// Set an LDO's voltage selector (bits 5:0) and turn it on (bit 7).
    pub fn ldo_on(&mut self, reg: u8, selector: u8) -> bool {
        self.update(reg, selector, 0x3f) && self.update(reg, 0x80, 0x80)
    }
}

/// The ACPM firmware's DVFS domains (zuma: Google's enum acpm_dvfs_id, as
/// omamobile's google,zuma-acpm.h numbers them): MIF 0, INT 1, CPUCL0-2
/// 2-4, DSU 5, BCI 6, G3D 7, G3DL2 8, TPU 9, INTCAM 10, TNR 11, CAM 12,
/// MFC 13, DISP 14, AOC 15, BW 16.
pub struct Dvfs(pub Acpm);

const DVFS_FREQ_REQ: u32 = 0;
const DVFS_FREQ_GET: u32 = 1;

impl Dvfs {
    /// A domain's current rate in kHz, as the firmware reports it.
    pub fn get(&mut self, domain: u32) -> Option<u32> {
        let r = self.0.call([domain & 0xfff, 0, DVFS_FREQ_GET, 0])?;
        Some(r[1])
    }

    /// Ask the firmware for a domain's rate in kHz (it picks the level and
    /// its voltage); the first answer word, as it came back.
    pub fn set(&mut self, domain: u32, khz: u32) -> Option<u32> {
        let r = self.0.call([domain & 0xfff, khz, DVFS_FREQ_REQ, 0])?;
        Some(r[1])
    }
}

/// The rates the model computes at, in the order they go up: memory first,
/// then what lies between it and the cores, then the cores. The bootloader
/// leaves memory at 421 MHz, its lowest, and a token reads more than a
/// gigabyte of it. All are levels of Google's own tables (zuma.dtsi,
/// zuma-b0.dtsi: what its governors pick for middle cores at 1836 MHz),
/// well below the highest, because gen does not watch the temperature yet.
const COMPUTE_KHZ: [(&str, u32, u32); 6] = [
    ("INT", 1, 1_066_000),
    ("MIF", 0, 3_172_000),
    ("DSU", 5, 1_197_000),
    ("BCI", 6, 1_205_000),
    ("CPUCL1", 3, 1_836_000),
    ("CPUCL2", 4, 2_049_000),
];

/// The clocks raised for computing; they go back down when this is dropped.
pub struct Fast {
    was: [Option<u32>; COMPUTE_KHZ.len()],
}

impl Fast {
    /// `None` with the boot argument `gen.clocks=boot`.
    pub fn start() -> Option<Fast> {
        if crate::guest::args().get("clocks") == Some("boot") {
            return None;
        }
        let mut dvfs = Dvfs(Acpm::dvfs()?);
        let mut fast = Fast { was: [None; COMPUTE_KHZ.len()] };
        for (was, (name, domain, khz)) in fast.was.iter_mut().zip(COMPUTE_KHZ) {
            let before = dvfs.get(domain);
            // Never lower one, and leave alone what cannot be put back.
            if before.is_none_or(|b| b == 0 || b >= khz) {
                continue;
            }
            *was = before;
            dvfs.set(domain, khz);
            let now = dvfs.get(domain);
            if now != Some(khz) {
                crate::println!("gen: clock {name}: asked for {khz} kHz, was {before:?}, now {now:?}");
            }
        }
        Some(fast)
    }
}

impl Drop for Fast {
    fn drop(&mut self) {
        let Some(acpm) = Acpm::dvfs() else { return };
        let mut dvfs = Dvfs(acpm);
        for (was, (_, domain, _)) in self.was.iter().zip(COMPUTE_KHZ).rev() {
            if let Some(khz) = was {
                dvfs.set(domain, *khz);
            }
        }
    }
}

/// The date in the main PMIC, in seconds since the Unix epoch. The only
/// register written is the clock's UPDATE, and in it only the bit that
/// copies the running time to where it can be read, in the order of
/// Google's driver.
pub fn rtc() -> Option<u64> {
    use crate::s2mpg14_rtc as rtc;
    const BLOCK: u32 = 2;
    let mut pmic = Pmic(Acpm::pmic()?);
    if pmic.read_in(PMIC_BUS, BLOCK, rtc::CTRL)? & rtc::CTRL_24H == 0 {
        return None;
    }
    for (value, wait_us) in [(0, 50), (rtc::UPDATE_READ, 1000)] {
        if !pmic.update_in(PMIC_BUS, BLOCK, rtc::UPDATE, value, rtc::UPDATE_READ) {
            return None;
        }
        delay_us(wait_us);
    }
    let mut r = [0; rtc::COUNT];
    for (i, r) in r.iter_mut().enumerate() {
        *r = pmic.read_in(PMIC_BUS, BLOCK, rtc::FIRST + i as u8)?;
    }
    rtc::unix(r)
}

// --- touch power and reset ---------------------------------------------------

pub fn touch_reset(high: bool) {
    if TOUCH_RESET.function() != OUTPUT {
        TOUCH_RESET.set_level(false);
        TOUCH_RESET.set_function(OUTPUT);
    }
    TOUCH_RESET.set_level(high);
}

/// Power the touch IC as its Android driver does: reset low, logic supply
/// (1.8 V), 3 ms, analog supply (3.3 V), 15 ms, reset high, 4 ms.
pub fn touch_power_on() -> bool {
    println!(
        "zuma: touch irq pin func {:#x} level {}, reset func {:#x} level {}",
        TOUCH_IRQ.function(),
        TOUCH_IRQ.level() as u8,
        TOUCH_RESET.function(),
        TOUCH_RESET.level() as u8
    );
    TOUCH_IRQ.set_function(INPUT);
    touch_reset(false);
    crate::goodix::progress();
    let Some(acpm) = Acpm::pmic() else {
        println!("acpm: no usable PMIC channel");
        return false;
    };
    let mut pmic = Pmic(acpm);
    let (l25, l4) = (pmic.read(LDO25M), pmic.read(LDO4M));
    println!("pmic: LDO25M {l25:?} LDO4M {l4:?}");
    crate::goodix::progress();
    if l25.is_none() || l4.is_none() {
        return false;
    }
    // 1.8 V = 0.7 V + 44 x 25 mV; 3.3 V = 1.8 V + 60 x 25 mV.
    if !pmic.ldo_on(LDO25M, 44) {
        println!("pmic: LDO25M refused");
        return false;
    }
    delay_us(3000);
    if !pmic.ldo_on(LDO4M, 60) {
        println!("pmic: LDO4M refused");
        return false;
    }
    delay_us(15_000);
    println!("pmic: LDO25M {:?} LDO4M {:?}", pmic.read(LDO25M), pmic.read(LDO4M));
    touch_reset(true);
    delay_us(4000);
    log_touch_pins("after reset");
    true
}

/// Keep the bring-up log on screen until a volume key is pressed (at most
/// `seconds`), so it can be photographed; logs each key seen.
pub fn hold_log(seconds: u64) {
    println!(
        "keys: power {} vol- {} vol+ {} (1 = pressed)",
        pressed(KEY_POWER) as u8,
        pressed(KEY_VOLUME_DOWN) as u8,
        pressed(KEY_VOLUME_UP) as u8
    );
    println!("Press volume up or down to continue.");
    crate::screen_log::show("Pixel 8 touch bring-up", false);
    // Wait for both volume keys to be up first, then for a press.
    let released = wait_for(seconds * 1_000_000, || !pressed(KEY_VOLUME_DOWN) && !pressed(KEY_VOLUME_UP));
    // Serve the USB debug bridge meanwhile, so the host can enumerate.
    let key = released
        && wait_for(seconds * 1_000_000, || {
            crate::debug_bridge::service();
            pressed(KEY_VOLUME_DOWN) || pressed(KEY_VOLUME_UP)
        });
    println!("keys: {}", if key { "volume key pressed" } else { "timed out" });
}

/// Volume-down held this many timer ticks (10 Hz) restarts the phone; held
/// on through the restart, the bootloader then stops in Fastboot.
const REBOOT_HOLD_TICKS: u32 = 30;
static VOL_DOWN_TICKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static REBOOTING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Called on every timer tick. False once a restart was asked for and the
/// firmware did not do it: the caller then stops petting the watchdog,
/// which restarts the phone instead.
pub fn on_tick() -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    if REBOOTING.load(Relaxed) {
        return false;
    }
    if !pressed(KEY_VOLUME_DOWN) {
        VOL_DOWN_TICKS.store(0, Relaxed);
        return true;
    }
    if VOL_DOWN_TICKS.fetch_add(1, Relaxed) + 1 < REBOOT_HOLD_TICKS {
        return true;
    }
    REBOOTING.store(true, Relaxed);
    // No logging here: this runs in the interrupt handler, which must not
    // allocate or draw.
    // PSCI SYSTEM_RESET from EL2 to the secure monitor.
    // SAFETY: SYSTEM_RESET does not return when it works; when it does
    // not, x0 holds an error code and nothing else changed.
    unsafe {
        core::arch::asm!("smc #0", inout("x0") 0x8400_0009u64 => _, options(nostack));
    }
    // Refused: let the watchdogs fire now rather than after their full
    // period (the caller also stops petting them).
    if let crate::board::Watchdog::Samsung(bases) = crate::board::WATCHDOG {
        for &base in bases {
            w32(base + 8, 0x100); // WTCNT
        }
    }
    false
}

// --- USB (HSI0): what the bootloader leaves behind ------------------------

/// The USB control block (Exynos 2200 link registers) and the DWC3 core.
const USB_CTRL: usize = 0x1110_0000;
const USB_EUSB2: usize = 0x1111_0000;
const DWC3: usize = 0x1121_0000;

/// Log the USB link and DWC3 state as the bootloader left it (after
/// `fastboot boot` its Fastboot gadget was running). Reading the DWC3
/// while the link is held in reset hangs the bus, so check that first.
pub fn log_usb_state() {
    let clkrst = r32(USB_CTRL + 0x0C);
    println!(
        "usb: ctrl linkctrl {:#x} clkrst {clkrst:#x} utmi {:#x} hsp_misc {:#x}",
        r32(USB_CTRL + 0x04),
        r32(USB_CTRL + 0x10),
        r32(USB_CTRL + 0x114)
    );
    let mut eusb = [0u32; 8];
    for (i, v) in eusb.iter_mut().enumerate() {
        *v = r32(USB_EUSB2 + i * 4);
    }
    println!("usb: eusb2 00-1c {eusb:x?}");
    if clkrst & 1 != 0 {
        println!("usb: link in reset; not touching the DWC3");
        return;
    }
    println!(
        "usb: dwc3 id {:#x} gctl {:#x} gsts {:#x} dcfg {:#x} dctl {:#x} dsts {:#x}",
        r32(DWC3 + 0xC120),
        r32(DWC3 + 0xC110),
        r32(DWC3 + 0xC118),
        r32(DWC3 + 0xC700),
        r32(DWC3 + 0xC704),
        r32(DWC3 + 0xC70C)
    );
    println!(
        "usb: dwc3 gusb2phycfg {:#x} gevntadr {:#x}_{:#x} size {:#x} count {:#x} dalepena {:#x}",
        r32(DWC3 + 0xC200),
        r32(DWC3 + 0xC404),
        r32(DWC3 + 0xC400),
        r32(DWC3 + 0xC408),
        r32(DWC3 + 0xC40C),
        r32(DWC3 + 0xC720)
    );
}

// --- USB PHY bring-up --------------------------------------------------------

/// PMU register that takes the USB 2.0 PHY out of isolation (bit 0).
const PMU_USB20_PHY: usize = 0x1546_3EB0;

/// Write a PMU register through the secure monitor, as the PMU is only
/// writable from EL3 on Tensor (mainline gs101-pmu.c).
fn pmu_write(addr: usize, value: u32) -> u64 {
    let mut ret: u64 = 0x8200_0504; // TENSOR_SMC_PMU_SEC_REG
    // SAFETY: the monitor writes one PMU register; x0 returns its status.
    unsafe {
        core::arch::asm!(
            "smc #0",
            inout("x0") ret,
            inout("x1") addr as u64 => _,
            inout("x2") 1u64 => _, // TENSOR_PMUREG_WRITE
            inout("x3") value as u64 => _,
            out("x4") _, out("x5") _, out("x6") _, out("x7") _,
            options(nostack)
        );
    }
    ret
}

fn set_bits(addr: usize, mask: u32, value: u32) {
    w32(addr, (r32(addr) & !mask) | (value & mask));
}

/// Wake the USB link and its eUSB2 PHY, which ABL switches off before it
/// hands over: without the PHY's UTMI clock the DWC3 soft reset never
/// completes. The order and values follow mainline Linux for zuma
/// (phy-exynos5-usbdrd.c exynos2200_usbdrd_phy_init and phy-snps-eusb2.c
/// exynos_snps_eusb2_hsphy_init_common, 19.2 MHz reference clock).
pub fn usb_phy_init() {
    // PMU: PHY out of isolation.
    let pmu = r32(PMU_USB20_PHY);
    if pmu & 1 == 0 {
        let ret = pmu_write(PMU_USB20_PHY, pmu | 1);
        println!("usb: pmu {pmu:#x} smc {ret:#x}");
    }
    println!("usb: pmu now {:#x}", r32(PMU_USB20_PHY));

    // Link: keep its clock (no HW auto gating), out of reset, VBUS valid.
    set_bits(USB_CTRL + 0x04, 1 << 8, 1 << 8); // LINKCTRL FORCE_QACT
    set_bits(USB_CTRL + 0x0C, 1, 0); // CLKRST LINK_SW_RST
    set_bits(USB_CTRL + 0x10, 0b11, 0b11); // UTMI FORCE_BVALID|VBUSVALID
    // High speed only: force the pipe3 side quiet.
    set_bits(USB_CTRL + 0x04, 0b111 << 16, (1 << 16) | (1 << 18));
    // HSP_MISC: calibrate the eUSB2 PHY only (RES_TUNE PHY1), SET_REQ_IN2.
    set_bits(USB_CTRL + 0x114, 0b1_0011, (1 << 4) | 0x2);
    set_bits(USB_CTRL + 0x0C, 1 << 1, 0); // CLKRST LINK_PCLK_SEL: UTMI
    dsb();

    // eUSB2 PHY.
    let e = USB_EUSB2;
    set_bits(e, 0b11_0011, 0b11_0011); // PHY and UTMI port reset
    delay_us(50);
    set_bits(e + 0x04, 1 << 10, 1 << 10); // RPTR_MODE
    set_bits(e + 0x04, 0b111 << 4, 0); // FSEL 19.2 MHz
    set_bits(e + 0x08, 0xfff << 8, 0x170 << 8); // PLL feedback divider
    set_bits(e + 0x0C, 0xf << 8, 0);
    set_bits(e + 0x14, 0b11 << 1, 0); // TX FS/LS vref tune
    set_bits(e + 0x20, 1 << 6, 0); // TEST_IDDQ off
    delay_us(10);
    set_bits(e, 0b11, 0); // PHY out of reset
    set_bits(e + 0x04, 1, 1); // PHY_ENABLE
    set_bits(e, 0b11 << 4, 0); // UTMI port out of reset
    dsb();
    delay_us(1000);
    println!("usb: phy rst {:#x}", r32(e));
    println!("usb: phy com {:#x}", r32(e + 0x04));
    println!("usb: clkrst {:#x}", r32(USB_CTRL + 0x0C));
}
