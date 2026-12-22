//! What the Pixel 8's Wi-Fi chip (BCM4398) says and is told: the parts that
//! need no hardware, so that `verify/` can test them on a host.
//!
//! The chip's firmware is a stranger's program that parses frames from
//! strangers, so everything read from it is checked here before use: an
//! address must lie in the chip's own memory, an index in its ring, a
//! length in its buffer, a buffer number among those posted.
//!
//! Layouts and numbers are facts from Linux's brcmfmac with the changes of
//! omamobile/linux-omamobile#187 (docs/wifi.md says where each is).

use alloc::string::String;
use alloc::vec::Vec;

type Result<T> = core::result::Result<T, &'static str>;

/// What the chip's bus answers for a part that is off or not there.
const NOTHING: u32 = u32::MAX;

// --- the cores ---------------------------------------------------------------

pub const CORE_WIFI: u16 = 0x812;
pub const CORE_ARM: u16 = 0x847;
pub const CORE_MEMORY: u16 = 0x849;

/// One of a core's connections to the chip's network.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Node {
    pub addr: u32,
    apb: bool,
    /// Other cores use it too: never to be reset.
    pub shared: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Core {
    pub id: u16,
    pub rev: u8,
    /// Its registers.
    pub base: u32,
    /// The node that says whether the core is in reset; 0 if none.
    pub wrapper: u32,
    /// The word with its clock, reset and halt bits; 0 if none.
    pub control: u32,
    pub nodes: Vec<Node>,
}

/// The part of the chip's bus the cores and their lists are in.
const CORES: core::ops::Range<u32> = 0x1800_0000..0x1900_0000;
const LIST_BYTES: u32 = 0x1000;
const MAX_CORES: usize = 48;

/// Walk the chip's list of cores, which starts at `list`.
pub fn scan_cores(list: u32, mut read: impl FnMut(u32) -> u32) -> Result<Vec<Core>> {
    if !CORES.contains(&list) || list % 4 != 0 || CORES.end - list < 3 * LIST_BYTES {
        return Err("the list of cores is not where cores are");
    }
    let table = list & !0xFFF;
    let router = list & !0x1FFF;
    let end = list + LIST_BYTES;
    let mut at = list;
    let mut next = |read: &mut dyn FnMut(u32) -> u32| -> Result<u32> {
        if at >= end {
            return Err("the list of cores does not end");
        }
        at += 4;
        Ok(read(at - 4))
    };
    let mut cores: Vec<Core> = Vec::new();
    let mut first = next(&mut read)?;
    while first != NOTHING {
        if cores.len() == MAX_CORES {
            return Err("too many cores");
        }
        let mut second = next(&mut read)?;
        let in_table = second & (1 << 27) != 0;
        let info_at = (if in_table { table } else { router }) + (second & 0x1FFC);
        let info = read(info_at);
        let count = read(info_at + 4) >> 12 & 0xF;
        if info == NOTHING || count == 0 {
            return Err("a core without a description");
        }
        let id = (info & 0xFFF) as u16;
        let mut core = Core {
            id: if id < 0xFF { id | 0x800 } else { id },
            rev: (info >> 12) as u8,
            base: 0,
            wrapper: 0,
            control: if in_table { 0 } else { info_at + 8 },
            nodes: Vec::new(),
        };
        let bridge = info & (1 << 27) != 0;
        let mut more = 0;
        for i in 0..count {
            if i > 0 {
                first = next(&mut read)?;
                second = next(&mut read)?;
            }
            let bus = second >> 20 & 0xF;
            let host = second & (1 << 26) != 0;
            let node = Node { addr: first & !7, apb: !host && (2..=8).contains(&bus), shared: false };
            if node.addr != 0 && !CORES.contains(&node.addr) {
                return Err("a core's node is not where cores are");
            }
            if bus == 0 && core.wrapper == 0 {
                core.wrapper = node.addr;
            }
            more = second >> 28;
            core.nodes.push(node);
            if host {
                continue;
            }
            for range in 0..=(second >> 24 & 3) {
                let word = next(&mut read)?;
                if range == 0 && core.base == 0 && (node.apb || bridge) {
                    core.base = word & !0xFF;
                }
                let skip = if word & (1 << 5) != 0 { 3 } else { word >> 6 & 1 };
                for _ in 0..skip {
                    next(&mut read)?;
                }
            }
        }
        cores.push(core);
        if more == 0 {
            break;
        }
        first = next(&mut read)?;
    }
    for i in 0..cores.len() {
        for n in 0..cores[i].nodes.len() {
            let node = cores[i].nodes[n];
            let twice = cores.iter().enumerate().any(|(j, c)| j != i && c.nodes.iter().any(|o| o.apb && o.addr == node.addr));
            cores[i].nodes[n].shared = node.apb && twice;
        }
    }
    Ok(cores)
}

// --- the chip's memory -------------------------------------------------------

/// The chip's RAM, as the chip addresses it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ram {
    pub base: u32,
    pub size: u32,
}

impl Ram {
    /// Does all of `len` bytes at `addr` (not none) lie in it?
    pub fn holds(&self, addr: u32, len: u32) -> bool {
        let (from, to) = (addr as u64, addr as u64 + len as u64);
        len > 0 && from >= self.base as u64 && to <= self.base as u64 + self.size as u64
    }

    fn words(&self, addr: u32, len: u32) -> bool {
        addr % 4 == 0 && self.holds(addr, len)
    }
}

/// The settings file as the firmware wants it: `name=value` strings, each
/// ended by a zero, padded to a word, and a last word with the length.
pub fn pack_settings(text: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() + 32);
    let mut revision = false;
    for line in text.split(|&b| b == b'\n' || b == b'\r') {
        let line = line.split(|&b| b == b'#').next().unwrap_or(&[]).trim_ascii();
        if line.is_empty() || line.starts_with(b"RAW1") {
            continue;
        }
        let name = line.split(|&b| b == b'=').next().unwrap_or(&[]);
        if name.is_empty() || name.len() == line.len() || line.iter().any(|b| !(0x20..0x7F).contains(b)) {
            return Err("a line of the settings is not `name=value`");
        }
        revision |= name == b"boardrev";
        out.extend_from_slice(line);
        out.push(0);
    }
    if out.is_empty() {
        return Err("no settings");
    }
    if !revision {
        out.extend_from_slice(b"boardrev=0xff\0");
    }
    out.push(0); // the end of the list
    while out.len() % 4 != 0 {
        out.push(0);
    }
    let words = (out.len() / 4) as u32;
    if words > 0xFFFF {
        return Err("the settings are too long");
    }
    out.extend_from_slice(&(!words << 16 | words).to_le_bytes());
    Ok(out)
}

/// The area the firmware shares with the host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shared {
    pub addr: u32,
    pub flags: u32,
    pub flags2: u32,
    pub console: u32,
    pub receive_buffers: u16,
    pub data_offset: u32,
    pub rings: u32,
    pub status: u32,
}

pub const SHARED_WORDS: usize = 35;
const FLAG_INDICES_IN_HOST: u32 = 1 << 16;
const FLAG_SEQUENCE: u32 = 1 << 17;
const FLAG_CHECKSUM: u32 = 1 << 18;
const FLAG_SHORT_INDICES: u32 = 1 << 20;
const FLAG_MAILBOX_WORDS: u32 = 1 << 25;
const FLAG_HOST_READY: u32 = 1 << 28;
const FLAG_SECOND_DOORBELLS: u32 = 1 << 31;
pub const CONSOLE_BYTES: u32 = 20;

impl Shared {
    /// `words` is what the chip has at `addr`.
    pub fn parse(ram: &Ram, addr: u32, words: &[u32; SHARED_WORDS]) -> Result<Shared> {
        if !ram.words(addr, SHARED_WORDS as u32 * 4) {
            return Err("the shared area is not in the chip's RAM");
        }
        let s = Shared {
            addr,
            flags: words[0],
            flags2: words[20],
            console: words[5],
            receive_buffers: match (words[8] >> 16) as u16 {
                0 => 255,
                n => n,
            },
            data_offset: words[9],
            rings: words[12],
            status: words[32],
        };
        if s.flags & 0xFF != 9 {
            return Err("the shared area is not version 9");
        }
        if s.flags & FLAG_INDICES_IN_HOST == 0 || s.flags & FLAG_HOST_READY == 0 || s.flags & FLAG_MAILBOX_WORDS != 0 {
            return Err("the firmware wants a protocol gen does not speak");
        }
        if s.data_offset != 0 {
            return Err("the firmware puts something before its messages");
        }
        if !ram.words(s.rings, RING_INFO_WORDS as u32 * 4) || !ram.words(s.status, 4) {
            return Err("the shared area points out of the chip's RAM");
        }
        Ok(s)
    }

    /// Bytes an index takes.
    pub fn index_size(&self) -> usize {
        if self.flags & FLAG_SHORT_INDICES != 0 { 2 } else { 4 }
    }

    pub fn second_doorbells(&self) -> bool {
        self.flags & FLAG_SECOND_DOORBELLS != 0
    }

    pub fn check(&self) -> Check {
        Check { sequence: self.flags & (FLAG_SEQUENCE | FLAG_CHECKSUM) != 0, checksum: self.flags & FLAG_CHECKSUM != 0 }
    }

    /// What the host can do: this version, "host ready" comes, no wake
    /// line, do not stop on a request nobody answers.
    pub fn abilities(&self) -> u32 {
        9 | 0x400 | 0x1000 | 0x80_0000
    }
}

/// The firmware's log: where its buffer is and how much of it to read.
pub fn console(ram: &Ram, words: &[u32; 5]) -> Result<(u32, u32, u32)> {
    let (buffer, size, at) = (words[2], words[3], words[4]);
    if size > 0x1_0000 || !ram.holds(buffer, size) || at >= size {
        return Err("the firmware's log is not in the chip's RAM");
    }
    Ok((buffer, size, at))
}

pub const RING_INFO_WORDS: usize = 15;
/// The common rings: to the chip control and receive buffers, from it
/// control, sent and received.
pub const RINGS: [(u16, u16); 5] = [(64, 40), (1024, 32), (64, 24), (1024, 24), (1024, 40)];
pub const TO_CHIP: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RingInfo {
    /// The 16-byte entries of the common rings.
    pub table: u32,
    pub to_chip: u16,
    pub from_chip: u16,
}

impl RingInfo {
    pub fn parse(ram: &Ram, words: &[u32; RING_INFO_WORDS]) -> Result<RingInfo> {
        let flows = words[13] as u16;
        let r = RingInfo { table: words[0], to_chip: (words[13] >> 16) as u16, from_chip: words[14] as u16 };
        if flows == 0 || flows > 512 || (r.to_chip as usize) < flows as usize + TO_CHIP || r.to_chip > 1024 {
            return Err("the numbers of rings make no sense");
        }
        if (r.from_chip as usize) < RINGS.len() - TO_CHIP || r.from_chip > 1024 {
            return Err("the numbers of rings make no sense");
        }
        if !ram.words(r.table, RINGS.len() as u32 * 16) {
            return Err("the ring table is not in the chip's RAM");
        }
        Ok(r)
    }

    /// Where the four index arrays start in one block, and its size: to
    /// the chip written, read; from the chip written, read.
    pub fn index_offsets(&self, index: usize) -> ([usize; 4], usize) {
        let (to, from) = (self.to_chip as usize * index, self.from_chip as usize * index);
        // Eight bytes apart at least, so that each array starts on a word.
        let up = |n: usize| n.next_multiple_of(8);
        ([0, up(to), 2 * up(to), 2 * up(to) + up(from)], 2 * up(to) + 2 * up(from))
    }
}

// --- the rings ---------------------------------------------------------------

/// Sequence numbers go 1, 2, ... 252, 0, 1, ...
const SEQUENCE: u8 = 253;

fn following(sequence: u8) -> u8 {
    (sequence + 1) % SEQUENCE
}

/// A ring to the chip.
#[derive(Clone, Copy, Debug)]
pub struct Outgoing {
    items: u16,
    pub write: u16,
    sequence: u8,
}

impl Outgoing {
    pub const fn new(items: u16) -> Outgoing {
        Outgoing { items, write: 0, sequence: 1 }
    }

    /// The slot and the sequence number of the next message, if there is
    /// room given the chip's read index.
    pub fn next(&mut self, read: u32) -> Result<(u16, u8)> {
        if read >= self.items as u32 {
            return Err("the chip's read index is outside the ring");
        }
        let after = (self.write + 1) % self.items;
        if after as u32 == read {
            return Err("the ring to the chip is full");
        }
        let taken = (self.write, self.sequence);
        self.write = after;
        self.sequence = following(self.sequence);
        Ok(taken)
    }
}

/// How the firmware marks a message that has fully arrived.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Check {
    pub sequence: bool,
    pub checksum: bool,
}

/// A ring from the chip.
#[derive(Clone, Copy, Debug)]
pub struct Incoming {
    items: u16,
    pub read: u16,
    sequence: u8,
}

impl Incoming {
    pub const fn new(items: u16) -> Incoming {
        Incoming { items, read: 0, sequence: 1 }
    }

    /// Is there a message, given the chip's write index?
    pub fn waiting(&self, write: u32) -> Result<bool> {
        if write >= self.items as u32 {
            return Err("the chip's write index is outside the ring");
        }
        Ok(write != self.read as u32)
    }

    /// Has the message at `read`, copied to `words`, fully arrived?
    pub fn arrived(&self, check: Check, words: &[u32]) -> bool {
        (!check.sequence || words[0] >> 24 == self.sequence as u32)
            && (!check.checksum || words.iter().fold(0, |a, w| a ^ w) == 0)
    }

    pub fn advance(&mut self) {
        self.read = (self.read + 1) % self.items;
        self.sequence = following(self.sequence);
    }
}

const POST_REPLY: u32 = 0x0B;
const POST_EVENT: u32 = 0x0D;
const COMMAND: u32 = 0x09;
const POST_RECEIVE: u32 = 0x11;
const TO_CHIP_WORD: u32 = 0x23;

/// The number the firmware gives back with the command's acknowledgement.
const COMMAND_ID: u32 = 0xFFFE;

fn head(kind: u32, sequence: u8) -> u32 {
    kind | (sequence as u32) << 24
}

/// Give the chip buffer `id` for a command's reply, or for an event.
pub fn post_control(event: bool, id: u32, buffer: u32, len: u16, sequence: u8) -> [u32; 10] {
    [head(if event { POST_EVENT } else { POST_REPLY }, sequence), id, len as u32, 0, buffer, 0, 0, 0, 0, 0]
}

/// Give the chip buffer `id` for a received frame.
pub fn post_receive(id: u32, buffer: u32, len: u16, sequence: u8) -> [u32; 8] {
    [head(POST_RECEIVE, sequence), id, (len as u32) << 16, 0, 0, 0, buffer, 0]
}

/// Command `number` with `input` bytes at `buffer`, for up to `output`.
pub fn command(number: u32, transaction: u16, buffer: u32, input: u16, output: u16, sequence: u8) -> [u32; 10] {
    [head(COMMAND, sequence), COMMAND_ID, number, transaction as u32 | (input as u32) << 16, output as u32, 0, buffer, 0, 0, 0]
}

pub fn mailbox(word: u32, sequence: u8) -> [u32; 10] {
    [head(TO_CHIP_WORD, sequence), 0, word, 0, 0, 0, 0, 0, 0, 0]
}

/// The ring for frames to the access point: its number, entries, their size.
/// It is the first after the common rings to the chip.
pub const FLOW: (u16, u16, u16) = (TO_CHIP as u16, 512, 48);

/// Make the ring at `ring` carry frames from `own` to `peer`.
pub fn create_flow(peer: &[u8; 6], own: &[u8; 6], ring: u32, sequence: u8) -> [u32; 10] {
    let mut b = [0; 16];
    b[..6].copy_from_slice(peer);
    b[6..12].copy_from_slice(own);
    // 12: the kind of traffic (the ordinary one), 13: flags.
    b[14..].copy_from_slice(&FLOW.0.to_le_bytes());
    let w = |i: usize| le32(&b, i * 4).unwrap_or(0);
    [head(0x03, sequence), 0, w(0), w(1), w(2), w(3), 0, FLOW.1 as u32 | (FLOW.2 as u32) << 16, ring, 0]
}

pub fn delete_flow(sequence: u8) -> [u32; 10] {
    [head(0x05, sequence), 0, FLOW.0 as u32, 0, 0, 0, 0, 0, 0, 0]
}

/// A frame as its buffer has it: with the header the chip wants to find,
/// if it leaves that to the host (`llc`), else without the Ethernet header,
/// which travels in the message.
pub fn outgoing(frame: &[u8], llc: bool) -> Option<Vec<u8>> {
    let (addresses, rest) = frame.split_at_checked(12)?;
    let payload = rest.get(2..)?;
    if !llc {
        return Some(payload.into());
    }
    let mut v = Vec::with_capacity(frame.len() + 8);
    v.extend_from_slice(addresses);
    v.extend_from_slice(&u16::try_from(payload.len() + 8).ok()?.to_be_bytes());
    v.extend_from_slice(&[0xAA, 0xAA, 3, 0, 0, 0]);
    v.extend_from_slice(rest);
    Some(v)
}

/// Send `frame`, whose `outgoing` form is `len` bytes at `buffer`.
pub fn send_frame(id: u32, frame: &[u8], llc: bool, buffer: u32, len: u16, sequence: u8) -> Option<[u32; 12]> {
    let mut b = [0; 16];
    b[..14].copy_from_slice(frame.get(..14)?);
    b[14] = 1 | if llc { 0x10 } else { 0 }; // an Ethernet frame
    b[15] = 1; // in one piece
    let w = |i: usize| le32(&b, i * 4).unwrap_or(0);
    Some([head(0x0F, sequence), id, w(0), w(1), w(2), w(3), 0, 0, buffer, 0, (len as u32) << 16, 0])
}

/// A message from the chip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Message {
    /// A command is done; its answer is in buffer `id`.
    Reply { id: u32, status: i16, len: u16, transaction: u16, number: u32 },
    Event { id: u32, len: u16 },
    /// A frame of `len` bytes, `offset` into buffer `id`. `marks` are the
    /// message's flags and two words of receive status.
    Received { id: u32, offset: u16, len: u16, marks: [u32; 3] },
    /// The chip is done with sent frame `id`.
    Sent { id: u32, status: u16 },
    /// The ring for frames to send is there, or not.
    FlowReady { ring: u16, status: i16 },
    FlowGone { ring: u16, status: i16 },
    Mailbox(u32),
    /// The firmware refuses something.
    Refused { status: i16 },
    Other(u8),
}

pub fn message(words: &[u32]) -> Message {
    let status = words[2] as i16;
    match words[0] as u8 {
        0x01 | 0x02 => Message::Refused { status },
        0x0C => Message::Reply { id: words[1], status, len: words[3] as u16, transaction: (words[3] >> 16) as u16, number: words[4] },
        0x0E => Message::Event { id: words[1], len: words[3] as u16 },
        0x04 => Message::FlowReady { ring: (words[2] >> 16) as u16, status },
        0x06 => Message::FlowGone { ring: (words[2] >> 16) as u16, status },
        0x10 => Message::Sent { id: words[1], status: (words[3] >> 16) as u16 },
        0x12 => Message::Received {
            id: words[1],
            offset: words[4] as u16,
            len: (words[3] >> 16) as u16,
            marks: [words[4] >> 16, words.get(5).copied().unwrap_or(0), words.get(6).copied().unwrap_or(0)],
        },
        0x24 => Message::Mailbox(words[3]),
        other => Message::Other(other),
    }
}

/// Buffers the chip holds, by number: a number it gives back must be one
/// it was given, and it gives each back once.
pub struct Posted {
    first: u32,
    held: Vec<bool>,
}

impl Posted {
    pub fn new(first: u32, count: usize) -> Posted {
        let mut held = Vec::new();
        held.resize(count, false);
        Posted { first, held }
    }

    /// Numbers and places of the buffers.
    pub fn ids(&self) -> impl Iterator<Item = (u32, usize)> + use<> {
        let first = self.first;
        (0..self.held.len()).map(move |i| (first + i as u32, i))
    }

    pub fn give(&mut self, place: usize) {
        self.held[place] = true;
    }

    /// A buffer the chip does not hold.
    pub fn free(&self) -> Option<(u32, usize)> {
        self.ids().find(|(_, place)| !self.held[*place])
    }

    pub fn none_held(&self) -> bool {
        !self.held.contains(&true)
    }

    /// The place of buffer `id`, now the host's again.
    pub fn take(&mut self, id: u32) -> Result<usize> {
        let place = id.checked_sub(self.first).map_or(usize::MAX, |i| i as usize);
        match self.held.get_mut(place) {
            Some(held) if *held => {
                *held = false;
                Ok(place)
            }
            _ => Err("the chip gives back a buffer it does not hold"),
        }
    }
}

// --- commands ----------------------------------------------------------------

pub const GET_POWER_SAVING: u32 = 85;
pub const GET_VARIABLE: u32 = 262;
pub const SET_VARIABLE: u32 = 263;

/// The input of a command on the variable `name`: its name, a zero, `value`.
pub fn variable(name: &str, value: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(name.len() + 1 + value.len());
    v.extend_from_slice(name.as_bytes());
    v.push(0);
    v.extend_from_slice(value);
    v
}

const PIECE: usize = 1400;

/// A regulatory file in the pieces `clmload` and `txcapload` take.
pub fn pieces(file: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    let count = file.len().div_ceil(PIECE);
    file.chunks(PIECE).enumerate().map(move |(i, part)| {
        let flags = 0x1000 | if i == 0 { 2 } else { 0 } | if i + 1 == count { 4 } else { 0 };
        let mut v = Vec::with_capacity(12 + part.len());
        v.extend_from_slice(&(flags as u16).to_le_bytes());
        v.extend_from_slice(&2u16.to_le_bytes());
        v.extend_from_slice(&(part.len() as u32).to_le_bytes());
        v.extend_from_slice(&[0; 4]);
        v.extend_from_slice(part);
        v
    })
}

// --- events and scans --------------------------------------------------------

/// Commands with a number of their own.
pub const UP: u32 = 2;
/// 1: a network with access points.
pub const SET_INFRASTRUCTURE: u32 = 20;
pub const JOIN: u32 = 26;
pub const LEAVE: u32 = 52;
/// 0: the radio stays awake.
pub const SET_POWER_SAVING: u32 = 86;
/// The access point has proved itself: let traffic through.
pub const AUTHORIZE: u32 = 121;

/// How a join ends.
pub const EVENT_JOINED: u32 = 0;
pub const EVENT_DEAUTHENTICATED: u32 = 5;
pub const EVENT_DEAUTHENTICATED_BY: u32 = 6;
pub const EVENT_LEFT: u32 = 11;
pub const EVENT_LEFT_BY: u32 = 12;
/// Bit 0 of the flags: up.
pub const EVENT_LINK: u32 = 16;
pub const EVENT_SCAN: u32 = 69;
/// All that gen listens to.
pub const EVENTS: [u32; 7] =
    [EVENT_JOINED, EVENT_DEAUTHENTICATED, EVENT_DEAUTHENTICATED_BY, EVENT_LEFT, EVENT_LEFT_BY, EVENT_LINK, EVENT_SCAN];
/// A scan's event brings one more network.
pub const STATUS_PARTIAL: u32 = 8;

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    le32(b, at).map(u32::swap_bytes)
}

/// Something the firmware reports.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub flags: u16,
    pub code: u32,
    pub status: u32,
    pub reason: u32,
    pub data: Vec<u8>,
}

/// An event as it lies in its buffer: an Ethernet frame of Broadcom's own
/// type.
pub fn event(frame: &[u8]) -> Option<Event> {
    const HEAD: usize = 14 + 10 + 48;
    if frame.len() < HEAD || frame[12..14] != [0x88, 0x6C] || frame[19..22] != [0x00, 0x10, 0x18] {
        return None;
    }
    let len = be32(frame, 24 + 20)? as usize;
    Some(Event {
        flags: be32(frame, 24)? as u16,
        code: be32(frame, 24 + 4)?,
        status: be32(frame, 24 + 8)?,
        reason: be32(frame, 24 + 12)?,
        data: frame.get(HEAD..HEAD.checked_add(len)?)?.into(),
    })
}

impl Event {
    /// Does it say that the network is gone?
    pub fn lost(&self) -> bool {
        match self.code {
            EVENT_DEAUTHENTICATED | EVENT_DEAUTHENTICATED_BY | EVENT_LEFT | EVENT_LEFT_BY => true,
            EVENT_LINK => self.flags & 1 == 0,
            _ => false,
        }
    }
}

const MASK: usize = 18;

/// The value of `event_msgs_ext` that turns on these events and no other.
pub fn event_mask(codes: &[u32]) -> Vec<u8> {
    let mut v = alloc::vec![0; 4 + MASK];
    (v[0], v[1], v[2]) = (1, 3, MASK as u8); // version, "set", length
    for &c in codes {
        v[4 + c as usize / 8] |= 1 << (c % 8);
    }
    v
}

/// The value of `escan`: listen on every channel the rules allow, and send
/// nothing. `version` is the firmware's `scan_ver`.
pub fn passive_scan(version: u16, id: u16) -> Result<Vec<u8>> {
    if !(2..=4).contains(&version) {
        return Err("the firmware scans in a way gen does not know");
    }
    let mut v = Vec::new();
    v.extend_from_slice(&(version as u32).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes()); // start
    v.extend_from_slice(&id.to_le_bytes());
    v.extend_from_slice(&version.to_le_bytes());
    let len: u16 = if version == 4 { 76 } else { 72 };
    v.extend_from_slice(&len.to_le_bytes());
    v.extend_from_slice(&[0; 36]); // any name
    v.extend_from_slice(&[0xFF; 6]); // any access point
    v.extend_from_slice(&[2, 0]); // any kind
    v.extend_from_slice(&1u32.to_le_bytes()); // passive
    if version == 4 {
        v.extend_from_slice(&[0; 4]);
    }
    v.extend_from_slice(&[0xFF; 16]); // probes and times: the firmware's own
    v.extend_from_slice(&[0; 4]); // no list of channels
    Ok(v)
}

/// A network the chip heard.
#[derive(Clone, PartialEq)]
pub struct Heard {
    pub ssid: Vec<u8>,
    pub access_point: [u8; 6],
    pub channel: u16,
    /// 2, 5 or 6 GHz.
    pub band: u8,
    pub signal: i8,
    /// The body of its RSN element.
    pub rsn: Option<Vec<u8>>,
}

/// The network in a scan's event.
pub fn heard(data: &[u8]) -> Option<Heard> {
    const HEAD: usize = 12;
    let all = le32(data, 0)? as usize;
    if le16(data, 10)? != 1 || all < HEAD {
        return None;
    }
    let b = data.get(HEAD..all)?;
    if !matches!(le32(b, 0)?, 109 | 114) || le32(b, 4)? as usize != b.len() || b.len() < 126 {
        return None;
    }
    let name = b[18] as usize;
    if name > 32 {
        return None;
    }
    let place = le16(b, 72)?;
    let from = le16(b, 116)? as usize;
    let mut rest = b.get(from..from.checked_add(le32(b, 120)? as usize)?)?;
    let mut rsn = None;
    while let [kind, len, after @ ..] = rest {
        let Some(body) = after.get(..*len as usize) else { break };
        if *kind == 48 && rsn.is_none() {
            rsn = Some(body.to_vec());
        }
        rest = &after[body.len()..];
    }
    Some(Heard {
        ssid: b[19..19 + name].to_vec(),
        access_point: b[8..14].try_into().ok()?,
        channel: if b[88] != 0 { b[88] } else { place as u8 } as u16,
        band: match place >> 14 {
            0 => 2,
            3 => 5,
            _ => 6,
        },
        signal: (le16(b, 78)? as i16).clamp(-128, 0) as i8,
        rsn,
    })
}

// --- joining -----------------------------------------------------------------

/// The input of `JOIN`: this access point of this network and no other.
/// (24.100 refuses the variable `join`, whatever its length.)
pub fn join(ssid: &[u8], access_point: &[u8; 6], channel: u16, band: u8) -> Result<Vec<u8>> {
    if ssid.is_empty() || ssid.len() > 32 || channel == 0 || channel > 0xFF {
        return Err("this is no network to join");
    }
    let mut v = Vec::from((ssid.len() as u32).to_le_bytes());
    v.extend_from_slice(ssid);
    v.resize(36, 0);
    v.extend_from_slice(access_point);
    v.extend_from_slice(&[0; 2]);
    v.extend_from_slice(&1u32.to_le_bytes()); // one channel, 20 MHz of it:
    let place = channel | 0x1000 | match band { 2 => 0, 5 => 0xC000, _ => 0x4000 };
    v.extend_from_slice(&place.to_le_bytes());
    Ok(v)
}

pub const KEY_BYTES: usize = 164;

/// The value of `wsec_key`: an AES key. `peer` for the key shared with the
/// access point alone; `counter`, lowest byte first, is the number of the
/// last frame under a key for everyone.
pub fn key(index: u8, key: &[u8; 16], peer: Option<&[u8; 6]>, counter: Option<&[u8; 6]>) -> [u8; KEY_BYTES] {
    let mut v = [0; KEY_BYTES];
    v[0] = index;
    v[4] = 16;
    v[8..24].copy_from_slice(key);
    v[112] = 4; // AES-CCM, or CMAC by the index
    if let Some(peer) = peer {
        v[156..162].copy_from_slice(peer);
    } else {
        v[116] = 2;
    }
    if let Some(c) = counter {
        v[132] = 1;
        v[140..144].copy_from_slice(&c[2..]);
        v[144..146].copy_from_slice(&c[..2]);
    }
    v
}

/// `len` bytes from address `at`, by reads of whole words only: the pool is
/// device memory, where the CPU takes no read across a word's boundary, and
/// the chip puts frames where it likes.
pub fn copy(at: usize, len: usize, mut word: impl FnMut(usize) -> u32) -> Vec<u8> {
    let skip = at % 4;
    let mut v = Vec::with_capacity(skip + len + 3);
    for i in 0..(skip + len).div_ceil(4) {
        v.extend_from_slice(&word(at - skip + i * 4).to_le_bytes());
    }
    v.drain(..skip);
    v.truncate(len);
    v
}

// --- text --------------------------------------------------------------------

/// Bytes from the chip as text for the log: printable ASCII and line ends
/// only, and only the first half of anything that looks like a hardware
/// address.
pub fn text(bytes: &[u8]) -> String {
    let mut s: Vec<u8> = Vec::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            0x20..0x7F | b'\n' => s.push(b),
            b'\t' => s.push(b' '),
            _ => {}
        }
    }
    let is_address = |w: &[u8]| {
        w.iter().enumerate().all(|(i, b)| if i % 3 == 2 { matches!(b, b':' | b'-') } else { b.is_ascii_hexdigit() })
    };
    let mut i = 0;
    while i + 17 <= s.len() {
        if is_address(&s[i..i + 17]) {
            for k in [9, 10, 12, 13, 15, 16] {
                s[i + k] = b'x';
            }
            i += 17;
        } else {
            i += 1;
        }
    }
    s.into_iter().map(char::from).collect()
}
