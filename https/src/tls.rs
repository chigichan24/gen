//! TLS 1.3 over a `Stream`, with rustls' unbuffered API (the one that needs
//! no std), and one HTTPS exchange over it.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use rustls::client::{Resumption, UnbufferedClientConnection};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::time_provider::TimeProvider;
use rustls::unbuffered::{ConnectionState, EncodeError, EncryptError, UnbufferedStatus};
use rustls::{AlertDescription, CertificateError, ClientConfig, RootCertStore};

use crate::http1::{self, Reader};
use crate::{Error, Request, Response, Stream};

/// Room for the largest TLS record a server may send, and one more read.
const INCOMING: usize = 2 * (16 * 1024 + 256 + 5);
/// Plaintext per record sent.
const RECORD: usize = 16 * 1024;

/// The date now, in seconds since 1970; `None` while the device does not
/// know it. Certificates cannot be checked without it.
pub type Clock = fn() -> Option<u64>;

#[derive(Debug)]
struct Date(Clock);

impl TimeProvider for Date {
    fn current_time(&self) -> Option<UnixTime> {
        (self.0)().map(|s| UnixTime::since_unix_epoch(core::time::Duration::from_secs(s)))
    }
}

/// The HTTPS client: whom it trusts and what it speaks. Make one and keep it.
#[derive(Clone)]
pub struct Client {
    config: Arc<ClientConfig>,
}

impl Client {
    /// A client that trusts the certificate authorities Mozilla trusts.
    pub fn new(clock: Clock) -> Client {
        Self::with_roots(clock, webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect())
    }

    /// A client that trusts only `roots` (DER), for tests against a server
    /// on the same machine.
    pub fn trusting_only(clock: Clock, roots: &[&[u8]]) -> Result<Client, Error> {
        let mut store = RootCertStore::empty();
        for der in roots {
            store.add(CertificateDer::from(*der)).map_err(|e| Error(format!("a root certificate is damaged: {e}")))?;
        }
        Ok(Self::with_roots(clock, store))
    }

    fn with_roots(clock: Clock, roots: RootCertStore) -> Client {
        let provider = Arc::new(rustls_rustcrypto::provider());
        let mut config = ClientConfig::builder_with_details(provider, Arc::new(Date(clock)))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("the provider has TLS 1.3 cipher suites")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        // Nothing about past connections is kept or sent.
        config.resumption = Resumption::disabled();
        Client { config: Arc::new(config) }
    }

    /// Send `request` over a fresh connection to its URL's host and read
    /// the response. The request leaves only once the certificate was
    /// verified for that host.
    pub fn fetch(&self, stream: &mut dyn Stream, request: &Request) -> Result<Response, Error> {
        let plaintext = http1::write_request(request)?;
        let name = ServerName::try_from(String::from(request.url.host()))
            .map_err(|_| Error(String::from("the URL's host is not a DNS name")))?;
        let connection = UnbufferedClientConnection::new(self.config.clone(), name).map_err(tls_error)?;
        Exchange { connection, incoming: vec![0; INCOMING], used: 0, outgoing: Vec::new() }.run(
            stream,
            &plaintext,
            Reader::giving(request.max_body, request.body_to),
        )
    }
}

struct Exchange {
    connection: UnbufferedClientConnection,
    /// Bytes from the server; the first `used` are not consumed yet.
    incoming: Vec<u8>,
    used: usize,
    /// TLS records not yet written to the stream.
    outgoing: Vec<u8>,
}

/// What to do after one step of the TLS state machine.
enum Next {
    Again,
    Read,
    /// The server closed inside TLS: nothing was cut off.
    Closed,
}

impl Exchange {
    fn run(mut self, stream: &mut dyn Stream, request: &[u8], mut reader: Reader<'_>) -> Result<Response, Error> {
        let mut unsent = request;
        loop {
            let UnbufferedStatus { discard, state } = self.connection.process_tls_records(&mut self.incoming[..self.used]);
            let mut consumed = discard;
            let next = match state {
                Ok(ConnectionState::ReadTraffic(mut traffic)) => {
                    while let Some(record) = traffic.next_record() {
                        let record = record.map_err(tls_error)?;
                        consumed += record.discard;
                        reader.push(record.payload)?;
                    }
                    Ok(Next::Again)
                }
                Ok(ConnectionState::EncodeTlsData(mut data)) => {
                    append(&mut self.outgoing, |out| {
                        data.encode(out).map_err(|e| match e {
                            EncodeError::InsufficientSize(s) => Err(s.required_size),
                            e => Ok(Error(format!("TLS: {e}"))),
                        })
                    })
                    .map(|_| Next::Again)
                }
                Ok(ConnectionState::TransmitTlsData(data)) => {
                    let sent = stream.write_all(&self.outgoing);
                    self.outgoing.clear();
                    data.done();
                    sent.map(|_| Next::Again)
                }
                Ok(ConnectionState::BlockedHandshake) => Ok(Next::Read),
                Ok(ConnectionState::WriteTraffic(mut traffic)) => {
                    // The handshake is complete and the certificate valid.
                    while !unsent.is_empty() {
                        let (record, rest) = unsent.split_at(unsent.len().min(RECORD));
                        append(&mut self.outgoing, |out| encrypted(traffic.encrypt(record, out)))?;
                        unsent = rest;
                        stream.write_all(&self.outgoing)?;
                        self.outgoing.clear();
                    }
                    if reader.done() {
                        // Say goodbye; the answer is here either way.
                        let _ = append(&mut self.outgoing, |out| encrypted(traffic.queue_close_notify(out)))
                            .and_then(|_| stream.write_all(&self.outgoing));
                        return reader.finish(true);
                    }
                    Ok(Next::Read)
                }
                Ok(ConnectionState::PeerClosed | ConnectionState::Closed) => Ok(Next::Closed),
                Ok(_) => Err(Error(String::from("TLS: an unexpected state"))),
                // The connection is over. No alert goes out: rustls would have
                // to process the offending bytes again to send one, and
                // asserts that it never does.
                Err(e) => Err(tls_error(e)),
            }?;
            self.used = drop_front(&mut self.incoming, self.used, consumed);
            match next {
                Next::Again => {}
                Next::Closed => return reader.finish(true),
                Next::Read => {
                    if self.used == self.incoming.len() {
                        return Err(Error(String::from("TLS: the server sent a record that is too long")));
                    }
                    match stream.read(&mut self.incoming[self.used..])? {
                        0 => return reader.finish(false),
                        n => self.used += n,
                    }
                }
            }
        }
    }
}

fn encrypted(result: Result<usize, EncryptError>) -> Result<usize, Result<Error, usize>> {
    result.map_err(|e| match e {
        EncryptError::InsufficientSize(s) => Err(s.required_size),
        e => Ok(Error(format!("TLS: {e}"))),
    })
}

/// Let `write` add to `out`, growing it by what `write` says it needs.
fn append(
    out: &mut Vec<u8>,
    mut write: impl FnMut(&mut [u8]) -> Result<usize, Result<Error, usize>>,
) -> Result<(), Error> {
    let start = out.len();
    let mut room = 1024;
    for _ in 0..2 {
        out.resize(start + room, 0);
        match write(&mut out[start..]) {
            Ok(n) => {
                out.truncate(start + n);
                return Ok(());
            }
            Err(Err(required)) => room = required,
            Err(Ok(error)) => {
                out.truncate(start);
                return Err(error);
            }
        }
    }
    out.truncate(start);
    Err(Error(String::from("TLS: a record did not fit")))
}

fn drop_front(buf: &mut [u8], used: usize, n: usize) -> usize {
    buf.copy_within(n..used, 0);
    used - n
}

/// A TLS failure in words a person can act on.
fn tls_error(e: rustls::Error) -> Error {
    use rustls::Error as E;
    Error(match &e {
        E::InvalidCertificate(c) => match c {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
                String::from("the server's certificate has expired (or this device's date is wrong)")
            }
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                String::from("the server's certificate is not valid yet (or this device's date is wrong)")
            }
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                String::from("the server's certificate is for another host")
            }
            CertificateError::UnknownIssuer => {
                String::from("the server's certificate is not from an authority gen trusts")
            }
            c => format!("the server's certificate is not valid: {c:?}"),
        },
        E::FailedToGetCurrentTime => String::from("this device does not know the date, so it cannot check certificates"),
        E::InvalidMessage(_) => String::from("the server does not speak TLS"),
        E::PeerIncompatible(_) | E::AlertReceived(AlertDescription::ProtocolVersion | AlertDescription::HandshakeFailure) => {
            String::from("the server does not speak TLS 1.3")
        }
        e => format!("TLS: {e}"),
    })
}
