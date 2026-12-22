//! The network (docs/network.md): an address by DHCP, TCP by smoltcp, and
//! on top of them one operation, `fetch`, an HTTPS request.
//!
//! TCP connections never leave this file, so no other code in gen, and no
//! Cell, can send a byte that is not TLS. In particular there is no
//! plaintext HTTP, and names are resolved over HTTPS too. What gen puts on
//! the wire is DHCP, ARP and TLS 1.3.
//!
//! gen uses the network only while a request runs. In between it sends
//! nothing and answers nothing, not even a ping, and every boot has a new
//! random hardware address.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use gen_https::{doh, Client, Error, Request, Response, Stream, Url};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{self, DeviceCapabilities, Medium};
use smoltcp::socket::{dhcpv4, tcp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{EthernetAddress, IpCidr, Ipv4Address, Ipv4Cidr};

use crate::entropy;
use crate::nic::{self, Nic, MAX_FRAME};

/// How long to wait for an address, a connection, and one whole exchange.
const ADDRESS_MS: i64 = 10_000;
const CONNECT_MS: i64 = 10_000;
/// Names kept at once, and for how long at most.
const MAX_NAMES: usize = 16;
const MAX_NAME_SECONDS: u32 = 300;
const EXCHANGE_MS: i64 = 30_000;

const RECEIVE_BUFFER: usize = 64 * 1024;
const SEND_BUFFER: usize = 16 * 1024;

struct Network {
    port: Port,
    interface: Interface,
    sockets: SocketSet<'static>,
    dhcp: SocketHandle,
    address: Option<Ipv4Cidr>,
    client: Client,
    /// Names looked up lately, their addresses, and until when they hold.
    names: Vec<(String, Vec<[u8; 4]>, Instant)>,
    /// When what was sent (negative) and received, for `speed`.
    trace: Option<Vec<(Instant, isize)>>,
}

/// `Nic` as smoltcp sees it.
struct Port(Box<dyn Nic>);

struct Received(Vec<u8>);
struct Transmit<'a>(&'a mut dyn Nic);

impl phy::RxToken for Received {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl phy::TxToken for Transmit<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0; len];
        let r = f(&mut frame);
        self.0.send(&frame);
        r
    }
}

impl phy::Device for Port {
    type RxToken<'a> = Received;
    type TxToken<'a> = Transmit<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Received, Transmit<'_>)> {
        let frame = self.0.receive()?;
        Some((Received(frame), Transmit(&mut *self.0)))
    }

    fn transmit(&mut self, _: Instant) -> Option<Transmit<'_>> {
        Some(Transmit(&mut *self.0))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ethernet;
        c.max_transmission_unit = MAX_FRAME;
        c
    }
}

static mut INTERFACES: Vec<Box<dyn Nic>> = Vec::new();
static mut NETWORK: Option<Network> = None;

fn now() -> Instant {
    let (count, freq): (u64, u64);
    // SAFETY: reads the generic timer's counter and frequency.
    unsafe {
        core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) count);
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq);
    }
    Instant::from_micros((count as u128 * 1_000_000 / freq as u128) as i64)
}

/// Look for network interfaces. Nothing is sent until a request.
/// Call after `debug_bridge::init`. Returns whether there is any.
pub fn init() -> bool {
    let found = nic::find();
    let any = !found.is_empty();
    // SAFETY: as in `network`; once, at boot.
    unsafe { *(&raw mut INTERFACES) = found };
    any
}

/// One more interface, found after boot. It comes before the others.
#[cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]
pub fn add(nic: Box<dyn Nic>) {
    // SAFETY: as in `network`.
    unsafe { (*(&raw mut INTERFACES)).insert(0, nic) };
}

/// An interface joined another network: choose again, with a new address.
#[cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]
pub fn renew() {
    // SAFETY: as in `network`; the user joins from gen's own screen, never
    // during a request.
    let (network, interfaces) = unsafe { (&mut *(&raw mut NETWORK), &mut *(&raw mut INTERFACES)) };
    if let Some(n) = network.take() {
        let nic = n.port.0;
        // Radios, which have an address of their own, before the rest.
        let i = if nic.address().is_some() { 0 } else { interfaces.len() };
        interfaces.insert(i, nic);
    }
}

/// Is there an interface with a network behind it?
pub fn connected() -> bool {
    // SAFETY: as in `network`.
    let (network, interfaces) = unsafe { (&*(&raw const NETWORK), &*(&raw const INTERFACES)) };
    network.as_ref().is_some_and(|n| n.port.0.connected()) || interfaces.iter().any(|n| n.connected())
}

/// The network, started on first use.
fn network() -> Result<&'static mut Network, Error> {
    // SAFETY: one core, and only the kernel's main flow (never an interrupt
    // handler, never re-entrantly) makes requests.
    let (network, interfaces) = unsafe { (&mut *(&raw mut NETWORK), &mut *(&raw mut INTERFACES)) };
    if network.as_ref().is_some_and(|n| !n.port.0.connected()) && interfaces.iter().any(|n| n.connected()) {
        renew();
    }
    if network.is_none() {
        let i = interfaces
            .iter()
            .position(|n| n.connected())
            .ok_or_else(|| Error(String::from("this device is not connected to a network")))?;
        let started = Network::new(interfaces, i)?;
        *network = Some(started);
    }
    let n = network.as_mut().expect("set above");
    if !n.port.0.connected() {
        return Err(Error(String::from("this device is not connected to a network")));
    }
    Ok(n)
}

fn random() -> Result<u64, Error> {
    entropy::u64().map_err(|e| Error(String::from(e)))
}

/// The date for checking certificates.
fn clock() -> Option<u64> {
    Some(crate::rtc::now())
}

#[cfg(not(feature = "test-network"))]
fn client() -> Result<Client, Error> {
    Ok(Client::new(clock))
}

#[cfg(feature = "test-network")]
fn client() -> Result<Client, Error> {
    crate::println!("gen: TEST BUILD: trusts only the test certificate authority");
    Client::trusting_only(clock, &[include_bytes!(env!("GEN_TEST_CA"))])
}

#[cfg(not(feature = "test-network"))]
const RESOLVERS: &[doh::Resolver] = &doh::RESOLVERS;

/// QEMU's user network shows the host at 10.0.2.2.
#[cfg(feature = "test-network")]
const RESOLVERS: &[doh::Resolver] =
    &[doh::Resolver { address: [10, 0, 2, 2], url: env!("GEN_TEST_RESOLVER") }];

impl Network {
    fn new(interfaces: &mut Vec<Box<dyn Nic>>, i: usize) -> Result<Network, Error> {
        let client = client()?;
        let mut mac: [u8; 6] = random()?.to_le_bytes()[..6].try_into().expect("six of eight bytes");
        mac[0] = mac[0] & 0xfc | 0x02; // one interface, locally administered
        let mac = interfaces[i].address().unwrap_or(mac);
        let mut config = Config::new(EthernetAddress(mac).into());
        config.random_seed = random()?;
        let mut port = Port(interfaces.remove(i));
        // What came in while gen was not listening is stale.
        while port.0.receive().is_some() {}
        let interface = Interface::new(config, &mut port, now());
        let mut sockets = SocketSet::new(Vec::new());
        let dhcp = sockets.add(dhcpv4::Socket::new());
        Ok(Network { port, interface, sockets, dhcp, address: None, client, names: Vec::new(), trace: None })
    }

    /// Move frames and timers on, and follow the DHCP lease.
    fn poll(&mut self) {
        self.interface.poll(now(), &mut self.port, &mut self.sockets);
        match self.sockets.get_mut::<dhcpv4::Socket>(self.dhcp).poll() {
            None => {}
            Some(dhcpv4::Event::Configured(c)) => {
                if self.address != Some(c.address) {
                    crate::println!("gen: network: address {}, router {:?}", c.address, c.router);
                }
                self.address = Some(c.address);
                let address = c.address;
                self.interface.update_ip_addrs(|a| {
                    a.clear();
                    let _ = a.push(IpCidr::Ipv4(address));
                });
                self.interface.routes_mut().remove_default_ipv4_route();
                if let Some(router) = c.router {
                    let _ = self.interface.routes_mut().add_default_ipv4_route(router);
                }
            }
            Some(dhcpv4::Event::Deconfigured) => {
                self.address = None;
                self.interface.update_ip_addrs(|a| a.clear());
                self.interface.routes_mut().remove_default_ipv4_route();
            }
        }
    }

    /// Poll until `ready` gives something, or fail with `what` at `deadline`.
    fn wait<R>(
        &mut self,
        deadline: Instant,
        what: &str,
        mut ready: impl FnMut(&mut Self) -> Option<Result<R, Error>>,
    ) -> Result<R, Error> {
        loop {
            self.poll();
            if let Some(r) = ready(self) {
                return r;
            }
            if now() > deadline || !self.port.0.connected() {
                return Err(Error(String::from(what)));
            }
            self.port.0.idle();
        }
    }

    /// One HTTPS exchange with the server at `address`.
    fn exchange(&mut self, address: [u8; 4], request: &Request) -> Result<Response, Error> {
        self.wait(now() + Duration::from_millis(ADDRESS_MS as u64), "the network gave this device no address", |n| {
            n.address.map(|_| Ok(()))
        })?;
        let mut socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; RECEIVE_BUFFER]),
            tcp::SocketBuffer::new(vec![0; SEND_BUFFER]),
        );
        let local = 49152 + (random()? % 16384) as u16;
        let remote = (Ipv4Address::from(address), request.url.port());
        // Every write is a whole flight of TLS: nothing follows to wait for.
        socket.set_nagle_enabled(false);
        self.note(0);
        socket
            .connect(self.interface.context(), remote, local)
            .map_err(|e| Error(format!("cannot connect: {e}")))?;
        let handle = self.sockets.add(socket);
        let result = self
            .wait(now() + Duration::from_millis(CONNECT_MS as u64), "the server does not answer", |n| {
                let s = n.sockets.get_mut::<tcp::Socket>(handle);
                match s.state() {
                    tcp::State::SynSent | tcp::State::SynReceived => None,
                    tcp::State::Closed => Some(Err(Error(String::from("the server refused the connection")))),
                    _ => Some(Ok(())),
                }
            })
            .and_then(|()| {
                self.note(0);
                let deadline = now() + Duration::from_millis(EXCHANGE_MS as u64);
                let client = self.client.clone();
                client.fetch(&mut Connection { network: self, handle, deadline }, request)
            });
        // Reset instead of lingering: the answer is complete or useless.
        self.sockets.get_mut::<tcp::Socket>(handle).abort();
        self.poll();
        self.sockets.remove(handle);
        result
    }

    fn note(&mut self, bytes: isize) {
        if let Some(t) = self.trace.as_mut().filter(|t| t.len() < 64) {
            t.push((now(), bytes));
        }
    }

    /// `host`'s addresses, from memory or the first resolver that answers.
    fn resolve(&mut self, host: &str) -> Result<Vec<[u8; 4]>, Error> {
        self.names.retain(|(_, _, until)| *until > now());
        if let Some((_, addresses, _)) = self.names.iter().find(|(name, ..)| name == host) {
            return Ok(addresses.clone());
        }
        let (addresses, seconds) = self.look_up(host)?;
        if self.names.len() == MAX_NAMES {
            self.names.remove(0);
        }
        let until = now() + Duration::from_secs(u64::from(seconds.min(MAX_NAME_SECONDS)));
        self.names.push((String::from(host), addresses.clone(), until));
        Ok(addresses)
    }

    fn look_up(&mut self, host: &str) -> Result<(Vec<[u8; 4]>, u32), Error> {
        let question = doh::question(host)?;
        let mut last = Error(String::new());
        for r in RESOLVERS {
            let url = Url::parse(r.url).map_err(|e| Error(String::from(e.message())))?;
            match self.exchange(r.address, &doh::request(&url, &question)) {
                // An answer is final, also "no such host".
                Ok(response) => {
                    // This device's clock may be wrong. Put it right
                    // before the certificate the user cares about is checked.
                    if let Some(date) = response.header("date").and_then(gen_https::date::parse) {
                        crate::rtc::correct(date);
                    }
                    return doh::addresses(&response, &question).map_err(|e| Error(format!("{host}: {e}")));
                }
                Err(e) => {
                    crate::println!("gen: network: name server {}: {e}", url.host());
                    last = e;
                }
            }
        }
        Err(Error(format!("cannot look up {host}: {last}")))
    }
}

/// A TCP connection, only ever given to the TLS client.
struct Connection<'a> {
    network: &'a mut Network,
    handle: SocketHandle,
    deadline: Instant,
}

const TOO_SLOW: &str = "the server took too long";

impl Stream for Connection<'_> {
    fn write_all(&mut self, mut bytes: &[u8]) -> Result<(), Error> {
        let handle = self.handle;
        while !bytes.is_empty() {
            let n = self.network.wait(self.deadline, TOO_SLOW, |n| {
                let s = n.sockets.get_mut::<tcp::Socket>(handle);
                if !s.may_send() {
                    return Some(Err(Error(String::from("the server closed the connection"))));
                }
                match s.send_slice(bytes) {
                    Ok(0) => None,
                    Ok(sent) => Some(Ok(sent)),
                    Err(e) => Some(Err(Error(format!("cannot send: {e}")))),
                }
            })?;
            self.network.note(-(n as isize));
            bytes = &bytes[n..];
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        let handle = self.handle;
        let got = self.network.wait(self.deadline, TOO_SLOW, |n| {
            let s = n.sockets.get_mut::<tcp::Socket>(handle);
            if s.can_recv() {
                return Some(s.recv_slice(buf).map_err(|e| Error(format!("cannot receive: {e}"))));
            }
            // Closed by the server and drained, or reset.
            (!s.may_recv()).then_some(Ok(0))
        })?;
        self.network.note(got as isize);
        Ok(got)
    }
}

/// Read up to `max` bytes from `url` and throw them away, to measure the
/// network (`adb shell net speed`). Only from a server the user already
/// allowed for good: this asks nobody.
pub fn speed(url: &Url, max: usize) {
    use core::cell::Cell;
    let origin = url.origin();
    if crate::function::registry().server_verdict(origin.clone()).1 != crate::permission::Verdict::Run {
        crate::println!("gen: speed: the user has not allowed {origin}; ask gen to read a page there first");
        return;
    }
    let start = now();
    let (bytes, first) = (Cell::new(0usize), Cell::new(None));
    let take = |piece: &[u8]| {
        if first.get().is_none() {
            first.set(Some(now()));
        }
        bytes.set(bytes.get() + piece.len());
    };
    if let Ok(n) = network() {
        n.trace = Some(Vec::new());
    }
    let result = fetch(&Request { body_to: Some(&take), ..Request::get(url, max) });
    let end = now();
    let began = first.get().unwrap_or(end);
    let (to_first, body) = ((began - start).total_millis(), (end - began).total_millis());
    crate::println!(
        "gen: speed: {} from {origin}: first byte after {to_first} ms, {} bytes in {body} ms more, {} KB/s",
        match &result {
            Ok(r) => format!("{}", r.status),
            Err(e) => format!("stopped ({e})"),
        },
        bytes.get(),
        bytes.get() as u64 / body.max(1)
    );
    // Where the time went: "0" is a connection asked for and made, then
    // what was sent (-) and received (+), each at its millisecond.
    let trace = network().ok().and_then(|n| n.trace.take()).unwrap_or_default();
    let steps: Vec<String> = trace.iter().map(|(at, bytes)| format!("{}:{bytes:+}", (*at - start).total_millis())).collect();
    crate::println!("gen: speed: {}", steps.join(" "));
    // Two connections take some 200 random bytes.
    let asked = now();
    let ok = entropy::fill(&mut [0; 200]).is_ok();
    crate::println!("gen: speed: 200 random bytes ({ok}) in {} us", (now() - asked).total_micros());
}

/// Send an HTTPS request and read the answer.
pub fn fetch(request: &Request) -> Result<Response, Error> {
    let network = network()?;
    let mut last = Error(String::from("the host has no address"));
    for address in network.resolve(request.url.host())?.into_iter().take(3) {
        // A GET may be tried again at the next address; a POST may have
        // arrived, so it is sent once.
        match network.exchange(address, request) {
            Ok(response) => return Ok(response),
            Err(e) => last = e,
        }
        if request.body.is_some() {
            break;
        }
    }
    // The server may have moved.
    network.names.retain(|(name, ..)| name != request.url.host());
    Err(last)
}
