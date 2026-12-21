//! A reader for the flattened device tree (FDT, "DTB") a bootloader hands
//! the kernel, just enough to learn where RAM is and what is reserved.
//! (`fdt.rs` writes device trees for guests.)
//!
//! On QEMU every address is known in advance. On a phone the bootloader
//! fills in RAM and carves out regions for firmware (modem, TrustZone, the
//! display), and writing over one of those can hang or reset the device. So
//! before gen uses its memory it checks, against the device tree, that the
//! memory is RAM and that nothing reserved lies in it.
//!
//! Format: devicetree.org specification, chapter 5 (big-endian).

const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;

/// A range of physical memory, `[start, start + size)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: u64,
    pub size: u64,
}

impl Range {
    pub fn end(self) -> u64 {
        self.start.saturating_add(self.size)
    }

    pub fn overlaps(self, other: Range) -> bool {
        self.start < other.end() && other.start < self.end()
    }

    pub fn contains(self, other: Range) -> bool {
        self.start <= other.start && other.end() <= self.end()
    }
}

/// Up to this many ranges of each kind are kept; phones list a few dozen
/// reserved regions.
pub const MAX_RANGES: usize = 64;

pub struct Ranges {
    pub items: [Range; MAX_RANGES],
    pub len: usize,
}

impl Ranges {
    const fn new() -> Ranges {
        Ranges { items: [Range { start: 0, size: 0 }; MAX_RANGES], len: 0 }
    }

    fn push(&mut self, r: Range) -> Result<(), &'static str> {
        if r.size == 0 {
            return Ok(());
        }
        if self.len == MAX_RANGES {
            return Err("too many memory ranges");
        }
        self.items[self.len] = r;
        self.len += 1;
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = Range> + '_ {
        self.items[..self.len].iter().copied()
    }
}

/// What gen needs from the device tree.
pub struct Memory {
    /// `/memory` nodes: where RAM is.
    pub ram: Ranges,
    /// `/reserved-memory` children with a `reg`, and the header's memory
    /// reservation block: what must not be touched.
    pub reserved: Ranges,
    /// `/chosen` `linux,initrd-start` and `-end`: where the bootloader put
    /// the initial RAM disk, if it loaded one. On a phone this is how a
    /// guest bundle arrives (`guest::load_from_initrd`).
    pub initrd: Option<Range>,
    /// The `gen.*` words of `/chosen` `bootargs` (the boot image's command
    /// line on a phone, QEMU's `-append`), for settings such as
    /// `gen.guest_disk=super`.
    pub args: Args,
    /// The MPIDR of the first "arm,cortex-x*" core in `/cpus`, or else of
    /// the core with the largest `capacity-dmips-mhz`: the fastest core of
    /// a phone's big.LITTLE cluster (the Pixel 8's X4, cpu@800).
    pub fast_cpu: Option<u64>,
    /// Every core in `/cpus`: its MPIDR and capacity-dmips-mhz (0 if the
    /// tree gives none).
    pub cpus: CpuList,
}

/// Up to 16 cores, kept without allocating.
#[derive(Clone, Copy)]
pub struct CpuList {
    list: [(u64, u32); 16],
    len: usize,
}

impl CpuList {
    pub const fn new() -> CpuList {
        CpuList { list: [(0, 0); 16], len: 0 }
    }

    pub fn iter(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
        self.list[..self.len].iter().copied()
    }

    fn push(&mut self, cpu: (u64, u32)) {
        if self.len < self.list.len() {
            self.list[self.len] = cpu;
            self.len += 1;
        }
    }
}

/// Space-separated `gen.*` words, kept without allocating (gen reads the
/// device tree before its heap is up).
#[derive(Clone, Copy)]
pub struct Args {
    bytes: [u8; 128],
    len: usize,
}

impl Args {
    pub const fn new() -> Args {
        Args { bytes: [0; 128], len: 0 }
    }

    /// Keep the `gen.*` words of a command line; words that do not fit are
    /// dropped.
    pub fn from_cmdline(cmdline: &[u8]) -> Args {
        let mut out = Args::new();
        for word in cmdline.split(|&b| b == b' ' || b == 0 || b == b'\n' || b == b'\t') {
            if word.starts_with(b"gen.") && core::str::from_utf8(word).is_ok() && out.len + word.len() + 1 <= out.bytes.len() {
                if out.len > 0 {
                    out.bytes[out.len] = b' ';
                    out.len += 1;
                }
                out.bytes[out.len..out.len + word.len()].copy_from_slice(word);
                out.len += word.len();
            }
        }
        out
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    /// The value of `gen.<key>=value`, if given.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.as_str().split(' ').find_map(|w| w.strip_prefix("gen.")?.strip_prefix(key)?.strip_prefix('='))
    }
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Read cells (1 or 2 big-endian u32) as one number.
fn cells(b: &[u8], at: usize, n: u32) -> Option<u64> {
    match n {
        1 => be32(b, at).map(u64::from),
        2 => be64(b, at),
        _ => None,
    }
}

/// The size of the device tree at `addr`, if a valid header is there.
///
/// # Safety
/// `addr` must be readable for 8 bytes.
pub unsafe fn total_size(addr: usize) -> Option<usize> {
    // SAFETY: the caller guarantees the header is readable.
    let header = unsafe { core::slice::from_raw_parts(addr as *const u8, 8) };
    if be32(header, 0)? != MAGIC {
        return None;
    }
    Some(be32(header, 4)? as usize)
}

/// Parse `/memory` and the reserved regions out of a device tree blob.
pub fn memory(blob: &[u8]) -> Result<Memory, &'static str> {
    const BAD: &str = "malformed device tree";
    if be32(blob, 0) != Some(MAGIC) {
        return Err("no device tree (bad magic)");
    }
    let total = be32(blob, 4).ok_or(BAD)? as usize;
    let blob = blob.get(..total).ok_or(BAD)?;
    let structs = be32(blob, 8).ok_or(BAD)? as usize;
    let strings = be32(blob, 12).ok_or(BAD)? as usize;
    let rsvmap = be32(blob, 16).ok_or(BAD)? as usize;

    let mut out = Memory { ram: Ranges::new(), reserved: Ranges::new(), initrd: None, args: Args::new(), fast_cpu: None, cpus: CpuList::new() };
    let (mut initrd_start, mut initrd_end) = (None, None);
    let mut at = rsvmap;
    loop {
        let start = be64(blob, at).ok_or(BAD)?;
        let size = be64(blob, at + 8).ok_or(BAD)?;
        if start == 0 && size == 0 {
            break;
        }
        out.reserved.push(Range { start, size })?;
        at += 16;
    }

    // Walk the structure block, tracking the path depth that matters:
    // depth 1 = children of the root, depth 2 = their children.
    #[derive(Clone, Copy, PartialEq)]
    enum Node {
        Other,
        Memory,
        ReservedMemory,
        Reserved,
        Chosen,
        Cpus,
        Cpu,
    }
    // The `/cpus/cpu@...` node being read: its reg, whether it is a
    // Cortex-X core, and its capacity-dmips-mhz. Some trees (the Pixel 8's)
    // call every core "arm,armv9"; there the core with the largest capacity
    // is the fast one.
    let (mut cpu_reg, mut cpu_fast, mut cpu_cap) = (None, false, 0u32);
    let mut biggest: Option<(u32, u64)> = None;
    const DEPTH: usize = 32;
    let mut stack = [Node::Other; DEPTH];
    // #address-cells and #size-cells that apply to a node's children.
    let mut child_cells = [(2u32, 1u32); DEPTH];
    let mut depth = 0usize;
    let mut at = structs;
    loop {
        let token = be32(blob, at).ok_or(BAD)?;
        at += 4;
        match token {
            BEGIN_NODE => {
                let name_end = blob[at..].iter().position(|&c| c == 0).ok_or(BAD)?;
                let name = &blob[at..at + name_end];
                at = (at + name_end + 1 + 3) & !3;
                let base = name.split(|&c| c == b'@').next().unwrap_or(name);
                let parent = if depth == 0 { Node::Other } else { stack[depth - 1] };
                let kind = match (depth, base, parent) {
                    (1, b"memory", _) => Node::Memory,
                    (1, b"reserved-memory", _) => Node::ReservedMemory,
                    (1, b"chosen", _) => Node::Chosen,
                    (1, b"cpus", _) => Node::Cpus,
                    (2, b"cpu", Node::Cpus) => Node::Cpu,
                    (2, _, Node::ReservedMemory) => Node::Reserved,
                    _ => Node::Other,
                };
                if depth >= DEPTH {
                    return Err("device tree nests too deeply");
                }
                stack[depth] = kind;
                if kind == Node::Cpu {
                    (cpu_reg, cpu_fast, cpu_cap) = (None, false, 0);
                }
                child_cells[depth] = (2, 1); // defaults from the spec
                depth += 1;
            }
            END_NODE => {
                depth = depth.checked_sub(1).ok_or(BAD)?;
                if stack[depth] == Node::Cpu {
                    if cpu_fast && out.fast_cpu.is_none() {
                        out.fast_cpu = cpu_reg;
                    }
                    if let Some(reg) = cpu_reg {
                        out.cpus.push((reg, cpu_cap));
                        if cpu_cap > biggest.map_or(0, |(cap, _)| cap) {
                            biggest = Some((cpu_cap, reg));
                        }
                    }
                }
            }
            PROP => {
                let len = be32(blob, at).ok_or(BAD)? as usize;
                let name_off = be32(blob, at + 4).ok_or(BAD)? as usize;
                let value_at = at + 8;
                let value = blob.get(value_at..value_at + len).ok_or(BAD)?;
                at = (value_at + len + 3) & !3;
                if depth == 0 {
                    return Err(BAD);
                }
                let name_start = strings + name_off;
                let name_len = blob.get(name_start..).ok_or(BAD)?.iter().position(|&c| c == 0).ok_or(BAD)?;
                let name = &blob[name_start..name_start + name_len];
                let node = depth - 1;
                match name {
                    b"#address-cells" => child_cells[node].0 = be32(value, 0).ok_or(BAD)?,
                    b"#size-cells" => child_cells[node].1 = be32(value, 0).ok_or(BAD)?,
                    b"reg" if matches!(stack[node], Node::Memory | Node::Reserved) => {
                        // A node's reg is read with its parent's cell sizes.
                        let (a, s) = if node == 0 { (2, 1) } else { child_cells[node - 1] };
                        let step = 4 * (a + s) as usize;
                        if step == 0 || len % step != 0 {
                            return Err(BAD);
                        }
                        for entry in (0..len).step_by(step) {
                            let start = cells(value, entry, a).ok_or(BAD)?;
                            let size = cells(value, entry + 4 * a as usize, s).ok_or(BAD)?;
                            let range = Range { start, size };
                            if stack[node] == Node::Memory {
                                out.ram.push(range)?;
                            } else {
                                out.reserved.push(range)?;
                            }
                        }
                    }
                    // Either one or two cells, whatever #address-cells says.
                    b"linux,initrd-start" if stack[node] == Node::Chosen => initrd_start = Some(cells(value, 0, len as u32 / 4).ok_or(BAD)?),
                    b"linux,initrd-end" if stack[node] == Node::Chosen => initrd_end = Some(cells(value, 0, len as u32 / 4).ok_or(BAD)?),
                    b"bootargs" if stack[node] == Node::Chosen => out.args = Args::from_cmdline(value),
                    b"reg" if stack[node] == Node::Cpu => cpu_reg = cells(value, 0, len as u32 / 4),
                    b"capacity-dmips-mhz" if stack[node] == Node::Cpu => cpu_cap = be32(value, 0).unwrap_or(0),
                    b"compatible" if stack[node] == Node::Cpu => {
                        cpu_fast = value.split(|&c| c == 0).any(|c| c.starts_with(b"arm,cortex-x"));
                    }
                    _ => {}
                }
            }
            NOP => {}
            END => break,
            _ => return Err(BAD),
        }
    }
    if out.fast_cpu.is_none() {
        out.fast_cpu = biggest.map(|(_, reg)| reg);
    }
    if let (Some(start), Some(end)) = (initrd_start, initrd_end) {
        if end > start {
            out.initrd = Some(Range { start, size: end - start });
        }
    }
    Ok(out)
}

/// Why `region` is not safe to use, if it is not: it must lie inside one
/// RAM range and overlap no reserved range.
pub fn check(memory: &Memory, region: Range) -> Result<(), CheckError> {
    if let Some(r) = memory.reserved.iter().find(|r| r.overlaps(region)) {
        return Err(CheckError::Reserved(r));
    }
    if !memory.ram.iter().any(|r| r.contains(region)) {
        return Err(CheckError::NotRam);
    }
    Ok(())
}

#[derive(Debug)]
pub enum CheckError {
    NotRam,
    Reserved(Range),
}
