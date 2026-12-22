//! HTTP/1.1 as spoken inside TLS: one request, one response.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::{Bytes, Error, Request};

/// The largest response head gen reads.
pub const MAX_HEAD: usize = 32 * 1024;
/// The longest line around a chunk (its size, a trailer).
const MAX_CHUNK_LINE: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// Header names in lower case, in the order sent.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The body was longer than the request's `max_body`, and cut there.
    pub truncated: bool,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

fn is_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// May `v` stand as a header's value: visible ASCII, spaces and tabs?
fn is_value(v: &str) -> bool {
    v.bytes().all(|b| (0x20..0x7f).contains(&b) || b == b'\t')
}

/// Headers the client writes itself; a caller naming one could disagree
/// with what is sent.
const OWN: [&str; 7] =
    ["host", "connection", "content-length", "transfer-encoding", "accept", "accept-encoding", "content-type"];

/// The request's bytes. No header can carry a line break, so nobody can
/// slip a second request into the first.
pub fn write_request(r: &Request) -> Result<Bytes, Error> {
    let method = if r.body.is_some() { "POST" } else { "GET" };
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept-Encoding: identity\r\nUser-Agent: gen\r\n",
        r.url.target(),
        r.url.authority()
    );
    let mut add = |name: &str, value: &str| {
        if !is_token(name) || !is_value(value) {
            return Err(Error(format!("the header {name:?} cannot be sent")));
        }
        head.push_str(&format!("{name}: {value}\r\n"));
        Ok(())
    };
    add("Accept", r.accept)?;
    for (name, value) in r.headers {
        if OWN.iter().any(|o| o.eq_ignore_ascii_case(name)) {
            return Err(Error(format!("gen sets the header {name} itself")));
        }
        add(name, value)?;
    }
    if let Some((content_type, body)) = r.body {
        add("Content-Type", content_type)?;
        add("Content-Length", &body.len().to_string())?;
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    if let Some((_, body)) = r.body {
        bytes.extend_from_slice(body);
    }
    Ok(bytes)
}

enum State {
    Head,
    /// This many bytes of body are left.
    Length(u64),
    ChunkSize,
    ChunkData(u64),
    /// The line break after a chunk's data.
    ChunkEnd,
    Trailers,
    UntilClose,
    Done,
}

/// Reads a response as it arrives, in pieces of any size.
pub struct Reader<'a> {
    state: State,
    /// Bytes of a head or line that is not complete yet.
    pending: Bytes,
    max_body: usize,
    /// Bytes of body so far, and who gets them if not the response.
    seen: usize,
    body_to: Option<&'a dyn Fn(&[u8])>,
    response: Response,
}

fn bad(what: &str) -> Error {
    Error(format!("the server's answer is not valid HTTP: {what}"))
}

impl<'a> Reader<'a> {
    pub fn new(max_body: usize) -> Self {
        Self::giving(max_body, None)
    }

    /// As `new`, but the body goes to `body_to`, if any, piece by piece.
    pub fn giving(max_body: usize, body_to: Option<&'a dyn Fn(&[u8])>) -> Self {
        Reader {
            state: State::Head,
            pending: Vec::new(),
            max_body,
            seen: 0,
            body_to,
            response: Response { status: 0, headers: Vec::new(), body: Vec::new(), truncated: false },
        }
    }

    /// The response is complete, or as much of it as was asked for.
    pub fn done(&self) -> bool {
        matches!(self.state, State::Done) || self.response.truncated
    }

    /// Take the next bytes the server sent.
    pub fn push(&mut self, mut bytes: &[u8]) -> Result<(), Error> {
        while !bytes.is_empty() && !self.done() {
            match self.state {
                State::Head => {
                    let Some(head) = self.take_until(&mut bytes, b"\r\n\r\n", MAX_HEAD)? else { return Ok(()) };
                    self.head(&head)?;
                }
                State::Length(left) => {
                    let n = self.keep(&mut bytes, left);
                    self.state = if left == n { State::Done } else { State::Length(left - n) };
                }
                State::ChunkSize => {
                    let Some(line) = self.take_until(&mut bytes, b"\r\n", MAX_CHUNK_LINE)? else { return Ok(()) };
                    self.state = match chunk_size(&line).ok_or_else(|| bad("a chunk's size"))? {
                        0 => State::Trailers,
                        n => State::ChunkData(n),
                    };
                }
                State::ChunkData(left) => {
                    let n = self.keep(&mut bytes, left);
                    self.state = if left == n { State::ChunkEnd } else { State::ChunkData(left - n) };
                }
                State::ChunkEnd => {
                    let Some(line) = self.take_until(&mut bytes, b"\r\n", 2)? else { return Ok(()) };
                    if !line.is_empty() {
                        return Err(bad("a chunk longer than its size"));
                    }
                    self.state = State::ChunkSize;
                }
                State::Trailers => {
                    let Some(line) = self.take_until(&mut bytes, b"\r\n", MAX_CHUNK_LINE)? else { return Ok(()) };
                    if line.is_empty() {
                        self.state = State::Done;
                    }
                }
                State::UntilClose => {
                    self.keep(&mut bytes, u64::MAX);
                }
                State::Done => {}
            }
        }
        Ok(())
    }

    /// The server ended the connection. `clean` says it did so inside TLS
    /// (close_notify): without that, anyone on the way could have cut the
    /// connection, and a body that ends with it may be missing its end.
    pub fn finish(mut self, clean: bool) -> Result<Response, Error> {
        if matches!(self.state, State::UntilClose) && clean {
            self.state = State::Done;
        }
        if self.done() {
            return Ok(self.response);
        }
        Err(Error(String::from("the connection ended before the whole answer arrived")))
    }

    /// Collect bytes up to `end` across pushes; `None` if it has not come.
    fn take_until(&mut self, bytes: &mut &[u8], end: &[u8], max: usize) -> Result<Option<Bytes>, Error> {
        while let Some((&b, rest)) = bytes.split_first() {
            *bytes = rest;
            self.pending.push(b);
            if self.pending.ends_with(end) {
                let mut line = core::mem::take(&mut self.pending);
                line.truncate(line.len() - end.len());
                return Ok(Some(line));
            }
            if self.pending.len() >= max {
                return Err(bad("a header or line that is too long"));
            }
        }
        Ok(None)
    }

    /// Keep up to `left` bytes of body, and no more than `max_body`.
    fn keep(&mut self, bytes: &mut &[u8], left: u64) -> u64 {
        let n = usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len());
        let room = self.max_body - self.seen;
        let piece = &bytes[..n.min(room)];
        self.seen += piece.len();
        match self.body_to {
            Some(take) => take(piece),
            None => self.response.body.extend_from_slice(piece),
        }
        self.response.truncated |= n > room;
        *bytes = &bytes[n..];
        n as u64
    }

    fn head(&mut self, head: &[u8]) -> Result<(), Error> {
        let text = core::str::from_utf8(head).map_err(|_| bad("a header that is not text"))?;
        let mut lines = text.split("\r\n");
        let status = status(lines.next().unwrap_or("")).ok_or_else(|| bad("its first line"))?;
        let mut headers = Vec::new();
        for line in lines {
            let (name, value) = line.split_once(':').ok_or_else(|| bad("a header without a colon"))?;
            if !is_token(name) || value.bytes().any(|b| b < 0x20 && b != b'\t') {
                return Err(bad("a header"));
            }
            headers.push((name.to_ascii_lowercase(), String::from(value.trim_matches([' ', '\t']))));
        }
        if (100..200).contains(&status) {
            if status == 101 {
                return Err(bad("a protocol switch gen did not ask for"));
            }
            return Ok(()); // interim; the real head follows
        }
        self.response.status = status;
        self.response.headers = headers;
        let all = |name: &str| self.response.headers.iter().filter(|(n, _)| n == name).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
        if all("content-encoding").iter().any(|v| !v.eq_ignore_ascii_case("identity")) {
            return Err(Error(String::from("the server compressed its answer, which gen did not ask for")));
        }
        let (coding, length) = (all("transfer-encoding"), all("content-length"));
        self.state = match (coding.as_slice(), length.as_slice()) {
            _ if status == 204 || status == 304 => State::Done,
            ([], []) => State::UntilClose,
            ([one], []) if one.eq_ignore_ascii_case("chunked") => State::ChunkSize,
            ([], [first, rest @ ..]) if rest.iter().all(|v| v == first) => {
                match decimal(first).ok_or_else(|| bad("its length"))? {
                    0 => State::Done,
                    n => State::Length(n),
                }
            }
            // Two answers to where the body ends: refuse to choose.
            _ => return Err(bad("its length is ambiguous")),
        };
        Ok(())
    }
}

fn status(line: &str) -> Option<u16> {
    let rest = line.strip_prefix("HTTP/1.1 ").or_else(|| line.strip_prefix("HTTP/1.0 "))?;
    let code = rest.split(' ').next()?;
    (code.len() == 3).then(|| decimal(code)).flatten().filter(|n| *n >= 100).map(|n| n as u16)
}

fn decimal(s: &str) -> Option<u64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten()
}

/// The size in a chunk's first line, before any extension.
fn chunk_size(line: &[u8]) -> Option<u64> {
    let digits = line.split(|b| *b == b';').next()?;
    let digits = digits.trim_ascii_end();
    if digits.is_empty() || digits.len() > 15 {
        return None;
    }
    let mut n = 0u64;
    for &d in digits {
        n = n << 4 | (d as char).to_digit(16)? as u64;
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Url;

    /// Read `bytes` whole, byte by byte, and cut in two at every place:
    /// how the bytes arrive must not matter.
    fn read(bytes: &[u8], max: usize, clean: bool) -> Result<Response, Error> {
        let run = |pieces: &[&[u8]]| {
            let mut r = Reader::new(max);
            for p in pieces {
                r.push(p)?;
            }
            r.finish(clean)
        };
        let whole = run(&[bytes]);
        assert_eq!(run(&bytes.chunks(1).collect::<Vec<_>>()), whole);
        for at in 0..bytes.len() {
            assert_eq!(run(&[&bytes[..at], &bytes[at..]]), whole, "cut at {at}");
        }
        whole
    }

    #[test]
    fn a_body_given_away_is_not_kept() {
        let got = core::cell::RefCell::new(Vec::new());
        let take = |b: &[u8]| got.borrow_mut().extend_from_slice(b);
        let answer = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n4\r\ndefg\r\n0\r\n\r\n";
        for (max, want, cut) in [(100, &b"abcdefg"[..], false), (5, b"abcde", true)] {
            got.borrow_mut().clear();
            let mut r = Reader::giving(max, Some(&take));
            for b in answer.chunks(3) {
                r.push(b).unwrap();
            }
            assert!(r.done());
            let r = r.finish(true).unwrap();
            assert_eq!((r.status, r.body.len(), r.truncated), (200, 0, cut));
            assert_eq!(*got.borrow(), want);
        }
    }

    #[test]
    fn reads_bodies_of_each_kind() {
        let r = read(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhello", 100, false).unwrap();
        assert_eq!((r.status, r.body.as_slice(), r.header("content-type")), (200, &b"hello"[..], Some("text/plain")));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4;x=1\r\nhell\r\n1\r\no\r\n0\r\nT: 1\r\n\r\n";
        assert_eq!(read(chunked, 100, false).unwrap().body, b"hello");
        assert_eq!(read(b"HTTP/1.1 200 OK\r\n\r\nhello", 100, true).unwrap().body, b"hello");
        assert_eq!(read(b"HTTP/1.1 204 No Content\r\n\r\n", 100, false).unwrap().body, b"");
        assert_eq!(read(b"HTTP/1.1 103 Early\r\nLink: x\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", 9, false).unwrap().status, 200);
    }

    #[test]
    fn a_cut_answer_is_an_error() {
        for (bytes, clean) in [
            (&b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nhello"[..], true),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n", true),
            (b"HTTP/1.1 200 OK\r\n\r\nhello", false),
            (b"HTTP/1.1 200 OK\r\nConte", true),
            (b"", true),
        ] {
            assert!(read(bytes, 100, clean).is_err(), "{:?}", String::from_utf8_lossy(bytes));
        }
    }

    #[test]
    fn keeps_no_more_than_asked() {
        let r = read(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello", 3, false).unwrap();
        assert_eq!((r.body.as_slice(), r.truncated), (&b"hel"[..], true));
        let r = read(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello", 5, false).unwrap();
        assert!(!r.truncated);
    }

    #[test]
    fn refuses_ambiguous_and_broken_answers() {
        for head in [
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nTransfer-Encoding: chunked",
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6",
            "HTTP/1.1 200 OK\r\nContent-Length: +5",
            "HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999999",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked",
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip",
            "HTTP/1.1 200 OK\r\nBad Name: x",
            "HTTP/1.1 200 OK\r\nnocolon",
            "HTTP/1.1 101 Switching",
            "HTTP/2 200",
            "SSH-2.0-OpenSSH",
        ] {
            assert!(read(format!("{head}\r\n\r\nhello").as_bytes(), 100, true).is_err(), "{head}");
        }
        assert!(read(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhello\r\n", 100, true).is_err());
        assert!(read(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffffff\r\n", 100, true).is_err());
        let mut r = Reader::new(1);
        assert!(r.push(&[b'a'; MAX_HEAD + 1]).is_err());
    }

    #[test]
    fn writes_requests() {
        let url = Url::parse("https://example.com:8443/a?b").unwrap();
        let mut r = Request { headers: &[("X-Key", "v")], body: Some(("text/plain", b"hi")), ..Request::get(&url, 0) };
        let text = String::from_utf8(write_request(&r).unwrap()).unwrap();
        assert!(text.starts_with("POST /a?b HTTP/1.1\r\nHost: example.com:8443\r\n"), "{text}");
        assert!(text.contains("\r\nX-Key: v\r\n") && text.ends_with("Content-Length: 2\r\n\r\nhi"), "{text}");
        r.headers = &[];
        r.accept = "a\nb";
        assert!(write_request(&r).is_err());
        r.accept = "*/*";
        for bad in &[[("X", "a\r\nHost: evil")], [("X\r\nY", "a")], [("host", "evil")], [("Content-Length", "0")], [("", "")]] {
            r.headers = bad;
            assert!(write_request(&r).is_err(), "{bad:?}");
        }
    }
}
