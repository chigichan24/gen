//! The Pixel 8's Wi-Fi chip, a BCM4398 on PCIe: starts its firmware and
//! talks to it. docs/wifi.md describes every step and says where in Linux's
//! brcmfmac (with omamobile/linux-omamobile#187) each fact comes from; the
//! code is gen's own. What the chip says is checked in `wifi_proto.rs`.
//!
//! The chip can reach one pool of memory and nothing else (`zuma_s2mpu.rs`),
//! and gets no bus mastering before that holds. The pool is device memory to
//! gen, so there are no caches to keep in step. A message is copied out of
//! it before it is checked, since the chip could change it in between.
//!
//! The firmware and its settings are the phone owner's own files: the host
//! hands them over (`tools/wifi_files.py`) and gen keeps them in memory
//! only. Runs only when asked (`adb shell wifi ...`), and then serves gen's
//! Wi-Fi screen (`Radio`) and network (`Card`). gen joins only what the user
//! picks there. The keys come from gen's own handshake (`gen_wifi`), so the
//! password never reaches the chip. There are no interrupts yet: the rings
//! are looked at while a command waits and whenever gen is idle.
//!
//! Never log names or addresses of networks, frames, passwords or keys.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use gen_wifi::handshake::{Handshake, ETHERTYPE};
use gen_wifi::rsn::{Akm, Choice};
use sha2::Digest;
use zeroize::Zeroizing;

use crate::wifi_proto::{self as proto, Core, Heard, Incoming, Message, Outgoing, Posted, Ram, RingInfo, Shared};
use crate::zuma::{delay_us, wait_for};
use crate::zuma_pcie as pcie;
use crate::zuma_s2mpu::{POOL, POOL_SIZE};

type Result<T> = core::result::Result<T, String>;

const ID: u32 = 0x4444_14E4;

// Configuration registers of the chip.
const COMMAND: u32 = 0x04;
const BAR0: u32 = 0x10;
const REGISTER_WINDOW: u32 = 0x80;
const MEMORY_WINDOW: u32 = 0x84;
const SUBSYSTEM: u32 = 0x88;
const COHERENT: u32 = 0x300;
const IN_RESET: u32 = 1 << 13;

// The PCIe core's registers, always at this place in BAR 0.
const PCIE_CORE: u32 = 0x2000;
const INDIRECT_ADDR: u32 = PCIE_CORE + 0x120;
const INDIRECT_DATA: u32 = PCIE_CORE + 0x124;
const DOORBELL: u32 = PCIE_CORE + 0x140;
const DOORBELL_READY: u32 = PCIE_CORE + 0x144;
const TRAP_DOORBELL: u32 = PCIE_CORE + 0x174;
const POWER: u32 = PCIE_CORE + 0x1E8;
const POWER_COPY: u32 = PCIE_CORE + 0xA0C;
const SECOND_DOORBELL: u32 = PCIE_CORE + 0xA20;
const SECOND_DOORBELL_READY: u32 = PCIE_CORE + 0xA24;
const MAILBOX: u32 = PCIE_CORE + 0xC30;

/// Power domains 0 to 4 and 6.
const DOMAINS: u32 = 0x5F;

const CHIPCOMMON: u32 = 0x1800_0000;
const CORE_LIST: u32 = CHIPCOMMON + 0xFC;

// Bits of a core's control word.
const CLOCK: u32 = 1;
const FORCE_CLOCK: u32 = 2;
const WIFI_PHY_CLOCK: u32 = 4;
const WIFI_PHY_RESET: u32 = 8;
const HALT: u32 = 0x20;
const NODE_RESET: u32 = 0x140;

const RAM_BASE: u32 = 0x2A_0000;

// The pool: indices, a scratch buffer, the rings, buffers.
const INDICES: usize = POOL;
const SCRATCH: usize = POOL + 0x4000;
const RINGS: [usize; 5] = [POOL + 0x5000, POOL + 0x6000, POOL + 0xE000, POOL + 0xF000, POOL + 0x1_5000];
const COMMAND_BUFFER: usize = POOL + 0x2_0000;
const EVENTS: usize = POOL + 0x3_0000;
const REPLIES: usize = POOL + 0x4_0000;
const RECEIVE: usize = POOL + 0x10_0000;
const FLOW: usize = POOL + 0x18_0000;
const SEND: usize = POOL + 0x20_0000;
const CONTROL_BUFFER: usize = 8192;
const RECEIVE_BUFFER: usize = 2048;
const CONTROL_BUFFERS: usize = 8;
const RECEIVE_BUFFERS: usize = 255;
const SEND_BUFFERS: usize = 64;
const FIRST_SENT: u32 = 0x1000;
/// Frames kept for gen until it looks.
const WAITING_FRAMES: usize = 256;
/// The most the firmware takes with a command.
const COMMAND_INPUT: usize = 1518;

const _: () = {
    let mut i = 0;
    while i < 5 {
        let end = if i < 4 { RINGS[i + 1] } else { COMMAND_BUFFER };
        assert!(RINGS[i] + proto::RINGS[i].0 as usize * proto::RINGS[i].1 as usize <= end);
        i += 1;
    }
    assert!(REPLIES + CONTROL_BUFFERS * CONTROL_BUFFER <= RECEIVE);
    assert!(RECEIVE + RECEIVE_BUFFERS * RECEIVE_BUFFER <= FLOW);
    assert!(FLOW + proto::FLOW.1 as usize * proto::FLOW.2 as usize <= SEND);
    assert!(SEND + SEND_BUFFERS * RECEIVE_BUFFER <= POOL + POOL_SIZE);
    assert!(crate::nic::MAX_FRAME + 8 <= RECEIVE_BUFFER);
};

/// Whose rules for the air: the name twice, around the rules' revision
/// (-1: the newest). This phone was sold in Japan (`tools/wifi_files.py`).
const COUNTRY: [u8; 12] = *b"JP\0\0\xFF\xFF\xFF\xFFJP\0\0";
const SCAN_SECONDS: u64 = 20;
const JOIN_SECONDS: u64 = 15;

const FILES: [&str; 4] = ["firmware", "settings", "clm", "txcap"];
const MAX_FILE: usize = 3 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Off,
    /// Its cores are known and halted.
    Halted,
    /// The firmware answers.
    Running,
    /// Something went wrong: only a restart of the phone helps.
    Broken,
}

struct Link {
    shared: Shared,
    index: usize,
    offsets: [usize; 4],
    out: [Outgoing; 2],
    inc: [Incoming; 3],
    events: Posted,
    replies: Posted,
    receive: Posted,
    transaction: u16,
    /// Reports from the firmware that nobody has looked at.
    heard: Vec<proto::Event>,
    flow: Flow,
    flow_out: Outgoing,
    sent: Posted,
    /// Frames of the handshake, and all others.
    handshake: VecDeque<Vec<u8>>,
    frames: VecDeque<Vec<u8>>,
    /// Kinds of received frames, what the chip marked them with, how many.
    marks: Vec<(&'static str, [u32; 3], u32)>,
}

/// The ring for frames to send.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Flow {
    None,
    Asked,
    Ready,
}

/// The network gen is on, or joins.
struct Network {
    access_point: [u8; 6],
    handshake: Handshake,
    joined: bool,
}

struct Wifi {
    stage: Stage,
    files: [Vec<u8>; 4],
    registers: u32,
    memory: u32,
    memory_size: u32,
    cores: Vec<Core>,
    ram: Ram,
    link: Option<Link>,
    /// The address gen shows on the air.
    address: [u8; 6],
    /// The chip leaves a frame's inner header to the host.
    llc: bool,
    /// Where the last scan heard each access point: channel and band.
    places: Vec<([u8; 6], u16, u8)>,
    network: Option<Network>,
}

static mut WIFI: Wifi = Wifi {
    stage: Stage::Off,
    files: [const { Vec::new() }; 4],
    registers: 0,
    memory: 0,
    memory_size: 0,
    cores: Vec::new(),
    ram: Ram { base: RAM_BASE, size: 0 },
    link: None,
    address: [0; 6],
    llc: false,
    places: Vec::new(),
    network: None,
};

fn wifi() -> &'static mut Wifi {
    // SAFETY: one core and no interrupt handler uses it; each caller is a
    // whole command from the bridge, or a restart, and these do not nest.
    unsafe { &mut *(&raw mut WIFI) }
}

fn say(text: &str) {
    crate::println!("wifi: {text}");
}

fn pool_r32(at: usize) -> u32 {
    debug_assert!((POOL..POOL + POOL_SIZE).contains(&at));
    // SAFETY: a word of the pool, device memory only the chip shares.
    unsafe { (at as *const u32).read_volatile() }
}

fn pool_w32(at: usize, v: u32) {
    debug_assert!((POOL..POOL + POOL_SIZE).contains(&at));
    // SAFETY: as in `pool_r32`.
    unsafe { (at as *mut u32).write_volatile(v) }
}

fn pool_read(at: usize, len: usize) -> Vec<u8> {
    proto::copy(at, len, pool_r32)
}

fn word(bytes: &[u8]) -> u32 {
    let mut w = [0; 4];
    w[..bytes.len()].copy_from_slice(bytes);
    u32::from_le_bytes(w)
}

fn pool_write(at: usize, bytes: &[u8]) {
    for (i, b) in bytes.chunks(4).enumerate() {
        pool_w32(at + i * 4, word(b));
    }
}

fn dsb() {
    // SAFETY: a barrier only.
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

impl Wifi {
    // --- reaching the chip ---

    fn read(&self, offset: u32) -> u32 {
        crate::mmu::with_device_view((self.registers + offset) as u64, 4, |p| {
            // SAFETY: a register in BAR 0, mapped as device memory.
            unsafe { p.cast::<u32>().read_volatile() }
        })
    }

    fn write(&self, offset: u32, v: u32) {
        crate::mmu::with_device_view((self.registers + offset) as u64, 4, |p| {
            // SAFETY: as in `read`.
            unsafe { p.cast_mut().cast::<u32>().write_volatile(v) }
        })
    }

    /// A register of any core, through the movable first 4 KiB of BAR 0.
    fn core_read(&self, addr: u32) -> u32 {
        pcie::config_write(REGISTER_WINDOW, addr & !0xFFF);
        self.read(addr & 0xFFC)
    }

    fn core_write(&self, addr: u32, v: u32) {
        pcie::config_write(REGISTER_WINDOW, addr & !0xFFF);
        self.write(addr & 0xFFC, v);
    }

    /// Call `f` with a pointer to each piece of `words` words at `addr` in
    /// the chip's memory that lies in one position of BAR 2, and the number
    /// of the piece's first word.
    fn memory(&self, addr: u32, words: usize, mut f: impl FnMut(*mut u32, usize, usize)) {
        assert!(addr % 4 == 0);
        let mut done = 0;
        while done < words {
            let at = addr + done as u32 * 4;
            let inside = at & (self.memory_size - 1);
            let n = (words - done).min(((self.memory_size - inside) / 4) as usize);
            pcie::config_write(MEMORY_WINDOW, at - inside);
            crate::mmu::with_device_view((self.memory + inside) as u64, n * 4, |p| f(p.cast_mut().cast(), done, n));
            done += n;
        }
    }

    fn memory_read(&self, addr: u32, out: &mut [u32]) {
        self.memory(addr, out.len(), |p, from, n| {
            for i in 0..n {
                // SAFETY: `memory` maps `n` words at `p`.
                out[from + i] = unsafe { p.add(i).read_volatile() };
            }
        });
    }

    fn memory_word(&self, addr: u32) -> u32 {
        let mut w = [0];
        self.memory_read(addr, &mut w);
        w[0]
    }

    fn memory_write(&self, addr: u32, bytes: &[u8]) {
        self.memory(addr, bytes.len().div_ceil(4), |p, from, n| {
            for (i, b) in bytes[from * 4..].chunks(4).take(n).enumerate() {
                // SAFETY: as in `memory_read`.
                unsafe { p.add(i).write_volatile(word(b)) };
            }
        });
    }

    fn differs(&self, addr: u32, bytes: &[u8]) -> bool {
        let mut same = true;
        self.memory(addr, bytes.len().div_ceil(4), |p, from, n| {
            for (i, b) in bytes[from * 4..].chunks(4).take(n).enumerate() {
                // SAFETY: as in `memory_read`.
                same &= unsafe { p.add(i).read_volatile() } == word(b);
            }
        });
        !same
    }

    // --- up to the halted chip ---

    /// Give the chip's two windows a place on the bus.
    fn place_windows(&mut self) -> Result<()> {
        pcie::config_write(COMMAND, 0);
        let mut size = [0u64; 3];
        for (i, s) in size.iter_mut().enumerate() {
            let at = BAR0 + i as u32 * 8;
            let kind = pcie::config_read(at) & 0xF;
            if kind & 0b111 != 0b100 {
                return Err(format!("BAR {} is not a 64-bit memory window ({kind:#x})", i * 2));
            }
            pcie::config_write(at, u32::MAX);
            pcie::config_write(at + 4, u32::MAX);
            let mask = (pcie::config_read(at + 4) as u64) << 32 | (pcie::config_read(at) & !0xF) as u64;
            *s = if mask == 0 { 0 } else { (!mask).wrapping_add(1) };
            pcie::config_write(at, 0);
            pcie::config_write(at + 4, 0);
        }
        say(&format!("BARs: 0 {:#x}, 2 {:#x}, 4 {:#x} bytes", size[0], size[1], size[2]));
        let room = (pcie::MEMORY_END - pcie::MEMORY) as u64;
        if !(0x4000..=0x10_0000).contains(&size[0]) || !(0x10_0000..=0x80_0000).contains(&size[1]) {
            return Err(String::from("the BARs have sizes gen does not expect"));
        }
        // The largest first, so that each lies at a multiple of its size.
        self.memory = pcie::MEMORY;
        self.memory_size = size[1] as u32;
        let mut end = size[1];
        // The third one gen does not use; the chip must not answer for it
        // where another window is.
        let mut third = None;
        if size[2] > 0 && size[2] <= size[1] && size[2] >= size[0] && end + size[2] + size[0] <= room {
            third = Some(end as u32);
            end += size[2];
        }
        self.registers = pcie::MEMORY + end as u32;
        end += size[0];
        if size[2] > 0 && third.is_none() {
            let at = end.next_multiple_of(size[2]);
            if at + size[2] > room {
                return Err(String::from("BAR 4 does not fit"));
            }
            third = Some(at as u32);
        }
        pcie::config_write(BAR0, self.registers);
        pcie::config_write(BAR0 + 8, self.memory);
        pcie::config_write(BAR0 + 16, third.map_or(0, |t| pcie::MEMORY + t));
        pcie::config_write(COMMAND, 1 << 1);
        Ok(())
    }

    fn domains(&self) -> Result<()> {
        let v = self.read(POWER);
        if v == u32::MAX {
            return Err(String::from("the chip does not answer (power control is all ones)"));
        }
        self.write(POWER, v | DOMAINS << 8);
        let mut now = 0;
        let up = wait_for(15_000, || {
            now = self.read(POWER);
            now != u32::MAX && now >> 16 & DOMAINS == DOMAINS
        });
        if !up {
            return Err(format!("the chip's power domains do not come up ({now:#010x})"));
        }
        self.write(POWER_COPY, self.read(POWER_COPY) | 1 << 9);
        pcie::config_write(SUBSYSTEM, pcie::config_read(SUBSYSTEM) | COHERENT);
        Ok(())
    }

    fn core(&self, id: u16) -> Result<&Core> {
        self.cores.iter().find(|c| c.id == id).ok_or_else(|| format!("the chip has no core {id:#x}"))
    }

    fn control(&self, core: &Core, clear: u32, set: u32) {
        if core.control != 0 {
            let v = self.core_read(core.control);
            self.core_write(core.control, v & !clear | set);
            self.core_read(core.control);
        }
    }

    fn nodes(&self, core: &Core, reset: bool) -> Result<()> {
        for node in core.nodes.iter().rev().filter(|n| !n.shared && n.addr != 0) {
            let at = node.addr + NODE_RESET;
            let v = self.core_read(at);
            self.core_write(at, v & !1 | reset as u32);
            if !wait_for(5_000, || self.core_read(at) & 1 == reset as u32) {
                return Err(format!("core {:#x} does not {} reset", core.id, if reset { "go into" } else { "leave" }));
            }
        }
        Ok(())
    }

    /// Through a reset, with these control bits before, during and after.
    fn reset(&self, core: &Core, before: u32, during: u32, after: u32) -> Result<()> {
        const CLOCKS: u32 = CLOCK | FORCE_CLOCK;
        let on = || {
            self.control(core, CLOCK, CLOCK);
            self.control(core, FORCE_CLOCK, FORCE_CLOCK);
            delay_us(1);
        };
        self.control(core, CLOCKS, 0);
        delay_us(1);
        self.control(core, !CLOCKS, before);
        self.nodes(core, true)?;
        self.control(core, !CLOCKS, during);
        on();
        self.control(core, CLOCKS, 0);
        self.nodes(core, false)?;
        self.control(core, !CLOCKS, after);
        on();
        self.control(core, FORCE_CLOCK, 0);
        Ok(())
    }

    /// The processor halted, the radio's core reset.
    fn halt(&self) -> Result<()> {
        let arm = self.core(proto::CORE_ARM)?;
        if arm.control == 0 {
            return Err(String::from("the processor has no control word"));
        }
        let halted = self.core_read(arm.control) & HALT;
        self.reset(arm, halted, HALT, HALT)?;
        self.reset(self.core(proto::CORE_WIFI)?, WIFI_PHY_RESET | WIFI_PHY_CLOCK, WIFI_PHY_CLOCK, WIFI_PHY_CLOCK)
    }

    /// The function level reset, with the configuration kept.
    fn function_reset(&self) -> Result<()> {
        let mut at = pcie::config_read(0x34) & 0xFC;
        for _ in 0..16 {
            if at < 0x40 || pcie::config_read(at) & 0xFF == 0x10 {
                break;
            }
            at = pcie::config_read(at) >> 8 & 0xFC;
        }
        if at < 0x40 || pcie::config_read(at) & 0xFF != 0x10 {
            return Err(String::from("no PCIe capability"));
        }
        if pcie::config_read(at + 4) & 1 << 28 == 0 {
            return Err(String::from("no function level reset"));
        }
        let kept = [COMMAND, 0x0C, BAR0, 0x14, 0x18, 0x1C, 0x20, 0x24, at + 0x10];
        let values = kept.map(pcie::config_read);
        let control = pcie::config_read(at + 8) & 0xFFFF; // the upper half is status
        pcie::config_write(at + 8, control | 1 << 15);
        delay_us(70_000);
        pcie::config_write(at + 8, control);
        let mut v = 0;
        let done = wait_for(10_000, || {
            v = pcie::config_read(SUBSYSTEM);
            v & IN_RESET == 0
        });
        if !done {
            return Err(format!("the function level reset does not end ({v:#010x})"));
        }
        for (i, r) in kept.iter().enumerate().skip(1) {
            pcie::config_write(*r, values[i]);
        }
        pcie::config_write(COMMAND, values[0] & 0xFFFF);
        Ok(())
    }

    fn ram_size(&self) -> Result<u32> {
        let memory = self.core(proto::CORE_MEMORY)?.clone();
        if memory.wrapper != 0 && self.core_read(memory.wrapper + NODE_RESET) & 1 != 0 {
            self.reset(&memory, 0, 0, 0)?;
        }
        let info = self.core_read(memory.base);
        let (rom, ram) = if memory.rev >= 12 {
            (info >> 24, info >> 16 & 0xFF)
        } else {
            (info >> 5 & 0x1F, info & 0x1F)
        };
        let mut size = 0;
        for bank in rom..rom + ram {
            self.core_write(memory.base + 0x10, bank);
            size += ((self.core_read(memory.base + 0x40) & 0x7F) + 1) * 8192;
        }
        say(&format!("memory: {rom} ROM and {ram} RAM banks, {} KiB of RAM", size / 1024));
        if info == u32::MAX || !(0x10_0000..=0x100_0000).contains(&size) {
            return Err(format!("{size:#x} bytes of RAM ({info:#010x}) make no sense"));
        }
        Ok(size)
    }

    fn to_halted(&mut self) -> Result<()> {
        crate::zuma_s2mpu::confine().map(|t| say(&t))?;
        pcie::open()?;
        let id = pcie::config_read(0);
        if id != ID {
            return Err(format!("not the chip gen knows ({id:#010x})"));
        }
        self.place_windows()?;
        self.domains()?;
        let chip = self.core_read(CHIPCOMMON);
        say(&format!("chip {:#06x} revision {}, bus type {}", chip & 0xFFFF, chip >> 16 & 0xF, chip >> 28));
        if chip >> 28 != 6 {
            return Err(String::from("not the bus gen knows"));
        }
        let list = self.core_read(CORE_LIST);
        self.cores = proto::scan_cores(list, |a| self.core_read(a))?;
        for c in &self.cores {
            say(&format!("core {:#05x} rev {:2}: {:#010x}, wrapper {:#010x}, control {:#010x}, {} nodes", c.id, c.rev, c.base, c.wrapper, c.control, c.nodes.len()));
        }
        self.halt()?;
        self.function_reset()?;
        self.domains()?;
        self.write(MAILBOX, self.read(MAILBOX));
        self.halt()?;
        self.ram = Ram { base: RAM_BASE, size: self.ram_size()? };
        // The size of BAR 2 only holds once this is written back.
        self.write(INDIRECT_ADDR, 0x4E0);
        let v = self.read(INDIRECT_DATA);
        self.write(INDIRECT_DATA, v);
        self.stage = Stage::Halted;
        Ok(())
    }

    // --- the firmware ---

    fn load(&self) -> Result<()> {
        let firmware = &self.files[0];
        let settings = proto::pack_settings(&self.files[1])?;
        let mut seed = vec![0; 256];
        crate::entropy::fill(&mut seed)?;
        seed.extend_from_slice(&0x100u32.to_le_bytes());
        seed.extend_from_slice(&0xFEED_C0DEu32.to_le_bytes());
        let end = self.ram.base + self.ram.size;
        if firmware.len() < 0x1000 || firmware.len() + settings.len() + seed.len() > self.ram.size as usize {
            return Err(String::from("the firmware does not fit the chip's RAM, or there is none"));
        }
        self.memory_write(self.ram.base, firmware);
        self.memory_write(end - settings.len() as u32, &settings);
        self.memory_write(end - (settings.len() + seed.len()) as u32, &seed);
        if self.differs(self.ram.base, firmware) || self.differs(end - settings.len() as u32, &settings) {
            return Err(String::from("the chip's RAM does not hold what was written"));
        }
        say(&format!("{} bytes of firmware and {} of settings loaded and read back", firmware.len(), settings.len()));
        Ok(())
    }

    fn run(&self) -> Result<Shared> {
        let last = self.ram.base + self.ram.size - 4;
        let before = self.memory_word(last);
        self.memory_write(0, &self.files[0][..4]);
        let arm = self.core(proto::CORE_ARM)?;
        self.control(arm, HALT, 0);
        let start = crate::zuma::counter();
        let mut v = 0;
        let up = wait_for(5_000_000, || {
            delay_us(1_000);
            v = self.read(MAILBOX);
            v != 0 && v != u32::MAX
        });
        let ms = (crate::zuma::counter() - start) * 1000 / crate::zuma::frequency();
        if !up {
            return Err(format!("the firmware does not start (mailbox {v:#x}, last word {:#010x}, before {before:#010x})", self.memory_word(last)));
        }
        self.write(MAILBOX, v);
        let addr = self.memory_word(last);
        say(&format!("the firmware is up after {ms} ms (mailbox {v:#x}), shared area at {addr:#x}"));
        if addr == before || addr % 4 != 0 || !self.ram.holds(addr, proto::SHARED_WORDS as u32 * 4) {
            return Err(format!("the shared area's address makes no sense ({addr:#010x})"));
        }
        let mut words = [0; proto::SHARED_WORDS];
        self.memory_read(addr, &mut words);
        say(&format!("shared area: flags {:#010x}, second {:#010x}", words[0], words[20]));
        let shared = Shared::parse(&self.ram, addr, &words)?;
        let status = self.memory_word(shared.status);
        if status & 0xFFFF != 0x0201 {
            return Err(format!("the firmware's own start is not done ({status:#x})"));
        }
        Ok(shared)
    }

    fn set_up_rings(&mut self, shared: Shared) -> Result<()> {
        let mut words = [0; proto::RING_INFO_WORDS];
        self.memory_read(shared.rings, &mut words);
        let info = RingInfo::parse(&self.ram, &words)?;
        let index = shared.index_size();
        let (offsets, bytes) = info.index_offsets(index);
        assert!(INDICES + bytes <= SCRATCH);
        say(&format!("{} rings to the chip, {} from it, {index}-byte indices", info.to_chip, info.from_chip));
        for (i, o) in offsets.iter().enumerate() {
            self.memory_write(shared.rings + 20 + i as u32 * 8, &((INDICES + o) as u64).to_le_bytes());
        }
        for (i, (items, size)) in proto::RINGS.iter().enumerate() {
            let at = info.table + i as u32 * 16;
            self.memory_write(at + 4, &(*items as u32 | (*size as u32) << 16).to_le_bytes());
            self.memory_write(at + 8, &(RINGS[i] as u64).to_le_bytes());
        }
        self.memory_write(shared.addr + 52, &8u32.to_le_bytes());
        self.memory_write(shared.addr + 56, &(SCRATCH as u64).to_le_bytes());
        // One byte, at +133: no host memory for the chip's own use.
        let v = self.memory_word(shared.addr + 132);
        self.memory_write(shared.addr + 132, &(v & !0xFF00).to_le_bytes());
        self.memory_write(shared.addr + 84, &shared.abilities().to_le_bytes());

        self.link = Some(Link {
            shared,
            index,
            offsets,
            out: [Outgoing::new(proto::RINGS[0].0), Outgoing::new(proto::RINGS[1].0)],
            inc: [2, 3, 4].map(|i| Incoming::new(proto::RINGS[i].0)),
            events: Posted::new(1, CONTROL_BUFFERS),
            replies: Posted::new(1 + CONTROL_BUFFERS as u32, CONTROL_BUFFERS),
            receive: Posted::new(1 + 2 * CONTROL_BUFFERS as u32, RECEIVE_BUFFERS.min(shared.receive_buffers as usize)),
            transaction: 0,
            heard: Vec::new(),
            flow: Flow::None,
            flow_out: Outgoing::new(proto::FLOW.1),
            sent: Posted::new(FIRST_SENT, SEND_BUFFERS),
            handshake: VecDeque::new(),
            frames: VecDeque::new(),
            marks: Vec::new(),
        });
        dsb();
        self.write(if shared.second_doorbells() { SECOND_DOORBELL_READY } else { DOORBELL_READY }, 0x1234_5678);

        let link = self.link.as_mut().expect("just set");
        for (id, place) in link.receive.ids() {
            link.post_receive(id, place)?;
        }
        for (id, place) in link.events.ids() {
            link.post_control(true, id, place)?;
        }
        for (id, place) in link.replies.ids() {
            link.post_control(false, id, place)?;
        }
        self.ring();
        Ok(())
    }

    fn ring(&self) {
        dsb();
        let second = self.link.as_ref().is_some_and(|l| l.shared.second_doorbells());
        self.write(if second { SECOND_DOORBELL } else { DOORBELL }, 1);
    }

    /// Everything the chip has sent since; the reply to the command under
    /// way, if it is among it.
    fn look(&mut self) -> Result<Option<(i16, Vec<u8>)>> {
        let link = self.link.as_mut().ok_or("no firmware runs")?;
        let mut reply = None;
        let mut posted = false;
        for i in 0..link.inc.len() {
            // Not without end, should the chip keep sending.
            for _ in 0..256 {
                let Some(words) = link.receive(i)? else { break };
                match proto::message(&words) {
                    Message::Reply { id, status, len, transaction, .. } => {
                        let place = link.replies.take(id)?;
                        if len as usize > CONTROL_BUFFER {
                            return Err(String::from("a reply longer than its buffer"));
                        }
                        if transaction == link.transaction {
                            reply = Some((status, pool_read(REPLIES + place * CONTROL_BUFFER, len as usize)));
                        }
                        link.post_control(false, id, place)?;
                        posted = true;
                    }
                    Message::Event { id, len } => {
                        let place = link.events.take(id)?;
                        if len as usize > CONTROL_BUFFER {
                            return Err(String::from("an event longer than its buffer"));
                        }
                        let event = proto::event(&pool_read(EVENTS + place * CONTROL_BUFFER, len as usize));
                        link.heard.extend(event.filter(|_| link.heard.len() < 256));
                        link.post_control(true, id, place)?;
                        posted = true;
                    }
                    Message::Received { id, offset, len, marks } => {
                        let place = link.receive.take(id)?;
                        let (offset, len) = (offset as usize, len as usize);
                        if offset + len > RECEIVE_BUFFER {
                            return Err(String::from("a frame longer than its buffer"));
                        }
                        // Without a network nothing is expected.
                        if let (Some(network), 14..=crate::nic::MAX_FRAME) = (&self.network, len) {
                            let frame = pool_read(RECEIVE + place * RECEIVE_BUFFER + offset, len);
                            let what = match (frame[12..14] == ETHERTYPE.to_be_bytes(), network.joined) {
                                (true, false) => "handshake before the keys",
                                (true, true) => "handshake under the keys",
                                (false, false) => "data before the keys",
                                (false, true) => "data",
                            };
                            match link.marks.iter().position(|m| m.0 == what && m.1 == marks) {
                                Some(i) => link.marks[i].2 += 1,
                                None if link.marks.len() < 32 => link.marks.push((what, marks, 1)),
                                None => {}
                            }
                            if frame[12..14] == ETHERTYPE.to_be_bytes() {
                                if frame[6..12] == network.access_point && link.handshake.len() < 16 {
                                    link.handshake.push_back(frame);
                                }
                            } else if network.joined && link.frames.len() < WAITING_FRAMES {
                                link.frames.push_back(frame);
                            }
                        }
                        link.post_receive(id, place)?;
                        posted = true;
                    }
                    Message::Sent { id, .. } => {
                        link.sent.take(id)?;
                    }
                    Message::FlowReady { ring, status } if ring == proto::FLOW.0 => {
                        // Refused: there is no ring, and asking for its end
                        // would stop the firmware from answering at all.
                        link.flow = if status == 0 { Flow::Ready } else { Flow::None };
                    }
                    Message::FlowGone { ring, .. } if ring == proto::FLOW.0 => link.flow = Flow::None,
                    // Deep sleep: allowed.
                    Message::Mailbox(w) if w & 2 != 0 => {
                        link.send_control(|sequence| proto::mailbox(2, sequence))?;
                        posted = true;
                    }
                    Message::Mailbox(w) if w & 1 << 28 != 0 => return Err(String::from("the firmware stopped")),
                    Message::Refused { status } => return Err(format!("the firmware refuses a message ({status})")),
                    Message::FlowReady { .. } | Message::FlowGone { .. } | Message::Mailbox(_) | Message::Other(_) => {}
                }
            }
        }
        if posted {
            self.ring();
        }
        Ok(reply)
    }

    /// Run a command; the answer is at most `output` bytes.
    fn ask(&mut self, number: u32, input: &[u8], output: usize) -> Result<Vec<u8>> {
        if input.len() > COMMAND_INPUT || output > CONTROL_BUFFER {
            return Err(String::from("too much for one command"));
        }
        self.look()?;
        let link = self.link.as_mut().ok_or("no firmware runs")?;
        let len = input.len().max(output);
        // It may hold a key: no copy stays behind.
        let mut data = Zeroizing::new(Vec::with_capacity(COMMAND_INPUT));
        data.extend_from_slice(input);
        data.resize(len.min(COMMAND_INPUT), 0);
        pool_write(COMMAND_BUFFER, &data);
        link.transaction = link.transaction.wrapping_add(1);
        let transaction = link.transaction;
        link.send_control(|sequence| proto::command(number, transaction, COMMAND_BUFFER as u32, data.len() as u16, len as u16, sequence))?;
        self.ring();
        let end = crate::zuma::counter() + 2 * crate::zuma::frequency();
        loop {
            if let Some((status, mut answer)) = self.look()? {
                data.fill(0);
                pool_write(COMMAND_BUFFER, &data);
                if status != 0 {
                    return Err(format!("the firmware answers {status}"));
                }
                answer.truncate(output);
                return Ok(answer);
            }
            if crate::zuma::counter() > end {
                return Err(String::from("no answer from the firmware"));
            }
            delay_us(100);
        }
    }

    fn get(&mut self, name: &str, output: usize) -> Result<Vec<u8>> {
        self.ask(proto::GET_VARIABLE, &proto::variable(name, &[]), output).map_err(|e| format!("{name}: {e}"))
    }

    fn set(&mut self, name: &str, value: &[u8]) -> Result<()> {
        let input = Zeroizing::new(proto::variable(name, value));
        self.ask(proto::SET_VARIABLE, &input, 0).map(|_| ()).map_err(|e| format!("{name}: {e}"))
    }

    fn set_number(&mut self, name: &str, value: u32) -> Result<()> {
        self.set(name, &value.to_le_bytes())
    }

    fn order(&mut self, what: &str, number: u32, value: u32) -> Result<()> {
        self.ask(number, &value.to_le_bytes(), 0).map(|_| ()).map_err(|e| format!("{what}: {e}"))
    }

    fn to_running(&mut self) -> Result<()> {
        self.load()?;
        pcie::bus_master(true)?;
        let shared = self.run()?;
        self.set_up_rings(shared)?;
        let version = self.get("ver", 256)?;
        say(&format!("firmware: {}", proto::text(&version).trim()));
        let own = self.get("cur_etheraddr", 6)?;
        if own.len() != 6 {
            return Err(String::from("no hardware address"));
        }
        say(&format!("the chip's own address is {:02x}:{:02x}:{:02x}:xx:xx:xx", own[0], own[1], own[2]));
        // On the air gen shows a random one, as on Ethernet.
        let mut address = [0; 6];
        crate::entropy::fill(&mut address)?;
        address[0] = address[0] & 0xFC | 0x02;
        self.set("cur_etheraddr", &address)?;
        if self.get("cur_etheraddr", 6)? != address {
            return Err(String::from("the chip does not take a random address"));
        }
        self.address = address;
        say("a random address set");
        let abilities = self.get("cap", 2048)?;
        self.llc = proto::text(&abilities).split_whitespace().any(|a| a == "host_sfhllc");
        say(&format!("inner headers from the host: {}", self.llc));
        // What is allowed on the air, by country.
        for (i, name) in [(2, "clmload"), (3, "txcapload")] {
            let file = core::mem::take(&mut self.files[i]);
            let result = proto::pieces(&file).try_for_each(|piece| self.set(name, &piece));
            self.files[i] = file;
            result?;
        }
        let rules = self.get("clmver", 256)?;
        say(&format!("rules: {}", proto::text(&rules).trim().replace('\n', ", ")));
        self.set("country", &COUNTRY).or_else(|e| {
            // The firmware's own choice is the narrow one for anywhere.
            say(&format!("{e}; the firmware's own rules stay"));
            Ok::<(), String>(())
        })?;
        let country = self.get("country", 12)?;
        say(&format!("country: {}", proto::text(&country)));
        self.set("event_msgs_ext", &proto::event_mask(&proto::EVENTS))?;
        self.order("infrastructure", proto::SET_INFRASTRUCTURE, 1)?;
        self.ask(proto::UP, &[], 0).map_err(|e| format!("up: {e}"))?;
        self.order("power saving off", proto::SET_POWER_SAVING, 0)?;
        self.stage = Stage::Running;
        Ok(())
    }

    /// Listen on every channel, sending nothing.
    fn scan(&mut self) -> Result<Vec<Heard>> {
        if self.stage != Stage::Running {
            return Err(String::from("the firmware does not run (`wifi start` first)"));
        }
        let version = self.get("scan_ver", 6)?;
        let version = match version[..] {
            [_, _, _, _, low, high] => u16::from_le_bytes([low, high]),
            _ => return Err(String::from("no scan version")),
        };
        self.link.as_mut().ok_or("no firmware runs")?.heard.clear();
        self.set("escan", &proto::passive_scan(version, 1)?)?;
        let end = crate::zuma::counter() + SCAN_SECONDS * crate::zuma::frequency();
        let mut found: Vec<Heard> = Vec::new();
        let mut odd = 0;
        loop {
            self.look()?;
            let events = core::mem::take(&mut self.link.as_mut().ok_or("no firmware runs")?.heard);
            for e in events.iter().filter(|e| e.code == proto::EVENT_SCAN) {
                if e.status != proto::STATUS_PARTIAL {
                    say(&format!("scan done (version {version}, status {}, {} networks, {odd} not understood)", e.status, found.len()));
                    self.places = found.iter().map(|f| (f.access_point, f.channel, f.band)).collect();
                    return if e.status == 0 { Ok(found) } else { Err(format!("the scan ends with status {}", e.status)) };
                }
                let Some(h) = proto::heard(&e.data) else {
                    odd += 1;
                    continue;
                };
                match found.iter().position(|f| f.access_point == h.access_point && f.band == h.band) {
                    Some(i) if found[i].signal < h.signal => found[i] = h,
                    None if found.len() < 256 => found.push(h),
                    _ => {}
                }
            }
            if crate::zuma::counter() > end {
                return Err(format!("the scan does not end ({} networks so far)", found.len()));
            }
            delay_us(1_000);
        }
    }

    fn link(&mut self) -> Result<&mut Link> {
        self.link.as_mut().ok_or(String::from("no firmware runs"))
    }

    /// Look until `ready`, for `ms` at most.
    fn wait(&mut self, ms: u64, mut ready: impl FnMut(&Link) -> bool) -> Result<bool> {
        let end = crate::zuma::counter() + ms * crate::zuma::frequency() / 1000;
        loop {
            self.look()?;
            if ready(self.link()?) {
                return Ok(true);
            }
            if crate::zuma::counter() > end {
                return Ok(false);
            }
            delay_us(100);
        }
    }

    /// Send a frame, if there is room: like any network, this one may drop.
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        if frame.len() > crate::nic::MAX_FRAME {
            return Ok(());
        }
        self.look()?;
        let llc = self.llc;
        let link = self.link()?;
        let (Flow::Ready, Some(data)) = (link.flow, proto::outgoing(frame, llc)) else { return Ok(()) };
        let Some((id, place)) = link.sent.free() else { return Ok(()) };
        let buffer = SEND + place * RECEIVE_BUFFER;
        pool_write(buffer, &data);
        let ring = proto::FLOW.0 as usize;
        let read = link.index_read(1, ring);
        let (slot, _) = link.flow_out.next(read)?;
        let message = proto::send_frame(id, frame, llc, buffer as u32, data.len() as u16, 0).ok_or("a frame without a header")?;
        for (i, w) in message.iter().enumerate() {
            pool_w32(FLOW + slot as usize * proto::FLOW.2 as usize + i * 4, *w);
        }
        link.sent.give(place);
        link.index_write(0, ring, link.flow_out.write);
        self.ring();
        Ok(())
    }

    /// Leave the network, if gen is on one or tried to be.
    fn leave(&mut self) -> Result<()> {
        if let Some(network) = self.network.take() {
            let mut value = [0; 12];
            value[0] = 3; // "leaving"
            value[4..10].copy_from_slice(&network.access_point);
            // Refused when the network is gone already.
            let _ = self.ask(proto::LEAVE, &value, 0);
        }
        if self.link()?.flow != Flow::None {
            self.link()?.send_control(proto::delete_flow)?;
            self.ring();
            if !self.wait(1000, |l| l.flow == Flow::None)? {
                return Err(String::from("the ring for frames to send does not go away"));
            }
        }
        // What the old network still says is not about the next one.
        self.wait(50, |_| false)?;
        let link = self.link()?;
        link.heard.clear();
        link.handshake.clear();
        link.frames.clear();
        Ok(())
    }

    fn join(&mut self, found: &crate::wifi::Found, choice: &Choice, password: &[u8]) -> Result<()> {
        if self.stage != Stage::Running {
            return Err(String::from("the firmware does not run"));
        }
        let auth = match choice.akm {
            Akm::Psk => 0x80,
            Akm::PskSha256 => 0x8000,
            Akm::Sae => return Err(String::from("WPA3 is not there yet")),
        };
        let (_, channel, band) = *self.places.iter().find(|p| p.0 == found.access_point && p.1 == found.channel).ok_or("search again first")?;
        let pmk = gen_wifi::crypto::password_key(password, &found.ssid).map_err(|e| e.to_string())?;
        let mut nonce = [0; 32];
        crate::entropy::fill(&mut nonce)?;
        self.leave()?;
        let announced = found.rsn.as_deref().unwrap_or_default();
        self.network = Some(Network {
            access_point: found.access_point,
            handshake: Handshake::new(choice.clone(), announced, pmk, found.access_point, self.address, nonce),
            joined: false,
        });
        let result = self.associate(found, choice, auth, channel, band).and_then(|_| self.shake_hands());
        if result.is_err() {
            let _ = self.leave();
        }
        result
    }

    fn associate(&mut self, found: &crate::wifi::Found, choice: &Choice, auth: u32, channel: u16, band: u8) -> Result<()> {
        self.set_number("sup_wpa", 0)?; // the handshake is gen's
        self.set("wpaie", &choice.element)?;
        self.set_number("auth", 0)?;
        self.set_number("wsec", 4)?; // AES
        // The capabilities in gen's element say what it promises.
        let required = choice.element.get(20).is_some_and(|c| c & 0x40 != 0);
        self.set_number("mfp", if required { 2 } else { choice.pmf as u32 })?;
        self.set_number("wpa_auth", auth)?;
        // The handshake's first frames come unencrypted.
        let _ = self.set_number("wsec_restrict", 0);
        let to = proto::join(&found.ssid, &found.access_point, channel, band)?;
        self.ask(proto::JOIN, &to, 0).map_err(|e| format!("join: {e}"))?;
        let end = crate::zuma::counter() + JOIN_SECONDS * crate::zuma::frequency();
        loop {
            self.look()?;
            for e in core::mem::take(&mut self.link()?.heard) {
                match e.code {
                    proto::EVENT_JOINED if e.status == 0 => {
                        say("join: the access point takes gen");
                        let (peer, own) = (found.access_point, self.address);
                        let link = self.link()?;
                        link.flow_out = Outgoing::new(proto::FLOW.1);
                        link.index_write(0, proto::FLOW.0 as usize, 0);
                        link.index_write(1, proto::FLOW.0 as usize, 0);
                        link.flow = Flow::Asked;
                        link.send_control(|sequence| proto::create_flow(&peer, &own, FLOW as u32, sequence))?;
                        self.ring();
                        return if self.wait(1000, |l| l.flow != Flow::Asked)? && self.link()?.flow == Flow::Ready {
                            say("join: the ring for frames is ready");
                            Ok(())
                        } else { Err(String::from("no ring for frames to send")) };
                    }
                    proto::EVENT_JOINED => return Err(format!("the access point does not answer or refuses (status {}, reason {})", e.status, e.reason)),
                    _ if e.lost() => return Err(format!("the access point turns gen away (status {}, reason {})", e.status, e.reason)),
                    _ => {}
                }
            }
            if crate::zuma::counter() > end {
                return Err(String::from("the access point does not answer"));
            }
            delay_us(100);
        }
    }

    /// Prove to each other that both know the password.
    fn shake_hands(&mut self) -> Result<()> {
        let end = crate::zuma::counter() + JOIN_SECONDS * crate::zuma::frequency();
        let mut trouble = "the access point does not start the handshake";
        loop {
            self.look()?;
            if let Some(e) = self.handshake_frames()? {
                trouble = e;
            }
            if self.network.as_ref().is_some_and(|n| n.joined) {
                return Ok(());
            }
            if core::mem::take(&mut self.link()?.heard).iter().any(proto::Event::lost) {
                return Err(String::from("the access point ends the handshake: is the password right?"));
            }
            if crate::zuma::counter() > end {
                return Err(String::from(trouble));
            }
            delay_us(100);
        }
    }

    /// Answer what came of the handshake, and install the keys it gives.
    /// Returns what was wrong with a frame that changed nothing.
    fn handshake_frames(&mut self) -> Result<Option<&'static str>> {
        let mut trouble = None;
        while let Some(frame) = self.link()?.handshake.pop_front() {
            let Some(network) = self.network.as_mut() else { break };
            let step = match network.handshake.receive(&frame[14..]) {
                Ok(step) => step,
                Err(e) => {
                    trouble = Some(e.0);
                    continue;
                }
            };
            let peer = network.access_point;
            say("handshake: a frame from the access point is good");
            if !step.reply.is_empty() {
                trouble = Some("the access point does not go on: is the password right?");
                let reply = [&peer[..], &self.address, &ETHERTYPE.to_be_bytes(), &step.reply].concat();
                self.send(&reply)?;
                // The access point expects it under the keys before these.
                if !self.wait(500, |l| l.sent.none_held())? {
                    return Err(String::from("a frame of the handshake is not sent"));
                }
                say("handshake: answered");
            }
            if let Some(k) = &step.keys.pairwise {
                self.set("wsec_key", &*Zeroizing::new(proto::key(0, k, Some(&peer), None)))?;
                say("handshake: the key for gen alone is in place");
            }
            for k in [&step.keys.group, &step.keys.management].into_iter().flatten() {
                self.set("wsec_key", &*Zeroizing::new(proto::key(k.index, &k.key, None, Some(&k.counter))))?;
                say("handshake: a key for everyone is in place");
            }
            if step.joined && !self.network.as_ref().is_some_and(|n| n.joined) {
                self.ask(proto::AUTHORIZE, &peer, 0).map_err(|e| format!("authorize: {e}"))?;
                if let Some(n) = self.network.as_mut() {
                    n.joined = true;
                }
                // From here on nobody nearby may slip in a frame of their
                // own. Not a reason to fail: what gen sends is TLS anyway.
                match self.restrict(true) {
                    Ok(v) => say(&format!("unencrypted frames: wsec_restrict is {v}")),
                    Err(e) => say(&format!("unencrypted frames may come through: {e}")),
                }
            }
        }
        Ok(trouble)
    }

    /// Have the firmware drop frames that come unencrypted, or take them.
    /// Returns what it says afterwards.
    fn restrict(&mut self, on: bool) -> Result<u32> {
        self.set_number("wsec_restrict", on as u32)?;
        self.get("wsec_restrict", 4)?.try_into().map(u32::from_le_bytes).map_err(|_| String::from("wsec_restrict: a short answer"))
    }

    /// What the network needs while gen does other things.
    fn keep(&mut self) {
        if self.stage != Stage::Running {
            return;
        }
        let result = self.look().and_then(|_| self.handshake_frames()).and_then(|_| {
            let heard = core::mem::take(&mut self.link()?.heard);
            if self.network.is_some() && heard.iter().any(proto::Event::lost) {
                say("the network is gone");
                self.leave()?;
            }
            Ok(())
        });
        if let Err(e) = result {
            self.fail(&e);
        }
    }

    /// The end of the firmware's own log.
    fn log(&self) -> Result<String> {
        if self.stage == Stage::Running {
            return Err(String::from("the firmware's log may name networks now, so it stays closed"));
        }
        let shared = &self.link.as_ref().ok_or("no firmware runs")?.shared;
        if !self.ram.holds(shared.console, proto::CONSOLE_BYTES) || shared.console % 4 != 0 {
            return Err(String::from("the firmware has no log"));
        }
        let mut words = [0; 5];
        self.memory_read(shared.console, &mut words);
        let (buffer, size, at) = proto::console(&self.ram, &words)?;
        let from = buffer & !3;
        let mut data = vec![0u32; ((buffer - from + size) as usize).div_ceil(4)];
        if !self.ram.holds(from, data.len() as u32 * 4) {
            return Err(String::from("the firmware's log is not in the chip's RAM"));
        }
        self.memory_read(from, &mut data);
        let bytes: Vec<u8> = data.iter().flat_map(|w| w.to_le_bytes()).skip((buffer - from) as usize).take(size as usize).collect();
        let (new, old) = bytes.split_at(at as usize);
        Ok(proto::text(&[old, new].concat()))
    }

    /// Up to `target`; whatever fails on the way stops the chip's access to
    /// memory and is final.
    fn up(&mut self, target: Stage) -> Result<()> {
        if self.stage == Stage::Broken {
            return Err(String::from("an earlier step failed; restart the phone first"));
        }
        let result: Result<()> = (|| {
            if self.stage == Stage::Off {
                self.to_halted()?;
            }
            if target == Stage::Running && self.stage == Stage::Halted {
                self.to_running()?;
            }
            Ok(())
        })();
        if let Err(e) = &result {
            self.fail(e);
        }
        result
    }

    fn fail(&mut self, e: &str) {
        say(&format!("failed: {e}"));
        if let Some((stream, fault)) = crate::zuma_s2mpu::take_fault() {
            say(&format!("denied: {} at {:#x}, stream {stream}", if fault.write { "write" } else { "read" }, fault.pa));
        }
        if let Ok(log) = self.log() {
            say(&format!("the firmware's log:\n{log}"));
        }
        self.stage = Stage::Broken;
        self.network = None;
        let _ = pcie::bus_master(false);
    }
}

impl Link {
    fn index_at(&self, array: usize, ring: usize) -> usize {
        INDICES + self.offsets[array] + ring * self.index
    }

    fn index_read(&self, array: usize, ring: usize) -> u32 {
        let at = self.index_at(array, ring);
        // SAFETY: an index in the pool, aligned to its size.
        unsafe { if self.index == 2 { (at as *const u16).read_volatile() as u32 } else { (at as *const u32).read_volatile() } }
    }

    fn index_write(&self, array: usize, ring: usize, v: u16) {
        let at = self.index_at(array, ring);
        dsb();
        // SAFETY: as in `index_read`.
        unsafe { if self.index == 2 { (at as *mut u16).write_volatile(v) } else { (at as *mut u32).write_volatile(v as u32) } }
    }

    fn send<const N: usize>(&mut self, ring: usize, message: impl FnOnce(u8) -> [u32; N]) -> Result<()> {
        assert!(N * 4 == proto::RINGS[ring].1 as usize);
        let read = self.index_read(1, ring);
        let (slot, sequence) = self.out[ring].next(read)?;
        for (i, w) in message(sequence).iter().enumerate() {
            pool_w32(RINGS[ring] + slot as usize * N * 4 + i * 4, *w);
        }
        self.index_write(0, ring, self.out[ring].write);
        Ok(())
    }

    fn send_control(&mut self, message: impl FnOnce(u8) -> [u32; 10]) -> Result<()> {
        self.send(0, message)
    }

    fn post_control(&mut self, event: bool, id: u32, place: usize) -> Result<()> {
        let buffer = if event { EVENTS } else { REPLIES } + place * CONTROL_BUFFER;
        self.send_control(|sequence| proto::post_control(event, id, buffer as u32, CONTROL_BUFFER as u16, sequence))?;
        if event { &mut self.events } else { &mut self.replies }.give(place);
        Ok(())
    }

    fn post_receive(&mut self, id: u32, place: usize) -> Result<()> {
        let buffer = RECEIVE + place * RECEIVE_BUFFER;
        self.send(1, |sequence| proto::post_receive(id, buffer as u32, RECEIVE_BUFFER as u16, sequence))?;
        self.receive.give(place);
        Ok(())
    }

    /// The next message on ring `i` of those from the chip.
    fn receive(&mut self, i: usize) -> Result<Option<Vec<u32>>> {
        if !self.inc[i].waiting(self.index_read(2, i))? {
            return Ok(None);
        }
        let (check, ring) = (self.shared.check(), self.inc[i]);
        let size = proto::RINGS[proto::TO_CHIP + i].1 as usize;
        let at = RINGS[proto::TO_CHIP + i] + ring.read as usize * size;
        let mut words = vec![0; size / 4];
        let whole = wait_for(10_000, || {
            for (k, w) in words.iter_mut().enumerate() {
                *w = pool_r32(at + k * 4);
            }
            ring.arrived(check, &words)
        });
        if !whole {
            return Err(format!("a message from the chip never arrives whole ({:#010x})", words[0]));
        }
        self.inc[i].advance();
        self.index_write(3, i, self.inc[i].read);
        Ok(Some(words))
    }
}

/// `wifi load NAME BYTES`: one of the chip's files, as the stream's input.
pub struct Load {
    file: usize,
    left: usize,
}

impl Load {
    pub fn new(name: &str, bytes: u64) -> Option<Load> {
        let file = FILES.iter().position(|f| *f == name)?;
        if bytes == 0 || bytes > MAX_FILE as u64 {
            return None;
        }
        wifi().files[file] = Vec::with_capacity(bytes as usize);
        Some(Load { file, left: bytes as usize })
    }
}

impl crate::adb_proto::Stream for Load {
    fn next(&mut self, _max: usize) -> Option<Vec<u8>> {
        if self.left == 0 { None } else { Some(Vec::new()) }
    }

    fn write(&mut self, data: &[u8]) {
        let data = &data[..data.len().min(self.left)];
        wifi().files[self.file].extend_from_slice(data);
        self.left -= data.len();
    }
}

/// Before the chip is switched off: make its firmware stop in a way that
/// lets another one start later, if it says it knows how.
pub fn let_go() {
    let w = wifi();
    let Some(link) = w.link.take() else { return };
    if link.shared.flags2 & 1 << 18 != 0 && pcie::alive() {
        w.write(TRAP_DOORBELL, 0xDEAD_0002);
        delay_us(100_000);
    }
    w.stage = Stage::Broken;
}

/// Called whenever gen is idle.
pub fn idle() {
    wifi().keep();
}

/// The chip as gen's Wi-Fi screen sees it.
struct Radio;

impl crate::wifi::Radio for Radio {
    /// One pass (5 s) misses networks, so two.
    fn scan(&mut self) -> Result<Vec<crate::wifi::Found>> {
        let mut all: Vec<Heard> = Vec::new();
        for _ in 0..2 {
            for h in wifi().scan()? {
                match all.iter().position(|a| a.access_point == h.access_point && a.band == h.band) {
                    Some(i) if all[i].signal < h.signal => all[i] = h,
                    Some(_) => {}
                    None => all.push(h),
                }
            }
        }
        wifi().places = all.iter().map(|h| (h.access_point, h.channel, h.band)).collect();
        Ok(all
            .into_iter()
            .map(|h| crate::wifi::Found { ssid: h.ssid, access_point: h.access_point, channel: h.channel, signal: h.signal, rsn: h.rsn })
            .collect())
    }

    fn ways(&self) -> &[Akm] {
        &[Akm::Psk]
    }

    fn join(&mut self, network: &crate::wifi::Found, choice: &Choice, password: &[u8]) -> Result<()> {
        wifi().join(network, choice, password)?;
        crate::net::renew();
        Ok(())
    }

    fn connected(&self) -> bool {
        wifi().network.as_ref().is_some_and(|n| n.joined)
    }
}

/// The chip as gen's network card.
struct Card;

impl crate::nic::Nic for Card {
    fn receive(&mut self) -> Option<Vec<u8>> {
        wifi().keep();
        wifi().link.as_mut()?.frames.pop_front()
    }

    fn send(&mut self, frame: &[u8]) {
        let w = wifi();
        if self.connected() {
            if let Err(e) = w.send(frame) {
                w.fail(&e);
            }
        }
    }

    fn connected(&self) -> bool {
        wifi().network.as_ref().is_some_and(|n| n.joined)
    }

    fn address(&self) -> Option<[u8; 6]> {
        Some(wifi().address)
    }

    fn idle(&mut self) {
        crate::debug_bridge::service();
    }
}

/// `wifi clear | cores | start | scan | state | log`.
pub fn command(args: &[&str]) -> String {
    let w = wifi();
    let result = match args {
        ["clear"] => {
            w.files = [const { Vec::new() }; 4];
            Ok(String::from("ok"))
        }
        ["cores"] => w.up(Stage::Halted).map(|_| String::from("the chip is halted; its cores are in dmesg")),
        ["start"] => w.up(Stage::Running).map(|_| {
            if !crate::wifi::available() {
                crate::wifi::attach(Box::new(Radio));
                crate::net::add(Box::new(Card));
            }
            String::from("the firmware runs; see dmesg")
        }),
        // Counts only: names and addresses of networks stay on the phone.
        ["scan"] => w.scan().map(|found| {
            let bands = [2, 5, 6].map(|band| {
                let signals: Vec<i8> = found.iter().filter(|f| f.band == band).map(|f| f.signal).collect();
                match (signals.iter().min(), signals.iter().max()) {
                    (Some(low), Some(high)) => format!("{band} GHz: {}, {low} to {high} dBm", signals.len()),
                    _ => format!("{band} GHz: 0"),
                }
            });
            format!("{} access points\n{}", found.len(), bands.join("\n"))
        }),
        // To undo it without another join, should it drop too much.
        ["restrict", v @ ("0" | "1")] => w.restrict(*v == "1").map(|v| format!("wsec_restrict is {v}")),
        // The radio's power saving: 0 never sleeps, 1 sleeps between
        // beacons, 2 stays up a while after traffic.
        ["pm"] => w.ask(proto::GET_POWER_SAVING, &[0; 4], 4).map(|v| format!("power saving {v:?}")),
        ["pm", v @ ("0" | "1" | "2")] => {
            let mode = u32::from(v.as_bytes()[0] - b'0');
            w.order("power saving", proto::SET_POWER_SAVING, mode).map(|_| format!("power saving {mode}"))
        }
        // What the chip says of the frames it received, without the frames.
        ["marks"] => w.link().map(|l| {
            let lines: Vec<String> =
                l.marks.iter().map(|(what, m, n)| format!("{n} {what}: flags {:#x}, status {:#x} {:#x}", m[0], m[1], m[2])).collect();
            lines.join("\n")
        }),
        ["log"] => w.log(),
        ["state"] => Ok(format!(
            "{:?}, link {}\nfiles: {}",
            w.stage,
            if pcie::alive() { "up" } else { "down" },
            FILES.iter().zip(&w.files).map(|(n, f)| format!("{n} {} {}", f.len(), crate::registry::to_hex(&sha2::Sha256::digest(f)))).collect::<Vec<_>>().join(", ")
        )),
        _ => return String::from("wifi clear | cores | start | scan | state | marks | restrict 0|1 | pm [0|1|2] | log"),
    };
    result.unwrap_or_else(|e| format!("wifi: {e}"))
}
