//! The client against real TLS servers on this machine: one honest, and one
//! for each way a server or a network can be wrong.

#![allow(deprecated)] // ring's provider, for lacking post-quantum key exchange

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use gen_https::{Client, Error, Request, Response, Stream, Url};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, date_time_ymd};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, SupportedProtocolVersion};

/// 2026-12-22.
const NOW: u64 = 1_797_897_600;

fn now() -> Option<u64> {
    Some(NOW)
}

struct Ca {
    der: Vec<u8>,
    issuer: Issuer<'static, KeyPair>,
}

fn ca() -> Ca {
    ca_named("gen test authority")
}

fn ca_named(name: &str) -> Ca {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec![]).unwrap();
    params.distinguished_name.push(rcgen::DnType::CommonName, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let der = params.self_signed(&key).unwrap().der().to_vec();
    Ca { der, issuer: Issuer::new(params, key) }
}

type Chain = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

fn leaf(ca: &Ca, host: &str, from: i32, to: i32) -> Chain {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec![host.to_string()]).unwrap();
    params.not_before = date_time_ymd(from, 1, 1);
    params.not_after = date_time_ymd(to, 1, 1);
    let cert = params.signed_by(&key, &ca.issuer).unwrap();
    (vec![cert.der().clone()], PrivateKeyDer::Pkcs8(key.serialize_der().into()))
}

/// A TCP connection that remembers what the client wrote.
struct Tcp {
    stream: TcpStream,
    written: Vec<u8>,
}

impl Stream for Tcp {
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.written.extend_from_slice(bytes);
        self.stream.write_all(bytes).map_err(|e| Error(e.to_string()))
    }
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        self.stream.read(buf).map_err(|e| Error(e.to_string()))
    }
}

fn listen(serve: impl FnOnce(TcpStream) + Send + 'static) -> TcpStream {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || serve(listener.accept().unwrap().0));
    TcpStream::connect(address).unwrap()
}

struct Outcome {
    result: Result<Response, Error>,
    /// What the server read from inside TLS, and what went over the wire.
    seen: Vec<u8>,
    wire: Vec<u8>,
}

/// One request to a TLS server with `chain`, which answers `reply` and then
/// closes, inside TLS (`clean`) or by just dropping the connection.
fn exchange(
    trusted: &Ca,
    clock: fn() -> Option<u64>,
    chain: Chain,
    versions: &[&'static SupportedProtocolVersion],
    reply: Vec<u8>,
    clean: bool,
    request: &Request,
) -> Outcome {
    let mut config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain.0, chain.1)
        .unwrap();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (log, expected) = (seen.clone(), request.body.map_or(0, |(_, b)| b.len()));
    let (done, finished) = std::sync::mpsc::channel();
    let stream = listen(move |mut tcp| {
        let mut tls = ServerConnection::new(Arc::new(config)).unwrap();
        let mut got = Vec::new();
        let mut buf = [0; 4096];
        let head_end = |g: &[u8]| g.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4);
        while head_end(&got).is_none_or(|end| got.len() < end + expected) {
            match rustls::Stream::new(&mut tls, &mut tcp).read(&mut buf) {
                Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
        *log.lock().unwrap() = got.clone();
        if !got.is_empty() {
            let _ = rustls::Stream::new(&mut tls, &mut tcp).write_all(&reply);
            if clean {
                tls.send_close_notify();
                let _ = tls.complete_io(&mut tcp);
            }
        }
        let _ = done.send(());
    });
    let mut tcp = Tcp { stream, written: Vec::new() };
    let result = Client::trusting_only(clock, &[&trusted.der]).unwrap().fetch(&mut tcp, request);
    drop(tcp.stream);
    let _ = finished.recv();
    let seen = seen.lock().unwrap().clone();
    Outcome { result, seen, wire: tcp.written }
}

const TLS13: &[&SupportedProtocolVersion] = &[&rustls::version::TLS13];
const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";

fn url() -> Url {
    Url::parse("https://good.example/secret-path").unwrap()
}

#[test]
fn an_honest_server() {
    let ca = ca();
    let url = url();
    let o = exchange(&ca, now, leaf(&ca, "good.example", 2026, 2028), TLS13, OK.to_vec(), true, &Request::get(&url, 100));
    assert_eq!(o.result.unwrap().body, b"hello");
    assert!(o.seen.starts_with(b"GET /secret-path HTTP/1.1\r\nHost: good.example\r\n"));
    // On the wire: TLS records only, and nothing of the request to read.
    let mut at = 0;
    while at < o.wire.len() {
        assert!((20..=23).contains(&o.wire[at]) && o.wire[at + 1] == 3, "a TLS record at {at}");
        at += 5 + u16::from_be_bytes([o.wire[at + 3], o.wire[at + 4]]) as usize;
    }
    assert_eq!(at, o.wire.len());
    assert!(!o.wire.windows(6).any(|w| w == b"secret"));
}

#[test]
fn large_bodies_both_ways() {
    let ca = ca();
    let url = url();
    let body: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let mut reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    reply.extend_from_slice(&body);
    let request = Request { body: Some(("application/octet-stream", &body)), ..Request::get(&url, 1 << 20) };
    let o = exchange(&ca, now, leaf(&ca, "good.example", 2026, 2028), TLS13, reply, true, &request);
    assert!(o.result.unwrap().body == body);
    assert!(o.seen.ends_with(&body));
}

/// Each server gen must refuse, before it has sent a word of the request.
#[test]
fn servers_gen_refuses() {
    let (ca, stranger) = (ca(), ca_named("a stranger"));
    let url = url();
    let get = Request::get(&url, 100);
    let no_clock: fn() -> Option<u64> = || None;
    let good = || leaf(&ca, "good.example", 2026, 2028);
    for (what, clock, chain, versions, message) in [
        ("another host's certificate", now as fn() -> Option<u64>, leaf(&ca, "evil.example", 2026, 2028), TLS13, "for another host"),
        ("an expired certificate", now, leaf(&ca, "good.example", 2020, 2021), TLS13, "expired"),
        ("a certificate from the future", now, leaf(&ca, "good.example", 2027, 2028), TLS13, "not valid yet"),
        ("an unknown authority", now, leaf(&stranger, "good.example", 2026, 2028), TLS13, "not from an authority"),
        ("no date on the device", no_clock, good(), TLS13, "does not know the date"),
        ("TLS 1.2", now, good(), &[&rustls::version::TLS12][..], "TLS 1.3"),
    ] {
        let o = exchange(&ca, clock, chain, versions, OK.to_vec(), true, &get);
        let e = o.result.expect_err(what);
        assert!(e.0.contains(message), "{what}: {e}");
        assert!(o.seen.is_empty(), "{what}: the request was sent");
    }
}

/// Mozilla's roots do not vouch for a certificate made here.
#[test]
fn the_real_client_does_not_trust_a_test_authority() {
    let ca = ca();
    let (chain, key) = leaf(&ca, "good.example", 2026, 2028);
    let config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(TLS13).unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key).unwrap();
    let stream = listen(move |mut tcp| {
        let mut tls = ServerConnection::new(Arc::new(config)).unwrap();
        let _ = tls.complete_io(&mut tcp);
    });
    let url = url();
    let e = Client::new(now).fetch(&mut Tcp { stream, written: Vec::new() }, &Request::get(&url, 1)).unwrap_err();
    assert!(e.0.contains("not from an authority"), "{e}");
}

/// A server that speaks plain HTTP gets a TLS hello and no request.
#[test]
fn a_plaintext_server() {
    let stream = listen(|mut tcp| {
        let mut buf = [0; 4096];
        let _ = tcp.read(&mut buf);
        let _ = tcp.write_all(OK);
    });
    let mut tcp = Tcp { stream, written: Vec::new() };
    let url = url();
    let e = Client::new(now).fetch(&mut tcp, &Request::get(&url, 100)).unwrap_err();
    assert!(e.0.contains("does not speak TLS"), "{e}");
    assert!(!tcp.written.windows(4).any(|w| w == b"GET "));
}

/// A connection cut on the way must not pass for a complete answer.
#[test]
fn a_cut_connection() {
    let ca = ca();
    let url = url();
    let reply = b"HTTP/1.1 200 OK\r\n\r\nhalf of it".to_vec();
    let run = |clean| {
        let chain = leaf(&ca, "good.example", 2026, 2028);
        exchange(&ca, now, chain, TLS13, reply.clone(), clean, &Request::get(&url, 100)).result
    };
    assert_eq!(run(true).unwrap().body, b"half of it");
    assert!(run(false).is_err());
}

/// http:// in a redirect is only text to gen: the client has no way to go there.
#[test]
fn a_redirect_is_not_followed() {
    let ca = ca();
    let url = url();
    let reply = b"HTTP/1.1 301 Moved\r\nLocation: http://good.example/\r\nContent-Length: 0\r\n\r\n".to_vec();
    let o = exchange(&ca, now, leaf(&ca, "good.example", 2026, 2028), TLS13, reply, true, &Request::get(&url, 100));
    let r = o.result.unwrap();
    assert_eq!((r.status, r.header("location")), (301, Some("http://good.example/")));
    assert!(Url::parse(r.header("location").unwrap()).is_err());
}
