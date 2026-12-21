//! The tables a camera needs that gen does not ship: a sensor's register
//! list and the receive PHY's settings. Both come from the phone's own
//! camera software (omamobile's `tools/extract-camera-data`), so they are
//! the user's, never in this repository; `tools/camtable.py` hands them to
//! a running gen over the debug bridge (`camtable put`), and gen keeps
//! them in memory until it restarts.
//!
//! Formats (pure parsing here, so the host build tests it, `verify/`):
//!
//! - A sensor table is 4-byte items, big endian: a 16-bit register and
//!   its 16-bit value, or register 0xFFFF and a wait in units of 100 us.
//! - A PHY file is "ODPH" version 1, as omamobile's
//!   phy-gs201-mipi-dcphy-rx.c reads it: sections (0 D-PHY, 1 C-PHY) of
//!   register operations, and rows of per-rate values the operations
//!   can name.

use alloc::string::String;
use alloc::vec::Vec;

/// One sensor table item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Write { reg: u16, value: u16 },
    WaitUs(u32),
}

/// The register a wait is written as.
pub const WAIT: u16 = 0xFFFF;

pub fn sensor_items(data: &[u8]) -> Result<Vec<Item>, &'static str> {
    if data.len() % 4 != 0 {
        return Err("a sensor table is whole 4-byte items");
    }
    Ok(data
        .chunks_exact(4)
        .map(|c| {
            let (reg, value) = (u16::from_be_bytes([c[0], c[1]]), u16::from_be_bytes([c[2], c[3]]));
            if reg == WAIT { Item::WaitUs(value as u32 * 100) } else { Item::Write { reg, value } }
        })
        .collect())
}

/// One PHY register operation: block 0 is the shared bias block, 1 a data
/// lane (or trio), 2 a clock lane. `op` 0 writes `value`, 1 changes the
/// bits in `mask` to `value`, 2 changes them to column `value` of the
/// rate's row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhyOp {
    pub block: u8,
    pub op: u8,
    pub offset: u16,
    pub value: u32,
    pub mask: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhySection {
    pub ops: Vec<PhyOp>,
    /// Each row: the lowest rate it is for (Mbps or Msps), then its columns.
    pub rows: Vec<Vec<u32>>,
    pub lo: u32,
    pub hi: u32,
}

impl PhySection {
    /// The columns for `rate`: the last row starting at or below it.
    pub fn columns(&self, rate: u32) -> Result<&[u32], &'static str> {
        if rate < self.lo || rate > self.hi {
            return Err("the rate is outside the PHY file's range");
        }
        self.rows.iter().rev().find(|r| r[0] <= rate).map(|r| &r[1..]).ok_or("no row for the rate")
    }

    /// The value an operation writes, given the rate's columns.
    pub fn value(op: &PhyOp, columns: &[u32]) -> Result<u32, &'static str> {
        match op.op {
            0 | 1 => Ok(op.value),
            _ => columns.get(op.value as usize).copied().ok_or("a PHY operation names a missing column"),
        }
    }
}

/// The D-PHY (index 0) and C-PHY (index 1) sections of an ODPH file.
pub fn phy_sections(data: &[u8]) -> Result<[Option<PhySection>; 2], &'static str> {
    let u8_at = |p: usize| data.get(p).copied().ok_or("the PHY file is cut short");
    let u16_at = |p: usize| Ok::<u16, &'static str>(u16::from_le_bytes([u8_at(p)?, u8_at(p + 1)?]));
    let u32_at = |p: usize| Ok::<u32, &'static str>(u32::from_le_bytes([u8_at(p)?, u8_at(p + 1)?, u8_at(p + 2)?, u8_at(p + 3)?]));
    if u32_at(0)? != 0x4850_444F || u16_at(4)? != 1 {
        return Err("not an ODPH version 1 file");
    }
    let count = u16_at(6)? as usize;
    let mut pos = 12;
    let mut out: [Option<PhySection>; 2] = [None, None];
    for _ in 0..count {
        let (typ, cols) = (u8_at(pos)?, u8_at(pos + 1)? as usize);
        let (n_ops, n_rates) = (u16_at(pos + 2)? as usize, u16_at(pos + 4)? as usize);
        let (lo, hi) = (u32_at(pos + 8)?, u32_at(pos + 12)?);
        pos += 16;
        let mut ops = Vec::with_capacity(n_ops);
        for i in 0..n_ops {
            let p = pos + 12 * i;
            ops.push(PhyOp { block: u8_at(p)?, op: u8_at(p + 1)?, offset: u16_at(p + 2)?, value: u32_at(p + 4)?, mask: u32_at(p + 8)? });
        }
        pos += 12 * n_ops;
        let mut rows = Vec::with_capacity(n_rates);
        for _ in 0..n_rates {
            let row = (0..=cols).map(|c| u32_at(pos + 4 * c)).collect::<Result<Vec<u32>, _>>()?;
            pos += 4 * (cols + 1);
            rows.push(row);
        }
        if (typ as usize) < out.len() {
            out[typ as usize] = Some(PhySection { ops, rows, lo, hi });
        }
    }
    Ok(out)
}

/// Is `name` a table name gen accepts (1-32 of a-z, 0-9, -)?
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Hex text to bytes (two digits a byte, either case).
pub fn decode_hex(text: &str) -> Result<Vec<u8>, &'static str> {
    let t = text.as_bytes();
    if t.len() % 2 != 0 {
        return Err("hex is two digits a byte");
    }
    let digit = |c: u8| (c as char).to_digit(16).ok_or("not a hex digit");
    t.chunks_exact(2).map(|p| Ok((digit(p[0])? * 16 + digit(p[1])?) as u8)).collect()
}

/// The table store: names and bytes, at most `MAX_BYTES` in all.
pub struct Tables {
    tables: Vec<(String, Vec<u8>)>,
}

pub const MAX_BYTES: usize = 256 * 1024;

impl Tables {
    pub const fn new() -> Self {
        Tables { tables: Vec::new() }
    }

    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.tables.iter().find(|(n, _)| n == name).map(|(_, d)| d.as_slice())
    }

    fn total(&self) -> usize {
        self.tables.iter().map(|(_, d)| d.len()).sum()
    }

    /// Add `bytes` to the end of table `name` (made if new).
    pub fn append(&mut self, name: &str, bytes: &[u8]) -> Result<usize, &'static str> {
        if !valid_name(name) {
            return Err("a table name is 1-32 of a-z, 0-9 and -");
        }
        if self.total() + bytes.len() > MAX_BYTES {
            return Err("the tables would pass 256 KiB");
        }
        let i = match self.tables.iter().position(|(n, _)| n == name) {
            Some(i) => i,
            None => {
                self.tables.push((String::from(name), Vec::new()));
                self.tables.len() - 1
            }
        };
        self.tables[i].1.extend_from_slice(bytes);
        Ok(self.tables[i].1.len())
    }

    pub fn clear(&mut self, name: Option<&str>) {
        match name {
            Some(n) => self.tables.retain(|(t, _)| t != n),
            None => self.tables.clear(),
        }
    }

    pub fn list(&self) -> impl Iterator<Item = (&str, usize)> {
        self.tables.iter().map(|(n, d)| (n.as_str(), d.len()))
    }
}
