//! Names to addresses over HTTPS (RFC 8484), so that not even a DNS lookup
//! leaves the device in plaintext.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::{Error, Request, Response, Url};

pub const CONTENT_TYPE: &str = "application/dns-message";
/// The longest answer gen reads.
pub const MAX_ANSWER: usize = 4096;

const TYPE_A: u16 = 1;
const TYPE_CNAME: u16 = 5;
const CLASS_IN: u16 = 1;

/// A resolver: its address must be known in advance, its certificate must
/// be for its name.
#[derive(Clone, Copy, Debug)]
pub struct Resolver {
    pub address: [u8; 4],
    pub url: &'static str,
}

/// Tried in this order.
pub const RESOLVERS: [Resolver; 2] = [
    Resolver { address: [1, 1, 1, 1], url: "https://cloudflare-dns.com/dns-query" },
    Resolver { address: [8, 8, 8, 8], url: "https://dns.google/dns-query" },
];

/// The question "what are `host`'s IPv4 addresses?" as a DNS message.
/// The id is 0, as RFC 8484 recommends.
pub fn question(host: &str) -> Result<Vec<u8>, Error> {
    if !crate::url::is_dns_name(host.as_bytes()) {
        return Err(Error(format!("{host:?} is not a host name")));
    }
    let mut m = Vec::from([0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]); // recursion desired, one question
    for label in host.split('.') {
        m.push(label.len() as u8);
        m.extend_from_slice(label.as_bytes());
    }
    m.push(0);
    m.extend_from_slice(&TYPE_A.to_be_bytes());
    m.extend_from_slice(&CLASS_IN.to_be_bytes());
    Ok(m)
}

/// The HTTPS request that asks `question` of the resolver at `url`.
pub fn request<'a>(url: &'a Url, question: &'a [u8]) -> Request<'a> {
    Request { url, accept: CONTENT_TYPE, headers: &[], body: Some((CONTENT_TYPE, question)), max_body: MAX_ANSWER, body_to: None }
}

/// The addresses in a resolver's response to `question`, and for how many
/// seconds they may be kept.
pub fn addresses(response: &Response, question: &[u8]) -> Result<(Vec<[u8; 4]>, u32), Error> {
    if response.status != 200 || response.header("content-type") != Some(CONTENT_TYPE) || response.truncated {
        return Err(Error(format!("the name server answered with status {}", response.status)));
    }
    match parse(&response.body, question) {
        Some(Answer::Addresses(a, seconds)) if !a.is_empty() => Ok((a, seconds)),
        Some(Answer::Addresses(..)) => Err(Error(String::from("the host has no IPv4 address"))),
        Some(Answer::NoSuchName) => Err(Error(String::from("there is no such host"))),
        Some(Answer::Failed(code)) => Err(Error(format!("the name server failed with code {code}"))),
        None => Err(Error(String::from("the name server's answer is damaged"))),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Addresses(Vec<[u8; 4]>, u32),
    NoSuchName,
    Failed(u8),
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let part = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(part)
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    /// Step over a name. gen asked one question of a resolver it
    /// authenticated, so it takes every A record of the answer and never
    /// follows a compression pointer.
    fn skip_name(&mut self) -> Option<()> {
        loop {
            match self.take(1)?[0] {
                0 => return Some(()),
                n @ 1..=63 => self.take(n as usize)?,
                192..=255 => return self.take(1).map(|_| ()),
                _ => return None,
            };
        }
    }
}

fn parse(message: &[u8], question: &[u8]) -> Option<Answer> {
    let mut c = Cursor { bytes: message, at: 0 };
    let head = c.take(12)?;
    let count = |i: usize| u16::from_be_bytes([head[i], head[i + 1]]);
    // A response, not cut short, to one question: ours.
    if head[2] & 0x80 == 0 || head[2] & 0x02 != 0 || count(4) != 1 {
        return None;
    }
    let asked = question.get(12..)?;
    if !c.take(asked.len())?.eq_ignore_ascii_case(asked) {
        return None;
    }
    match head[3] & 0x0f {
        0 => {}
        3 => return Some(Answer::NoSuchName),
        code => return Some(Answer::Failed(code)),
    }
    let (mut found, mut seconds) = (Vec::new(), u32::MAX);
    for _ in 0..count(6) {
        c.skip_name()?;
        let (kind, class) = (c.u16()?, c.u16()?);
        // An alias on the way may run out before the address does.
        seconds = seconds.min(u32::from(c.u16()?) << 16 | u32::from(c.u16()?));
        let len = c.u16()?;
        let data = c.take(len as usize)?;
        match (kind, class) {
            (TYPE_A, CLASS_IN) => found.push(data.try_into().ok()?),
            (TYPE_CNAME, CLASS_IN) => {}
            _ => {}
        }
    }
    Some(Answer::Addresses(found, seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer to `question`: an alias, then an address.
    fn answer(question: &[u8]) -> Vec<u8> {
        let mut m = question.to_vec();
        m[2] = 0x81;
        m[3] = 0x80;
        m[7] = 2;
        m.extend([0xc0, 12, 0, 5, 0, 1, 0, 0, 1, 2, 0, 4, 1, b'x', 0xc0, 12]);
        m.extend([0xc0, 40, 0, 1, 0, 1, 0, 1, 0, 0, 0, 4, 93, 184, 216, 34]);
        m
    }

    #[test]
    fn asks_and_reads() {
        let q = question("example.com").unwrap();
        assert_eq!(&q[12..], b"\x07example\x03com\x00\x00\x01\x00\x01");
        let a = answer(&q);
        assert_eq!(parse(&a, &q), Some(Answer::Addresses(vec![[93, 184, 216, 34]], 258)));
        for n in 0..a.len() {
            assert_eq!(parse(&a[..n], &q), None, "cut at {n}");
        }
        let mut missing = a.clone();
        missing[3] = 0x83;
        assert_eq!(parse(&missing, &q), Some(Answer::NoSuchName));
        // An answer to another question.
        assert_eq!(parse(&a, &question("example.org").unwrap()), None);
        assert!(question("1.2.3.4").is_err() && question("a b").is_err());
    }

    #[test]
    fn damage_never_panics() {
        let q = question("example.com").unwrap();
        let a = answer(&q);
        for i in 0..a.len() {
            for v in 0..=255u8 {
                let mut m = a.clone();
                m[i] = v;
                let _ = parse(&m, &q);
            }
        }
    }
}
