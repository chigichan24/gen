//! What gen says to the Pixel 8's audio processor (the AoC, "always-on
//! compute") and what it makes of the answers: the firmware file's headers,
//! the address map its memory unit gets, the parameters it boots with, and
//! the queues and rings in shared memory. No registers here, so the host
//! build tests it (`verify/`); `zuma_aoc.rs` has the hardware.
//!
//! The formats are Google's, as the drivers in linux-omamobile and
//! linux-omarchy-mobile use them; the code is gen's own. The AoC writes the
//! shared memory whenever it likes, so everything read from it is checked
//! against the size of that memory before it is used as an address.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

type Result<T> = core::result::Result<T, String>;

/// The signed header in front of the image, which the GSA checks.
pub const HEADER: usize = 4096;
/// Where the AoC sees the start of its memory.
pub const AOC_BASE: u32 = 0x9800_0000;

fn word(data: &[u8], at: usize) -> Result<u32> {
    match data.get(at..at + 4) {
        Some(b) => Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        None => Err(String::from("the firmware file is cut short")),
    }
}

/// A range of the AoC's addresses and the memory or registers behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub from: u32,
    pub to: u64,
    pub size: u32,
}

/// What gen needs to know of a firmware file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub version: String,
    pub windows: Vec<Window>,
    /// Where the image is loaded, by its own header.
    pub load: u32,
    /// Where the memory shared with gen begins, from the load address.
    pub shared: u32,
    /// The table of commands the firmware knows, from the image's start.
    pub commands: (u32, u32),
}

/// Read the header and the start of the image (its first `HEADER` bytes and
/// at least 0x70 more).
pub fn image(file: &[u8]) -> Result<Image> {
    // Signature and key, 512 bytes each, then the signed part.
    const SIGNED: usize = 1024;
    const CONFIG: usize = SIGNED + 32 + 64 + 32 + 256;
    if word(file, SIGNED)? != u32::from_le_bytes(*b"AOC\0") || word(file, SIGNED + 4)? != 2 {
        return Err(String::from("not a signed AoC image of the second generation"));
    }
    let load = word(file, CONFIG + 4)?;
    let size = word(file, CONFIG + 8)?;
    let table = word(file, CONFIG + 20)?;
    let (at, bytes) = ((table & 0xFFFF) as usize, (table >> 16) as usize);
    if bytes == 0 || bytes % 8 != 0 || bytes > 16 * 8 || CONFIG + at + bytes > HEADER {
        return Err(format!("the image's address map is odd: {bytes} bytes at {at:#x}"));
    }
    let mut windows = Vec::new();
    for i in 0..bytes / 8 {
        let at = CONFIG + at + 8 * i;
        let v = word(file, at)? as u64 | (word(file, at + 4)? as u64) << 32;
        windows.push(Window {
            from: ((v & 0xF_FFFF) << 12) as u32,
            to: (v >> 20 & 0xFF_FFFF) << 12,
            size: ((v >> 44 & 0xF_FFFF) << 12) as u32,
        });
    }
    if word(file, HEADER)? != 0xAABB_CCDD {
        return Err(String::from("the image does not start as AoC images do"));
    }
    let shared = word(file, HEADER + 12)?;
    if shared != size || shared % 4096 != 0 {
        return Err(format!("the image says {shared:#x} and its header {size:#x} for its size"));
    }
    let name = file.get(HEADER + 48..HEADER + 112).ok_or("the firmware file is cut short")?;
    let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
    Ok(Image {
        version: name.iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '?' }).collect(),
        windows,
        load,
        shared,
        commands: (word(file, HEADER + 32)?, word(file, HEADER + 36)?),
    })
}

// ------------------------------------------------- the AoC's memory unit

/// Entries of the first level: one for each MiB of 32-bit addresses (the
/// unit wants a table for 64 GiB).
pub const LEVEL1: usize = 65536;
/// Entries of a second level table: one for each 4 KiB of its MiB.
pub const LEVEL2: usize = 256;
const MIB: u32 = 1 << 20;
const PAGE: u32 = 4096;

/// The tables that let the AoC reach `windows` and nothing else, for a
/// Samsung System MMU of version 9: the first level's entries that are not
/// zero, and the second level tables, table n at `level2 + n * PAGE`.
pub fn tables(windows: &[Window], level2: u64) -> Result<(Vec<(usize, u32)>, Vec<Vec<u32>>)> {
    let mut first: Vec<(usize, u32)> = Vec::new();
    let mut second: Vec<Vec<u32>> = Vec::new();
    for w in windows {
        let end = w.from as u64 + w.size as u64;
        if w.size == 0 || end > 1 << 32 || w.to + w.size as u64 > 1 << 36 {
            return Err(format!("a window the unit cannot map: {w:x?}"));
        }
        let aligned = |a: u32| w.from % a == 0 && w.to % a as u64 == 0 && w.size % a == 0;
        if !aligned(PAGE) {
            return Err(format!("a window that is not whole pages: {w:x?}"));
        }
        let step = if aligned(MIB) { MIB } else { PAGE };
        for off in (0..w.size).step_by(step as usize) {
            let from = w.from + off;
            let base = ((w.to + off as u64) >> 4) as u32;
            let index = (from / MIB) as usize;
            let entry = first.iter().find(|e| e.0 == index).map(|e| e.1);
            if step == MIB {
                if entry.is_some() {
                    return Err(format!("two windows at {from:#x}"));
                }
                first.push((index, base | 0b10 | 1 << 4 | 1 << 5)); // a section, read and write
                continue;
            }
            let table = match entry {
                None => {
                    let at = level2 + second.len() as u64 * PAGE as u64;
                    first.push((index, (at >> 4) as u32 | 0b01));
                    second.push(vec![0; LEVEL2]);
                    second.len() - 1
                }
                Some(e) if e & 0b11 == 0b01 => ((((e & !0x3F) as u64) << 4) - level2) as usize / PAGE as usize,
                Some(_) => return Err(format!("two windows at {from:#x}")),
            };
            let page = (from % MIB / PAGE) as usize;
            if second[table][page] != 0 {
                return Err(format!("two windows at {from:#x}"));
            }
            second[table][page] = base | 0b10 | 1 << 2 | 1 << 3; // a page, read and write
        }
    }
    Ok((first, second))
}

/// Where an AoC address leads through `tables`, as the unit walks them.
#[cfg(test)]
pub fn walk(first: &[(usize, u32)], second: &[Vec<u32>], level2: u64, from: u32) -> Option<u64> {
    let e = first.iter().find(|e| e.0 == (from / MIB) as usize)?.1;
    if e & 0b11 == 0b10 {
        return Some((((e & !0xFFFF) as u64) << 4) + (from % MIB) as u64);
    }
    let table = ((((e & !0x3F) as u64) << 4) - level2) as usize / PAGE as usize;
    let e = second[table][(from % MIB / PAGE) as usize];
    (e != 0).then(|| (((e & !0xFF) as u64) << 4) + (from % PAGE) as u64)
}

// ---------------------------------------------------------- starting it

/// What the firmware is told about the phone, left for it at the start of
/// the shared memory.
pub struct Phone {
    pub board: u32,
    pub board_revision: u32,
    pub chip_product: u32,
    pub chip_revision: u32,
    pub chip_type: u32,
    /// Its memory as gen sees it.
    pub memory: u32,
    pub memory_size: u32,
    pub seed: u32,
}

pub fn parameters(p: &Phone) -> Vec<u32> {
    // The top of its memory: room for sensors, playback and capture.
    let top = AOC_BASE + p.memory_size;
    const SENSORS: u32 = 4 << 20;
    const PLAYBACK: u32 = 16 << 10;
    const CAPTURE: u32 = 64 << 10;
    let items = [
        (0x1001, p.board),
        (0x1002, p.board_revision),
        (0x1003, 0), // its static memory was not repaired
        (0x1005, p.memory),
        (0x1006, p.memory_size),
        (0x1007, top - SENSORS),
        (0x1008, SENSORS),
        (0x100C, top - SENSORS - PLAYBACK),
        (0x100D, PLAYBACK),
        (0x100E, top - SENSORS - PLAYBACK - CAPTURE),
        (0x100F, CAPTURE),
        (0x1009, 0), // choose its own voltage
        (0x100A, 0), // may use its low power mode
        (0x100B, 0), // no log on a serial port
        (0x1010, 0), // no ultrasound
        (0x1011, p.seed),
        (0x1012, p.chip_revision),
        (0x1013, p.chip_type),
        (0x1014, 0), // which GNSS chip: the phone's device tree does not say
        (0x1015, 0),
        (0x1016, p.chip_product),
        (0x1017, 0), // which Wi-Fi chip: likewise
    ];
    let mut words = vec![0x0A0C_DA7A, items.len() as u32, 12 + 12 * items.len() as u32];
    for (key, value) in items {
        words.extend([key, 4, value]);
    }
    words
}

// ------------------------------------------------------ shared memory

/// The memory gen and the AoC share, in 32-bit words at byte offsets. An
/// offset outside it is the implementation's to refuse.
pub trait Memory {
    /// Bytes.
    fn size(&self) -> u32;
    fn read(&self, at: u32) -> u32;
    fn write(&mut self, at: u32, value: u32);
    /// Everything before is seen by the AoC before anything after.
    fn barrier(&self);
}

/// The first word once the firmware runs.
pub const RUNNING: u32 = 0xA0C0_0A0C;
const NAME: u32 = 32;
const SERVICE: u32 = NAME + 4 + 2 * 28;
const MAX_SERVICES: u32 = 256;

/// One direction of a service: a queue of `slots` messages of up to `size`
/// bytes, or a ring of `size` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    /// Where its counters are.
    at: u32,
    pub offset: u32,
    pub size: u32,
    pub slots: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub ring: bool,
    /// Which of the 48 doorbells it uses.
    pub doorbell: u32,
    /// From the AoC to gen, and from gen to the AoC.
    pub up: Region,
    pub down: Region,
}

fn text(m: &impl Memory, at: u32, len: u32) -> String {
    let bytes = (0..len / 4).flat_map(|i| m.read(at + 4 * i).to_le_bytes());
    bytes.take_while(|&b| b != 0).map(|b| if b.is_ascii_graphic() { b as char } else { '?' }).collect()
}

/// The firmware's version, and the services it offers.
pub fn services(m: &impl Memory) -> Result<(String, Vec<Service>)> {
    if m.read(0) != RUNNING {
        return Err(format!("the firmware is not running ({:#x})", m.read(0)));
    }
    let (count, each, first) = (m.read(24), m.read(28), m.read(32));
    let end = first as u64 + count as u64 * each as u64;
    if count == 0 || count > MAX_SERVICES || each < SERVICE || each % 4 != 0 || first % 4 != 0 || end > m.size() as u64 {
        return Err(format!("the firmware's list of services is odd: {count} of {each} bytes at {first:#x}"));
    }
    let region = |at: u32| {
        let r = Region { at, offset: m.read(at), size: m.read(at + 4), slots: m.read(at + 8) };
        let bytes = r.size as u64 * r.slots as u64;
        // One that is not used is all zero.
        let good = r.offset % 4 == 0 && r.size % 4 == 0 && r.offset as u64 + bytes <= m.size() as u64;
        if good { r } else { Region { size: 0, slots: 0, ..r } }
    };
    let list = (0..count)
        .map(|i| {
            let at = first + i * each;
            let flags = m.read(at + NAME);
            Service {
                name: text(m, at, NAME),
                ring: flags >> 16 & 7 == 1,
                doorbell: flags >> 19 & 0x1F,
                up: region(at + NAME + 4),
                down: region(at + NAME + 4 + 28),
            }
        })
        .collect();
    Ok((text(m, 36, 48), list))
}

impl Region {
    fn written(&self, m: &impl Memory) -> u32 {
        m.read(self.at + 12)
    }

    fn taken(&self, m: &impl Memory) -> u32 {
        m.read(self.at + 16)
    }

    /// Put a message in the queue; false if there is no room.
    pub fn send(&self, m: &mut impl Memory, message: &[u8]) -> bool {
        let (written, taken) = (self.written(m), self.taken(m));
        if self.slots == 0 || message.len() + 8 > self.size as usize || written.wrapping_sub(taken) >= self.slots {
            return false;
        }
        let at = self.offset + self.size * (written % self.slots);
        m.write(at, message.len() as u32);
        m.write(at + 4, 0);
        for (i, c) in message.chunks(4).enumerate() {
            let mut w = [0; 4];
            w[..c.len()].copy_from_slice(c);
            m.write(at + 8 + 4 * i as u32, u32::from_le_bytes(w));
        }
        m.barrier();
        m.write(self.at + 12, written.wrapping_add(1));
        true
    }

    /// The next message in the queue.
    pub fn receive(&self, m: &mut impl Memory) -> Option<Vec<u8>> {
        let (written, taken) = (self.written(m), self.taken(m));
        if self.slots == 0 || self.size < 8 || written == taken {
            return None;
        }
        m.barrier();
        let at = self.offset + self.size * (taken % self.slots);
        let len = (m.read(at) & 0xFFFF).min(self.size - 8);
        let mut out: Vec<u8> = (0..len.div_ceil(4)).flat_map(|i| m.read(at + 8 + 4 * i).to_le_bytes()).collect();
        out.truncate(len as usize);
        m.barrier();
        m.write(self.at + 16, taken.wrapping_add(1));
        Some(out)
    }

    /// Take up to `most` words of sound out of the ring, and say how many
    /// were lost because gen came too late.
    pub fn take(&self, m: &mut impl Memory, most: usize) -> (Vec<u32>, u32) {
        let (written, mut taken) = (self.written(m), self.taken(m));
        let mut at = m.read(self.at + 24);
        if self.size == 0 || at >= self.size || at % 4 != 0 {
            return (Vec::new(), 0);
        }
        let mut ready = written.wrapping_sub(taken);
        let mut lost = 0;
        if ready > self.size {
            // The oldest is being written over: leave half a ring.
            lost = (ready - self.size / 2) & !3;
            taken = taken.wrapping_add(lost);
            at = ((at as u64 + lost as u64) % self.size as u64) as u32;
            ready -= lost;
        }
        m.barrier();
        let words = (ready / 4).min(most as u32);
        let mut out = Vec::with_capacity(words as usize);
        for _ in 0..words {
            out.push(m.read(self.offset + at));
            at = if at + 4 >= self.size { 0 } else { at + 4 };
        }
        m.barrier();
        m.write(self.at + 16, taken.wrapping_add(4 * words));
        m.write(self.at + 24, at);
        (out, lost / 4)
    }

    /// Forget what is in the ring.
    pub fn empty(&self, m: &mut impl Memory) {
        let (written, taken) = (self.written(m), self.taken(m));
        let at = m.read(self.at + 24);
        if self.size > 0 {
            let at = (at as u64 + written.wrapping_sub(taken) as u64) % self.size as u64;
            m.write(self.at + 16, written);
            m.write(self.at + 24, at as u32);
        }
    }

    pub fn state(&self, m: &impl Memory) -> String {
        let (written, taken) = (self.written(m), self.taken(m));
        format!("{} x {} bytes at {:#x}, written {written}, taken {taken}", self.slots, self.size, self.offset)
    }
}

// ------------------------------------------------------ audio commands

/// The service that takes commands about the microphones, and the ring
/// their sound arrives in.
pub const CONTROL: &str = "audio_input_control";
pub const SOUND: &str = "audio_capture0";
/// How the sound arrives: one channel of 32-bit samples, `HZ` a second.
pub const HZ: u32 = 48_000;
/// The number Google's driver gives this recording, by its place among the
/// sound card's devices.
const RECORDING: u8 = 8;
const PERIOD: u32 = HZ / 50 * 4;

/// A command, and how the firmware's table of commands names it: a firmware
/// that does not have the name would read the bytes differently.
pub struct Command {
    pub id: u16,
    pub name: u128,
    body: Vec<u8>,
}

impl Command {
    /// The bytes on the queue; `count` tells commands apart.
    pub fn bytes(&self, count: u8) -> Vec<u8> {
        let len = (8 + self.body.len()) as u16;
        let mut out = vec![0, count];
        out.extend(len.to_le_bytes());
        out.extend(self.id.to_le_bytes());
        out.extend([0, 0]);
        out.extend(&self.body);
        out
    }

    /// Does the firmware whose table is `known` have it?
    pub fn known(&self, known: &[u8]) -> bool {
        known.chunks_exact(16).any(|n| n == self.name.to_be_bytes())
    }
}

/// Set one value of a part of the firmware's sound path.
fn set(block: u8, component: u8, key: u32, value: u32) -> Command {
    let mut body = vec![block, component];
    body.extend(key.to_le_bytes());
    body.extend(value.to_le_bytes());
    Command { id: 233, name: 0x4a1ee581b64d2d1e3cf701413475a850, body }
}

/// Which microphone, on its own.
fn only(microphone: u8) -> [u8; 4] {
    [microphone, 0xFF, 0xFF, 0xFF]
}

/// Everything from silence to sound, in the order Google's driver sends it.
/// `gain` is in dB, and applied by the firmware.
pub fn start(microphone: u8, gain: i32) -> Vec<Command> {
    let mut format = vec![1, 3, 5, 1, 0]; // one channel, 32 bits, 48 kHz, integers
    format.push(1 << microphone);
    format.extend([10, 4]); // 4 periods of 10 ms
    format.extend(only(microphone));
    format.extend([5, 0]); // 48 kHz again; no processing
    let mut buffer = vec![RECORDING];
    buffer.extend((4 * PERIOD).to_le_bytes());
    buffer.extend(PERIOD.to_le_bytes());
    vec![
        set(136, 30, 16, gain as u32),
        Command { id: 224, name: 0xf0b64ed4024e019884bc797a3a4f183d, body: format },
        Command { id: 359, name: 0xed6fa32eebf27ab2f9f86303a7507896, body: buffer },
        set(139, 0, 0, u32::from_le_bytes(only(microphone))),
        Command { id: 208, name: 0x7db51beda9ec3f72045bcf088eff0458, body: vec![1] }, // from the microphones
        Command { id: 319, name: 0xb045a51ff156eace07a40be17d62bd57, body: vec![0] },
        Command { id: 293, name: 0xeb4ca3ecc1e61d8abbdc79671dc0edbb, body: Vec::new() },
    ]
}

/// The microphones off.
pub fn stop() -> Command {
    Command { id: 209, name: 0x0a8194454e7909aac5003be176e82091, body: Vec::new() }
}

/// Does `answer` say that the command `id` was done? It may carry another
/// command's number: the firmware hands some on under one of its own (224
/// comes back as 103). The queue is empty before each command, so the
/// answer is to that one.
pub fn done(id: u16, answer: &[u8]) -> Result<()> {
    if answer.len() < 8 {
        return Err(format!("command {id}: refused ({answer:02x?})"));
    }
    let said = u16::from_le_bytes([answer[4], answer[5]]);
    let reply = i16::from_le_bytes([answer[6], answer[7]]);
    if reply < 0 {
        return Err(format!("command {id}: answer {reply} (as command {said})"));
    }
    Ok(())
}

// ------------------------------------------------------------- sound

/// 48 kHz to the 16 kHz that gen hears in: a low pass, and one sample of
/// three.
pub struct Slower {
    filter: [f32; TAPS],
    past: Vec<f32>,
}

const TAPS: usize = 63;

impl Slower {
    pub fn new() -> Slower {
        // A sinc that ends at 7.4 kHz under a Blackman window: 0.1 dB down
        // at 6 kHz, 60 dB at 9.5 kHz.
        let mut filter = [0.0; TAPS];
        let middle = (TAPS / 2) as f32;
        let pi = core::f32::consts::PI;
        for (i, f) in filter.iter_mut().enumerate() {
            let x = i as f32 - middle;
            let cut = 2.0 * 7400.0 / HZ as f32;
            let sinc = if x == 0.0 { cut } else { libm::sinf(pi * cut * x) / (pi * x) };
            let turn = 2.0 * pi * i as f32 / (TAPS - 1) as f32;
            *f = sinc * (0.42 - 0.5 * libm::cosf(turn) + 0.08 * libm::cosf(2.0 * turn));
        }
        let sum: f32 = filter.iter().sum();
        filter.iter_mut().for_each(|f| *f /= sum);
        Slower { filter, past: vec![0.0; TAPS - 1] }
    }

    /// The next 32-bit samples.
    pub fn push(&mut self, sound: &[u32]) -> Vec<i16> {
        self.past.extend(sound.iter().map(|&s| s as i32 as f32 / 65536.0));
        let ready = (self.past.len() + 1).saturating_sub(TAPS) / 3;
        let out = (0..ready)
            .map(|i| {
                let near = &self.past[3 * i..3 * i + TAPS];
                let s: f32 = near.iter().zip(&self.filter).map(|(a, b)| a * b).sum();
                libm::roundf(s).clamp(-32768.0, 32767.0) as i16
            })
            .collect();
        self.past.drain(..3 * ready);
        out
    }
}
