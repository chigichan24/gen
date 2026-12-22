//! https URLs, the only URLs there are here.

use alloc::format;
use alloc::string::String;

/// The longest URL gen sends.
pub const MAX_LEN: usize = 4096;
pub const PORT: u16 = 443;

/// An absolute https URL with a DNS name for its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    host: String,
    port: u16,
    /// Path and query as sent, starting with '/'.
    target: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlError {
    /// Another scheme, http above all, or none.
    NotHttps,
    Host,
    Port,
    /// `user:password@`, which only ever disguises a host.
    UserInfo,
    /// A character that has no place in a URL.
    Character,
    TooLong,
}

impl UrlError {
    pub fn message(self) -> &'static str {
        match self {
            UrlError::NotHttps => "gen speaks only HTTPS: the URL must start with https://",
            UrlError::Host => "the URL's host must be a DNS name (not an IP address)",
            UrlError::Port => "the URL's port is not a number from 1 to 65535",
            UrlError::UserInfo => "a URL may not carry a user name or password",
            UrlError::Character => "the URL has a space or control character in it",
            UrlError::TooLong => "the URL is too long",
        }
    }
}

impl Url {
    pub fn parse(text: &str) -> Result<Url, UrlError> {
        if text.len() > MAX_LEN {
            return Err(UrlError::TooLong);
        }
        let rest = after_scheme(text).ok_or(UrlError::NotHttps)?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        if authority.contains('@') {
            return Err(UrlError::UserInfo);
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, parse_port(port.as_bytes()).ok_or(UrlError::Port)?),
            None => (authority, PORT),
        };
        if !is_dns_name(host.as_bytes()) {
            return Err(UrlError::Host);
        }
        // The fragment stays on the device.
        let tail = tail.split('#').next().unwrap_or("");
        let mut target = String::with_capacity(tail.len() + 1);
        if !tail.starts_with('/') {
            target.push('/');
        }
        for c in tail.chars() {
            match c {
                // A backslash means '/' to browsers and nothing to servers.
                c if c.is_ascii_control() || c == ' ' || c == '\\' => return Err(UrlError::Character),
                c if c.is_ascii() => target.push(c),
                c => {
                    // Japanese in a query, say: percent-encoded UTF-8.
                    let mut utf8 = [0; 4];
                    for b in c.encode_utf8(&mut utf8).bytes() {
                        target.push_str(&format!("%{b:02X}"));
                    }
                }
            }
        }
        Ok(Url { host: host.to_ascii_lowercase(), port, target })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    /// `host`, or `host:port` when the port is not 443.
    pub fn authority(&self) -> String {
        if self.port == PORT { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }

    /// `https://host[:port]`: whom the user allows gen to talk to.
    pub fn origin(&self) -> String {
        format!("https://{}", self.authority())
    }
}

impl core::fmt::Display for Url {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{}{}", self.origin(), self.target)
    }
}

/// What follows `https://`, in any case; `None` for anything else.
fn after_scheme(text: &str) -> Option<&str> {
    const SCHEME: &str = "https://";
    let head = text.get(..SCHEME.len())?;
    head.eq_ignore_ascii_case(SCHEME).then(|| &text[SCHEME.len()..])
}

fn parse_port(digits: &[u8]) -> Option<u16> {
    if digits.is_empty() || digits.len() > 5 {
        return None;
    }
    let mut n = 0u32;
    for d in digits {
        if !d.is_ascii_digit() {
            return None;
        }
        n = n * 10 + (d - b'0') as u32;
    }
    u16::try_from(n).ok().filter(|p| *p != 0)
}

/// A DNS host name: labels of letters, digits and inner hyphens, whose last
/// label is not a number (so never an IPv4 address). Names in other
/// scripts are written in their `xn--` form.
pub fn is_dns_name(name: &[u8]) -> bool {
    if name.is_empty() || name.len() > 253 {
        return false;
    }
    let mut label = 0;
    let mut previous = b'.';
    let mut has_letter = false;
    for &b in name {
        match b {
            b'.' if label == 0 || previous == b'-' => return false,
            b'.' => (label, has_letter) = (0, false),
            b'-' if label == 0 => return false,
            b'-' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => {
                has_letter |= b.is_ascii_alphabetic();
                label += 1;
                if label > 63 {
                    return false;
                }
            }
            _ => return false,
        }
        previous = b;
    }
    label > 0 && previous != b'-' && has_letter
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_https_urls() {
        let u = Url::parse("HTTPS://Example.COM/a/b?q=1#top").unwrap();
        assert_eq!((u.host(), u.port(), u.target()), ("example.com", 443, "/a/b?q=1"));
        assert_eq!(u.origin(), "https://example.com");
        let u = Url::parse("https://example.com:8443?q=東京").unwrap();
        assert_eq!((u.port(), u.target()), (8443, "/?q=%E6%9D%B1%E4%BA%AC"));
        assert_eq!(u.origin(), "https://example.com:8443");
        assert_eq!(Url::parse("https://example.com:443").unwrap().origin(), "https://example.com");
    }

    #[test]
    fn refuses_everything_that_is_not_https() {
        for s in ["http://example.com", "HTTP://example.com", "example.com", "//example.com", "ftp://example.com",
                  "https:/example.com", "https:example.com", " https://example.com", "ws://example.com", "", "httpſ://example.com"] {
            assert_eq!(Url::parse(s), Err(UrlError::NotHttps), "{s}");
        }
    }

    #[test]
    fn refuses_disguised_and_broken_hosts() {
        assert_eq!(Url::parse("https://bank.example@evil.example/"), Err(UrlError::UserInfo));
        for s in ["https://", "https:///x", "https://1.2.3.4/", "https://[::1]/", "https://a..b/", "https://-a.b/", "https://a-.b/",
                  "https://a.b./", "https://exa mple.com/", "https://例え.jp/", "https://evil.example\\.bank.example/"] {
            assert!(matches!(Url::parse(s), Err(UrlError::Host | UrlError::Port)), "{s}: {:?}", Url::parse(s));
        }
        for s in ["https://a.b:0/", "https://a.b:65536/", "https://a.b:/", "https://a.b:+1/", "https://a.b:000443/"] {
            assert_eq!(Url::parse(s), Err(UrlError::Port), "{s}");
        }
    }

    #[test]
    fn a_target_cannot_break_out_of_the_request_line() {
        for s in ["https://a.b/x y", "https://a.b/x\r\nHost: evil", "https://a.b/\t", "https://a.b/\\x"] {
            assert_eq!(Url::parse(s), Err(UrlError::Character), "{s:?}");
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// No other scheme gets through, whatever the first eight bytes are.
    #[kani::proof]
    #[kani::unwind(10)]
    fn only_https() {
        let bytes: [u8; 8] = kani::any();
        kani::assume(bytes.is_ascii());
        // SAFETY: ASCII is UTF-8.
        let text = unsafe { core::str::from_utf8_unchecked(&bytes) };
        let accepted = after_scheme(text).is_some();
        kani::cover!(accepted, "https:// is accepted");
        kani::cover!(!accepted, "other text is refused");
        if accepted {
            assert!(bytes[4] | 0x20 == b's' && bytes[5] == b':' && bytes[6] == b'/' && bytes[7] == b'/');
        }
    }

    /// A host that passes holds no byte that could end the name early or
    /// start something else: no '/', '@', ':', space, control or NUL.
    #[kani::proof]
    #[kani::unwind(8)]
    fn a_host_is_only_letters_digits_dots_and_hyphens() {
        let name: [u8; 6] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= name.len());
        let ok = is_dns_name(&name[..len]);
        kani::cover!(ok && len == 6, "a six-letter name passes");
        kani::cover!(!ok && len == 6, "and some do not");
        if ok {
            let i: usize = kani::any();
            kani::assume(i < len);
            assert!(name[i].is_ascii_alphanumeric() || name[i] == b'.' || name[i] == b'-');
        }
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn a_port_is_never_zero_and_never_wraps() {
        let digits: [u8; 6] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= digits.len());
        let port = parse_port(&digits[..len]);
        kani::cover!(port == Some(65535), "the largest port");
        kani::cover!(port.is_none(), "a refused port");
        assert!(port != Some(0));
    }
}
