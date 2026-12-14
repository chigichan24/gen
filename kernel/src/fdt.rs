//! A writer for flattened device trees (the devicetree specification,
//! v0.4, chapter 5). gen describes the virtual machine it gives a guest
//! with one; Linux reads it at boot.

use alloc::vec::Vec;

const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const END: u32 = 9;
const HEADER: usize = 40;
const RESERVE_MAP: usize = 16; // one terminating entry

pub struct Fdt {
    structure: Vec<u8>,
    strings: Vec<u8>,
    depth: usize,
}

impl Fdt {
    pub fn new() -> Fdt {
        let mut fdt = Fdt { structure: Vec::new(), strings: Vec::new(), depth: 0 };
        fdt.begin(""); // the root node
        fdt
    }

    fn word(&mut self, v: u32) {
        self.structure.extend_from_slice(&v.to_be_bytes());
    }

    fn pad(&mut self) {
        while self.structure.len() % 4 != 0 {
            self.structure.push(0);
        }
    }

    pub fn begin(&mut self, name: &str) {
        self.word(BEGIN_NODE);
        self.structure.extend_from_slice(name.as_bytes());
        self.structure.push(0);
        self.pad();
        self.depth += 1;
    }

    pub fn end(&mut self) {
        assert!(self.depth > 1, "the root node is closed by finish");
        self.word(END_NODE);
        self.depth -= 1;
    }

    fn name_offset(&mut self, name: &str) -> u32 {
        let mut at = 0;
        while at < self.strings.len() {
            let len = self.strings[at..].iter().position(|&b| b == 0).unwrap();
            if &self.strings[at..at + len] == name.as_bytes() {
                return at as u32;
            }
            at += len + 1;
        }
        self.strings.extend_from_slice(name.as_bytes());
        self.strings.push(0);
        at as u32
    }

    pub fn prop(&mut self, name: &str, value: &[u8]) {
        let off = self.name_offset(name);
        self.word(PROP);
        self.word(value.len() as u32);
        self.word(off);
        self.structure.extend_from_slice(value);
        self.pad();
    }

    pub fn empty(&mut self, name: &str) {
        self.prop(name, &[]);
    }

    pub fn u32s(&mut self, name: &str, values: &[u32]) {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_be_bytes()).collect();
        self.prop(name, &bytes);
    }

    pub fn u32(&mut self, name: &str, value: u32) {
        self.u32s(name, &[value]);
    }

    /// Cells of two 32-bit words each, for `#address-cells = <2>` and
    /// `#size-cells = <2>`.
    pub fn u64s(&mut self, name: &str, values: &[u64]) {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_be_bytes()).collect();
        self.prop(name, &bytes);
    }

    pub fn str(&mut self, name: &str, value: &str) {
        self.strs(name, &[value]);
    }

    pub fn strs(&mut self, name: &str, values: &[&str]) {
        let mut bytes = Vec::new();
        for v in values {
            bytes.extend_from_slice(v.as_bytes());
            bytes.push(0);
        }
        self.prop(name, &bytes);
    }

    /// Close the root node and lay out the blob.
    pub fn finish(mut self) -> Vec<u8> {
        assert_eq!(self.depth, 1, "unclosed nodes");
        self.word(END_NODE);
        self.word(END);
        let off_struct = HEADER + RESERVE_MAP;
        let off_strings = off_struct + self.structure.len();
        let total = off_strings + self.strings.len();
        let header = [
            MAGIC,
            total as u32,
            off_struct as u32,
            off_strings as u32,
            HEADER as u32, // memory reservation map
            17,            // version
            16,            // last compatible version
            0,             // boot CPU
            self.strings.len() as u32,
            self.structure.len() as u32,
        ];
        let mut blob: Vec<u8> = header.iter().flat_map(|v| v.to_be_bytes()).collect();
        blob.extend_from_slice(&[0; RESERVE_MAP]);
        blob.extend_from_slice(&self.structure);
        blob.extend_from_slice(&self.strings);
        blob
    }
}
