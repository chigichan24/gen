//! gen's HTTPS client.
//!
//! HTTPS is the only protocol gen speaks to the outside (docs/network.md),
//! and this crate is the only code in gen that writes to a connection. It
//! holds that line by construction:
//!
//! - `Url` has no scheme field. It is https, or it does not parse.
//! - `fetch` writes TLS 1.3 records to the stream and nothing else, and
//!   sends the request only after the server's certificate was verified for
//!   the URL's host against Mozilla's root certificates.
//! - A redirect is handed back, never followed, so a server cannot send
//!   gen anywhere, plaintext included.
//! - Names are resolved over HTTPS too (`doh`).
//!
//! It needs `alloc`, a byte stream (`Stream`), the date and randomness.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod date;
pub mod doh;
pub mod http1;
pub mod tls;
pub mod url;

use alloc::string::String;
use alloc::vec::Vec;

pub use http1::Response;
pub use tls::Client;
pub use url::Url;

/// What went wrong, in words for a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A connection to the server: TCP, or anything that carries bytes in
/// order. Both calls block, and fail once the caller's deadline passed.
pub trait Stream {
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Error>;
    /// Read at least one byte; `Ok(0)` when the server closed.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error>;
}

/// A request. GET without a body, POST with one.
pub struct Request<'a> {
    pub url: &'a Url,
    /// The `Accept` header.
    pub accept: &'a str,
    /// More headers, checked by `http1::write_request`.
    pub headers: &'a [(&'a str, &'a str)],
    /// Content type and bytes; makes the request a POST.
    pub body: Option<(&'a str, &'a [u8])>,
    /// Keep at most this much of the response's body.
    pub max_body: usize,
    /// Give the body to this as it arrives, up to `max_body`, and keep none
    /// of it in the response.
    pub body_to: Option<&'a dyn Fn(&[u8])>,
}

impl<'a> Request<'a> {
    pub fn get(url: &'a Url, max_body: usize) -> Self {
        Request { url, accept: "*/*", headers: &[], body: None, max_body, body_to: None }
    }
}

/// Bytes the client keeps while a request runs, beyond the body: the
/// largest TLS record, and a response head.
pub(crate) type Bytes = Vec<u8>;
