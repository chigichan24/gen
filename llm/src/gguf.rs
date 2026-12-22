//! Reading a GGUF file that is already in memory. Every offset in the file
//! is checked against its length: a damaged file gives an error, not a
//! stray read.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// How weights are stored. Gemma 4's own quantization-aware training was
/// done for `Q4_0`, so that is the one packed kind gen reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    F32,
    /// Blocks of 32 values: a half-precision scale, then 4 bits each.
    Q4_0,
}

impl Kind {
    fn from_id(id: u32) -> Option<Kind> {
        match id {
            0 => Some(Kind::F32),
            2 => Some(Kind::Q4_0),
            _ => None,
        }
    }

    /// (values, bytes) of one block.
    pub const fn block(self) -> (usize, usize) {
        match self {
            Kind::F32 => (1, 4),
            Kind::Q4_0 => (32, 18),
        }
    }

    /// Bytes of a row of `n` values.
    pub fn row_bytes(self, n: usize) -> Option<usize> {
        let (values, bytes) = self.block();
        (n % values == 0).then(|| n / values * bytes)
    }
}

/// A matrix of `rows` rows of `cols` values (a vector has one row).
#[derive(Clone, Copy)]
pub struct Tensor<'a> {
    pub kind: Kind,
    pub cols: usize,
    pub rows: usize,
    pub data: &'a [u8],
}

impl<'a> Tensor<'a> {
    pub fn row(&self, i: usize) -> &'a [u8] {
        let n = self.data.len() / self.rows;
        &self.data[i * n..(i + 1) * n]
    }
}

pub enum Value<'a> {
    Int(i64),
    Float(f32),
    Text(&'a str),
    Texts(Texts<'a>),
    Ints(Vec<i64>),
    /// Kinds of values gen has no use for.
    Other,
}

/// A list of texts, left where it is: a vocabulary has hundreds of
/// thousands of them.
#[derive(Clone, Copy)]
pub struct Texts<'a> {
    pub count: usize,
    start: usize,
    data: &'a [u8],
}

impl<'a> Texts<'a> {
    /// Each text and where it starts in the file (its length is the 8
    /// bytes before).
    pub fn iter(&self) -> impl Iterator<Item = (usize, &'a [u8])> + use<'a> {
        let mut r = Reader { data: self.data, at: self.start };
        // `value` read them all once, so none fails here.
        (0..self.count).map_while(move |_| r.text().ok().map(|t| (r.at - t.len(), t)))
    }

    /// The text that starts at `at`, one of the positions `iter` gave.
    pub fn at(&self, at: usize) -> &'a [u8] {
        let n = u64::from_le_bytes(self.data[at - 8..at].try_into().unwrap()) as usize;
        &self.data[at..at + n]
    }
}

pub struct Gguf<'a> {
    pub values: BTreeMap<&'a str, Value<'a>>,
    tensors: BTreeMap<&'a str, Tensor<'a>>,
    /// Where the last weights end: the file's size, for a file found in
    /// memory that is larger than it.
    pub end: usize,
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.data.len()).ok_or("the file ends early")?;
        let part = &self.data[self.at..end];
        self.at = end;
        Ok(part)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
    fn size(&mut self) -> Result<usize, String> {
        usize::try_from(self.u64()?).map_err(|_| String::from("a size is too large"))
    }
    fn text(&mut self) -> Result<&'a [u8], String> {
        let n = self.size()?;
        self.bytes(n)
    }
    fn name(&mut self) -> Result<&'a str, String> {
        core::str::from_utf8(self.text()?).map_err(|_| String::from("a name is not UTF-8"))
    }

    fn value(&mut self, kind: u32) -> Result<Value<'a>, String> {
        Ok(match kind {
            0 | 7 => Value::Int(self.bytes(1)?[0] as i64),
            1 => Value::Int(self.bytes(1)?[0] as i8 as i64),
            2 => Value::Int(u16::from_le_bytes(self.bytes(2)?.try_into().unwrap()) as i64),
            3 => Value::Int(i16::from_le_bytes(self.bytes(2)?.try_into().unwrap()) as i64),
            4 => Value::Int(self.u32()? as i64),
            5 => Value::Int(self.u32()? as i32 as i64),
            6 => Value::Float(f32::from_bits(self.u32()?)),
            8 => core::str::from_utf8(self.text()?).map_or(Value::Other, Value::Text),
            9 => {
                let (kind, n) = (self.u32()?, self.size()?);
                match kind {
                    8 => {
                        let start = self.at;
                        for _ in 0..n {
                            self.text()?;
                        }
                        Value::Texts(Texts { count: n, start, data: &self.data[..self.at] })
                    }
                    0..=5 | 7 | 10 | 11 => {
                        // One per layer is of use; one per token is not.
                        let mut ints = Vec::new();
                        for _ in 0..n {
                            if let (Value::Int(i), true) = (self.value(kind)?, n <= 4096) {
                                ints.push(i);
                            }
                        }
                        if n <= 4096 { Value::Ints(ints) } else { Value::Other }
                    }
                    9 => return Err(String::from("lists of lists are not supported")),
                    _ => {
                        for _ in 0..n {
                            self.value(kind)?;
                        }
                        Value::Other
                    }
                }
            }
            10 | 11 => Value::Int(self.u64()? as i64),
            12 => {
                self.bytes(8)?;
                Value::Other
            }
            _ => return Err(format!("unknown value kind {kind}")),
        })
    }
}

impl<'a> Gguf<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Gguf<'a>, String> {
        let mut r = Reader { data, at: 0 };
        if r.bytes(4)? != b"GGUF" {
            return Err(String::from("not a GGUF file"));
        }
        let version = r.u32()?;
        if version != 2 && version != 3 {
            return Err(format!("GGUF version {version} is not supported"));
        }
        let (tensor_count, value_count) = (r.size()?, r.size()?);
        let mut values = BTreeMap::new();
        for _ in 0..value_count {
            let name = r.name()?;
            let kind = r.u32()?;
            values.insert(name, r.value(kind)?);
        }
        let mut found = Vec::new();
        for _ in 0..tensor_count {
            let name = r.name()?;
            let n = r.u32()?;
            if n == 0 || n > 4 {
                return Err(format!("{name} has {n} dimensions"));
            }
            let cols = r.size()?;
            let mut rows = 1usize;
            for _ in 1..n {
                rows = rows.checked_mul(r.size()?).ok_or("a tensor is too large")?;
            }
            let kind = r.u32()?;
            found.push((name, cols, rows, kind, r.size()?));
        }
        let align = match values.get("general.alignment") {
            Some(Value::Int(a)) if *a > 0 && *a < 1 << 20 => *a as usize,
            _ => 32,
        };
        let start = r.at.next_multiple_of(align);
        let mut tensors = BTreeMap::new();
        let mut last = start;
        for (name, cols, rows, id, offset) in found {
            let kind = Kind::from_id(id).ok_or_else(|| format!("{name}: weights of kind {id} are not supported"))?;
            let bytes = kind
                .row_bytes(cols)
                .and_then(|b| b.checked_mul(rows))
                .filter(|&b| b > 0)
                .ok_or_else(|| format!("{name}: a bad shape"))?;
            let at = start.checked_add(offset).ok_or("a bad offset")?;
            let end = at.checked_add(bytes).filter(|&e| e <= data.len()).ok_or_else(|| format!("{name} lies outside the file"))?;
            last = last.max(end);
            tensors.insert(name, Tensor { kind, cols, rows, data: &data[at..end] });
        }
        Ok(Gguf { values, tensors, end: last })
    }

    pub fn text(&self, key: &str) -> Option<&'a str> {
        match self.values.get(key) {
            Some(Value::Text(t)) => Some(t),
            _ => None,
        }
    }

    pub fn int(&self, key: &str) -> Option<usize> {
        match self.values.get(key) {
            Some(Value::Int(i)) => usize::try_from(*i).ok(),
            _ => None,
        }
    }

    pub fn float(&self, key: &str) -> Option<f32> {
        match self.values.get(key) {
            Some(Value::Float(f)) => Some(*f),
            _ => None,
        }
    }

    pub fn texts(&self, key: &str) -> Option<Texts<'a>> {
        match self.values.get(key) {
            Some(Value::Texts(t)) => Some(*t),
            _ => None,
        }
    }

    pub fn ints(&self, key: &str) -> Option<&[i64]> {
        match self.values.get(key) {
            Some(Value::Ints(i)) => Some(i),
            _ => None,
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.tensors.contains_key(name)
    }

    /// The matrix `name`, which must have this shape.
    pub fn tensor(&self, name: &str, cols: usize, rows: usize) -> Result<Tensor<'a>, String> {
        let t = self.tensors.get(name).ok_or_else(|| format!("no tensor {name}"))?;
        if (t.cols, t.rows) != (cols, rows) {
            return Err(format!("{name} is {}x{}, not {cols}x{rows}", t.cols, t.rows));
        }
        Ok(*t)
    }

    /// A small tensor as numbers.
    pub fn numbers(&self, name: &str, cols: usize, rows: usize) -> Result<Vec<f32>, String> {
        let t = self.tensor(name, cols, rows)?;
        let mut out = alloc::vec![0.0; cols * rows];
        for (i, row) in out.chunks_mut(cols).enumerate() {
            crate::quant::unpack_row(t.kind, t.row(i), row);
        }
        Ok(out)
    }
}
