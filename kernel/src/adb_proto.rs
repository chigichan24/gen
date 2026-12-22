//! The device side of the Android Debug Bridge wire protocol, as pure code
//! (no hardware access), so the host can test it (`verify`).
//!
//! gen's debug bridge (`debug_bridge.rs`, docs/debug-bridge.md) speaks this
//! protocol so that the stock `adb` client drives gen the way it drives an
//! Android phone: `adb exec-out screencap -p`, `adb shell input tap X Y`.
//! The same packets run over any byte pipe: a TCP connection
//! (`adb connect`, used on QEMU) or a USB bulk endpoint pair.
//!
//! A packet is a 24-byte header of six little-endian u32s (command, arg0,
//! arg1, data length, data checksum, command ^ 0xffffffff) and then the
//! data. The host sends CNXN; the device answers CNXN with its banner (no
//! AUTH: like a phone with `ro.adb.secure=0`). The host then OPENs a
//! stream per service ("shell:CMD", "exec:CMD"); the device answers OKAY,
//! sends the output as WRTE packets, one at a time, each acknowledged by
//! an OKAY, and ends with CLSE.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

pub const CNXN: u32 = 0x4e58_4e43;
pub const OPEN: u32 = 0x4e45_504f;
pub const OKAY: u32 = 0x5941_4b4f;
pub const WRTE: u32 = 0x4554_5257;
pub const CLSE: u32 = 0x4553_4c43;

/// Protocol version that lets either side skip the data checksum; gen
/// still fills it in for older hosts.
pub const VERSION: u32 = 0x0100_0001;
/// The most data gen accepts or sends in one packet.
pub const MAX_PAYLOAD: usize = 256 * 1024;
/// Packets announcing more data than this are treated as garbage.
const MAX_ACCEPTED: usize = 1024 * 1024;
pub const HEADER_LEN: usize = 24;

#[derive(Debug, PartialEq, Eq)]
pub struct Packet {
    pub command: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub data: Vec<u8>,
}

pub fn checksum(data: &[u8]) -> u32 {
    data.iter().fold(0u32, |s, &b| s.wrapping_add(b as u32))
}

pub fn encode(command: u32, arg0: u32, arg1: u32, data: &[u8], out: &mut Vec<u8>) {
    for word in [command, arg0, arg1, data.len() as u32, checksum(data), !command] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(data);
}

/// Splits a byte stream into packets.
#[derive(Default)]
pub struct Parser {
    buf: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    /// The header's magic does not match its command, or it announces
    /// too much data: the stream is out of step. The parser drops what
    /// it holds; the host reconnects.
    Garbage,
}

impl Parser {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn next(&mut self) -> Result<Option<Packet>, ParseError> {
        if self.buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let word = |i: usize| u32::from_le_bytes([self.buf[4 * i], self.buf[4 * i + 1], self.buf[4 * i + 2], self.buf[4 * i + 3]]);
        let (command, arg0, arg1, len, magic) = (word(0), word(1), word(2), word(3) as usize, word(5));
        if magic != !command || len > MAX_ACCEPTED {
            self.buf.clear();
            return Err(ParseError::Garbage);
        }
        if self.buf.len() < HEADER_LEN + len {
            return Ok(None);
        }
        let data = self.buf[HEADER_LEN..HEADER_LEN + len].to_vec();
        self.buf.drain(..HEADER_LEN + len);
        Ok(Some(Packet { command, arg0, arg1, data }))
    }
}

/// The output of one service, produced as the host takes it.
pub trait Stream {
    /// Up to `max` more bytes: `Some(empty)` if none are ready yet, `None`
    /// at the end.
    fn next(&mut self, max: usize) -> Option<Vec<u8>>;

    /// Bytes the host wrote to the stream (most services take none).
    fn write(&mut self, _data: &[u8]) {}
}

/// A finished output held in memory.
pub struct Bytes {
    data: Vec<u8>,
    at: usize,
}

impl Bytes {
    pub fn new(data: Vec<u8>) -> Bytes {
        Bytes { data, at: 0 }
    }
}

impl Stream for Bytes {
    fn next(&mut self, max: usize) -> Option<Vec<u8>> {
        if self.at >= self.data.len() {
            return None;
        }
        let end = (self.at + max).min(self.data.len());
        let chunk = self.data[self.at..end].to_vec();
        self.at = end;
        Some(chunk)
    }
}

/// What the device offers: given a service name such as "shell:dmesg",
/// a stream of its output, or `None` to refuse it.
pub trait Services {
    fn open(&mut self, service: &str) -> Option<Box<dyn Stream>>;
}

struct Open {
    local: u32,
    remote: u32,
    stream: Box<dyn Stream>,
    /// A WRTE was sent and the host has not acknowledged it yet.
    waiting: bool,
}

/// One connection to a host.
pub struct Session {
    parser: Parser,
    streams: Vec<Open>,
    next_id: u32,
    max_payload: usize,
    connected: bool,
    banner: String,
}

impl Session {
    /// `banner` is what follows "device::" in the CNXN answer, such as
    /// "ro.product.name=gen;ro.product.model=gen;ro.product.device=virt;".
    pub fn new(banner: &str) -> Session {
        let mut b = String::from("device::");
        b.push_str(banner);
        Session { parser: Parser::default(), streams: Vec::new(), next_id: 1, max_payload: MAX_PAYLOAD, connected: false, banner: b }
    }

    /// Announce the device unasked.
    pub fn hello(&mut self, out: &mut Vec<u8>) {
        self.streams.clear();
        self.connected = true;
        encode(CNXN, VERSION, MAX_PAYLOAD as u32, self.banner.as_bytes(), out);
    }

    /// Is a stream in the middle of sending (waiting for the host's OKAY)?
    /// A stream that stays open with nothing to say, such as the model
    /// link, is not busy.
    pub fn busy(&self) -> bool {
        self.streams.iter().any(|s| s.waiting)
    }

    /// Forget the host: the connection below started over.
    pub fn reset(&mut self) {
        self.parser = Parser::default();
        self.streams.clear();
        self.connected = false;
    }

    /// Is something amiss if the host says nothing for long? A packet that
    /// stopped half way, or a host that never said hello.
    #[cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]
    pub fn waiting_for_host(&self) -> bool {
        self.receiving() || !self.connected
    }

    /// Has a packet from the host arrived in part?
    pub fn receiving(&self) -> bool {
        !self.parser.buf.is_empty()
    }

    /// Take bytes from the host; answers go to `out`.
    pub fn receive(&mut self, bytes: &[u8], services: &mut dyn Services, out: &mut Vec<u8>) {
        self.parser.push(bytes);
        loop {
            match self.parser.next() {
                Ok(Some(p)) => self.handle(p, services, out),
                Ok(None) => break,
                Err(ParseError::Garbage) => {
                    self.streams.clear();
                    self.connected = false;
                    break;
                }
            }
        }
        self.pump(out);
    }

    fn handle(&mut self, p: Packet, services: &mut dyn Services, out: &mut Vec<u8>) {
        match p.command {
            CNXN => {
                // A new host, or the same one starting over.
                self.streams.clear();
                self.connected = true;
                self.max_payload = (p.arg1 as usize).clamp(4096, MAX_PAYLOAD);
                encode(CNXN, VERSION, MAX_PAYLOAD as u32, self.banner.as_bytes(), out);
            }
            // A host that thinks it is connected, to a device that has
            // restarted since: announce the new session, and the host
            // drops its old streams and carries on.
            _ if !self.connected => self.hello(out),
            OPEN => {
                let name = p.data.split(|&b| b == 0).next().unwrap_or(&[]);
                let name = String::from_utf8_lossy(name);
                match services.open(&name) {
                    Some(stream) => {
                        let local = self.next_id;
                        self.next_id = self.next_id.wrapping_add(1).max(1);
                        encode(OKAY, local, p.arg0, &[], out);
                        self.streams.push(Open { local, remote: p.arg0, stream, waiting: false });
                    }
                    None => encode(CLSE, 0, p.arg0, &[], out),
                }
            }
            OKAY => {
                if let Some(s) = self.streams.iter_mut().find(|s| s.local == p.arg1) {
                    s.waiting = false;
                }
            }
            WRTE => {
                // Input to a stream; every WRTE must be acknowledged.
                if let Some(s) = self.streams.iter_mut().find(|s| s.local == p.arg1) {
                    s.stream.write(&p.data);
                    encode(OKAY, p.arg1, p.arg0, &[], out);
                }
            }
            CLSE => {
                // The host is done with the stream (or gave up on it).
                if let Some(i) = self.streams.iter().position(|s| s.local == p.arg1) {
                    let s = self.streams.remove(i);
                    encode(CLSE, s.local, s.remote, &[], out);
                }
            }
            _ => {}
        }
    }

    /// Send the next piece of every stream the host is ready for.
    pub fn pump(&mut self, out: &mut Vec<u8>) {
        let max = self.max_payload;
        self.streams.retain_mut(|s| {
            if s.waiting {
                return true;
            }
            match s.stream.next(max) {
                Some(data) if data.is_empty() => true,
                Some(data) => {
                    encode(WRTE, s.local, s.remote, &data, out);
                    s.waiting = true;
                    true
                }
                None => {
                    encode(CLSE, s.local, s.remote, &[], out);
                    false
                }
            }
        });
    }
}

/// Split a shell command line into words: spaces separate, single or
/// double quotes group, as `adb shell` passes them through.
pub fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, ' ' | '\t' | '\n') => {
                if started {
                    words.push(core::mem::take(&mut word));
                    started = false;
                }
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// A number in decimal or with a 0x prefix (underscores allowed).
pub fn number(s: &str) -> Option<u64> {
    let s: String = s.chars().filter(|&c| c != '_').collect();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}
