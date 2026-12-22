//! The Pixel 8's USB port as a USB device with one adb interface (class
//! 0xff, subclass 0x42, protocol 0x01: one bulk IN, one bulk OUT), so the
//! host's own `adb` can talk to gen's debug bridge.
//!
//! The controller is a Synopsys DWC_usb31 in Fastboot's state: after
//! `fastboot boot` the bootloader leaves the link, the eUSB2 PHY and the
//! core powered and clocked, in device mode, only stopped. gen soft-resets
//! the device core, points it at its own event buffer and transfer blocks,
//! and runs it at high speed, polled (no interrupt).
//!
//! DMA memory: the core reaches RAM through an S2MPU whose permissions the
//! bootloader set up for its own Fastboot buffers. gen therefore places its
//! buffers right where the bootloader's event buffer was (left in
//! GEVNTADR), in RAM below 4 GiB that gen maps as device memory: no cache
//! maintenance is needed, and every access is a volatile 8- or 32-bit one.

use alloc::vec::Vec;

use crate::println;
use crate::zuma::{delay_us, wait_for};

const DWC3: usize = 0x1121_0000;
const GCTL: usize = DWC3 + 0xC110;
const GEVNTADRLO: usize = DWC3 + 0xC400;
const GEVNTADRHI: usize = DWC3 + 0xC404;
const GEVNTSIZ: usize = DWC3 + 0xC408;
const GEVNTCOUNT: usize = DWC3 + 0xC40C;
const DCFG: usize = DWC3 + 0xC700;
const DCTL: usize = DWC3 + 0xC704;
const DEVTEN: usize = DWC3 + 0xC708;
const DSTS: usize = DWC3 + 0xC70C;
const DALEPENA: usize = DWC3 + 0xC720;

const fn depcmd(ep: usize) -> usize {
    DWC3 + 0xC800 + ep * 0x10
}

// Endpoint commands.
const CMD_SETEPCONFIG: u32 = 1;
const CMD_SETTRANSFRESOURCE: u32 = 2;
const CMD_SETSTALL: u32 = 4;
const CMD_CLEARSTALL: u32 = 5;
const CMD_STARTTRANSFER: u32 = 6;
const CMD_ENDTRANSFER: u32 = 8;
const CMD_DEPSTARTCFG: u32 = 9;
const CMD_ACTIVE: u32 = 1 << 10;

// Transfer block control.
const TRB_HWO: u32 = 1 << 0;
const TRB_LST: u32 = 1 << 1;
const TRB_IOC: u32 = 1 << 11;
const TRB_NORMAL: u32 = 1 << 4;
const TRB_SETUP: u32 = 2 << 4;
const TRB_STATUS2: u32 = 3 << 4;
const TRB_STATUS3: u32 = 4 << 4;
const TRB_DATA: u32 = 5 << 4;

// Physical endpoints: 0 = EP0 OUT, 1 = EP0 IN, 2 = EP1 OUT, 3 = EP1 IN.
const EP0_OUT: usize = 0;
const EP0_IN: usize = 1;
const BULK_OUT: usize = 2;
const BULK_IN: usize = 3;

// The DMA region, from the bootloader's event buffer address.
const EVENTS: usize = 0x0000; // 4 KiB event buffer
const EVENTS_SIZE: u32 = 0x1000;
const TRB0: usize = 0x1000; // one TRB per physical endpoint, 16 bytes each
const SETUP: usize = 0x1100;
const EP0_BUF: usize = 0x1200; // 256 bytes
const OUT_BUF: usize = 0x2000;
const OUT_SIZE: usize = 512;
const IN_BUF: usize = 0x3000;
const IN_SIZE: usize = 4096;
const REGION: usize = 0x4000;

fn r32(addr: usize) -> u32 {
    // SAFETY: DWC3 registers or the DMA region, both mapped as device memory.
    unsafe { (addr as *const u32).read_volatile() }
}

fn w32(addr: usize, v: u32) {
    // SAFETY: as for `r32`.
    unsafe { (addr as *mut u32).write_volatile(v) }
}

fn r8(addr: usize) -> u8 {
    // SAFETY: as for `r32`.
    unsafe { (addr as *const u8).read_volatile() }
}

fn w8(addr: usize, v: u8) {
    // SAFETY: as for `r32`.
    unsafe { (addr as *mut u8).write_volatile(v) }
}

fn dsb() {
    // SAFETY: a barrier only.
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

const VID: u16 = 0x1209; // pid.codes
const PID: u16 = 0x0001; // pid.codes test PID
const MANUFACTURER: &str = "gen";
const PRODUCT: &str = "gen";
const SERIAL: &str = "gen-pixel8";
const INTERFACE: &str = "ADB Interface";

fn device_descriptor() -> [u8; 18] {
    let [vl, vh] = VID.to_le_bytes();
    let [pl, ph] = PID.to_le_bytes();
    [18, 1, 0x00, 0x02, 0, 0, 0, 64, vl, vh, pl, ph, 0x00, 0x01, 1, 2, 3, 1]
}

fn config_descriptor() -> [u8; 32] {
    [
        9, 2, 32, 0, 1, 1, 0, 0x80, 250, // configuration: 1 interface, 500 mA
        9, 4, 0, 0, 2, 0xff, 0x42, 0x01, 4, // interface: adb
        7, 5, 0x01, 2, 0x00, 0x02, 0, // EP1 OUT, bulk, 512
        7, 5, 0x81, 2, 0x00, 0x02, 0, // EP1 IN, bulk, 512
    ]
}

fn string_descriptor(index: u8, out: &mut Vec<u8>) -> bool {
    let text = match index {
        0 => {
            out.extend_from_slice(&[4, 3, 0x09, 0x04]);
            return true;
        }
        1 => MANUFACTURER,
        2 => PRODUCT,
        3 => SERIAL,
        4 => INTERFACE,
        _ => return false,
    };
    out.push(2 + 2 * text.len() as u8);
    out.push(3);
    for c in text.encode_utf16() {
        out.extend_from_slice(&c.to_le_bytes());
    }
    true
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ep0 {
    /// Waiting for a SETUP packet.
    Setup,
    /// Data stage started (IN), waiting for its completion.
    DataIn,
    /// Waiting for XferNotReady(status) to start the status stage.
    WaitStatus { three_stage: bool },
    /// Status stage started, waiting for its completion.
    Status,
}

pub struct Usb {
    base: usize,
    event_pos: u32,
    ep0: Ep0,
    pending_address: Option<u8>,
    configured: bool,
    out_armed: bool,
    restarted: bool,
    in_busy: bool,
    received: Vec<u8>,
    /// Transfers waiting to go out on bulk IN, each sent as its own.
    outgoing: alloc::collections::VecDeque<Vec<u8>>,
    /// Remaining bytes of the transfer being sent.
    sending: Vec<u8>,
    pub events_seen: u32,
}

impl Usb {
    /// Take over the controller the bootloader left. None if it is not
    /// there in device mode.
    pub fn init() -> Option<Usb> {
        crate::zuma::usb_phy_init();
        let clkrst = r32(0x1110_000C);
        if clkrst & 1 != 0 {
            println!("usb: link in reset");
            return None;
        }
        let id = r32(DWC3 + 0xC120);
        let gctl = r32(GCTL);
        let lo = r32(GEVNTADRLO);
        let hi = r32(GEVNTADRHI);
        println!("usb: id {id:#x}");
        println!("usb: gctl {gctl:#x}");
        println!("usb: old events {hi:#x}_{lo:08x}");
        let base = ((hi as usize) << 32) | (lo as usize & !0xfff);
        // gen maps RAM below 4 GiB as device memory (GiB 3); anything else
        // is not mapped.
        if (gctl >> 12) & 3 != 2 || !(0xC000_0000..0x1_0000_0000 - REGION).contains(&base) {
            println!("usb: not in device mode or no usable buffer");
            return None;
        }
        for off in (0..REGION).step_by(4) {
            w32(base + off, 0);
        }

        // Stop, then soft-reset the device core.
        w32(DCTL, r32(DCTL) & !(1 << 31));
        wait_for(100_000, || r32(DSTS) & (1 << 22) != 0);
        w32(DCTL, 1 << 30);
        let reset = wait_for(500_000, || r32(DCTL) & (1 << 30) == 0);
        println!("usb: soft reset {}", if reset { "ok" } else { "timed out" });
        if !reset {
            return None;
        }
        delay_us(100);

        // High speed (DEVSPD 0), address 0; keep the rest (NUMP etc.).
        w32(DCFG, r32(DCFG) & !0x3ff);
        // Event buffer.
        w32(GEVNTADRLO, (base + EVENTS) as u32);
        w32(GEVNTADRHI, ((base + EVENTS) >> 32) as u32);
        w32(GEVNTSIZ, EVENTS_SIZE);
        let stale = r32(GEVNTCOUNT) & 0xffff;
        w32(GEVNTCOUNT, stale);
        // Disconnect, reset and connection-done events.
        w32(DEVTEN, 0b111);

        let mut usb = Usb {
            base,
            event_pos: 0,
            ep0: Ep0::Setup,
            pending_address: None,
            configured: false,
            out_armed: false,
            restarted: false,
            in_busy: false,
            received: Vec::new(),
            outgoing: alloc::collections::VecDeque::new(),
            sending: Vec::new(),
            events_seen: 0,
        };
        let ok = usb.command(EP0_OUT, CMD_DEPSTARTCFG, [0; 3])
            && usb.configure_ep(EP0_OUT, 0, 64, false)
            && usb.configure_ep(EP0_IN, 0, 64, false)
            && usb.command(EP0_OUT, CMD_SETTRANSFRESOURCE, [1, 0, 0])
            && usb.command(EP0_IN, CMD_SETTRANSFRESOURCE, [1, 0, 0]);
        if !ok {
            println!("usb: endpoint 0 setup failed");
            return None;
        }
        w32(DALEPENA, 0b11);
        usb.arm_setup();
        // Run: the host sees the device attach.
        w32(DCTL, r32(DCTL) | (1 << 31));
        let running = wait_for(100_000, || r32(DSTS) & (1 << 22) == 0);
        println!("usb: running {running}, dsts {:#x}", r32(DSTS));
        Some(usb)
    }

    fn trb(&self, ep: usize) -> usize {
        self.base + TRB0 + ep * 16
    }

    /// Issue an endpoint command and wait for it.
    fn command(&self, ep: usize, cmd: u32, params: [u32; 3]) -> bool {
        let r = depcmd(ep);
        w32(r + 8, params[0]);
        w32(r + 4, params[1]);
        w32(r, params[2]);
        dsb();
        w32(r + 0xC, cmd | CMD_ACTIVE);
        let done = wait_for(100_000, || r32(r + 0xC) & CMD_ACTIVE == 0);
        let status = (r32(r + 0xC) >> 12) & 0xf;
        if !done || status != 0 {
            println!("usb: ep{ep} cmd {cmd} failed ({status:#x})");
            return false;
        }
        true
    }

    /// DEPCFG: `kind` 0 control, 2 bulk.
    fn configure_ep(&self, ep: usize, kind: u32, mps: u32, modify: bool) -> bool {
        let fifo = if ep & 1 == 1 { (ep as u32 >> 1) << 17 } else { 0 };
        let action = if modify { 2 << 30 } else { 0 };
        let p0 = (kind << 1) | (mps << 3) | fifo | action;
        // XferComplete and XferNotReady events; physical endpoint number.
        let p1 = (1 << 8) | (1 << 10) | ((ep as u32) << 25);
        self.command(ep, CMD_SETEPCONFIG, [p0, p1, 0])
    }

    /// Hand one TRB to the controller and start it.
    fn start(&self, ep: usize, buf: usize, len: usize, ctrl: u32) -> bool {
        let t = self.trb(ep);
        let addr = self.base + buf;
        w32(t, addr as u32);
        w32(t + 4, (addr >> 32) as u32);
        w32(t + 8, len as u32);
        w32(t + 12, ctrl | TRB_HWO | TRB_LST | TRB_IOC);
        dsb();
        self.command(ep, CMD_STARTTRANSFER, [(t >> 32) as u32, t as u32, 0])
    }

    /// Bytes the TRB of `ep` did not transfer.
    fn remaining(&self, ep: usize) -> usize {
        (r32(self.trb(ep) + 8) & 0xff_ffff) as usize
    }

    fn arm_setup(&mut self) {
        self.ep0 = Ep0::Setup;
        self.start(EP0_OUT, SETUP, 8, TRB_SETUP);
    }

    fn stall(&mut self) {
        self.command(EP0_OUT, CMD_SETSTALL, [0; 3]);
        self.arm_setup();
    }

    /// Handle everything the controller reported. Call often.
    pub fn poll(&mut self) {
        let count = r32(GEVNTCOUNT) & 0xffff;
        let mut done = 0;
        while done < count {
            let event = r32(self.base + EVENTS + self.event_pos as usize);
            self.event_pos = (self.event_pos + 4) % EVENTS_SIZE;
            done += 4;
            self.events_seen += 1;
            if event & 1 == 1 {
                self.device_event(event);
            } else {
                self.endpoint_event(event);
            }
        }
        if done > 0 {
            w32(GEVNTCOUNT, done);
        }
        self.pump_in();
    }

    fn device_event(&mut self, event: u32) {
        match (event >> 8) & 0xf {
            0 => {
                println!("usb: disconnected");
                self.unconfigure();
            }
            1 => {
                println!("usb: bus reset");
                w32(DCFG, r32(DCFG) & !(0x7f << 3));
                self.unconfigure();
            }
            2 => {
                println!("usb: connected, speed {}", r32(DSTS) & 7);
                // High speed: EP0 stays at 64 bytes; restate it as Linux does.
                self.configure_ep(EP0_OUT, 0, 64, true);
                self.configure_ep(EP0_IN, 0, 64, true);
            }
            _ => {}
        }
    }

    fn endpoint_event(&mut self, event: u32) {
        let ep = ((event >> 1) & 0x1f) as usize;
        let kind = (event >> 6) & 0xf;
        let status = (event >> 12) & 0xf;
        match (ep, kind) {
            (EP0_OUT | EP0_IN, 1) => self.ep0_complete(ep),
            // XferNotReady on EP0 for the status stage (status 2).
            (EP0_OUT | EP0_IN, 3) if status & 3 == 2 => {
                if let Ep0::WaitStatus { three_stage } = self.ep0 {
                    // The status stage goes the other way from the data.
                    let (sep, ctrl) = if three_stage { (EP0_OUT, TRB_STATUS3) } else { (EP0_IN, TRB_STATUS2) };
                    if ep == sep {
                        if let Some(a) = self.pending_address.take() {
                            w32(DCFG, (r32(DCFG) & !(0x7f << 3)) | ((a as u32) << 3));
                        }
                        self.ep0 = Ep0::Status;
                        self.start(sep, EP0_BUF, 0, ctrl);
                    }
                }
            }
            (BULK_OUT, 1) => {
                let n = OUT_SIZE - self.remaining(BULK_OUT);
                for i in 0..n {
                    self.received.push(r8(self.base + OUT_BUF + i));
                }
                self.out_armed = false;
                self.arm_out();
            }
            (BULK_IN, 1) => {
                self.in_busy = false;
            }
            _ => {}
        }
    }

    fn ep0_complete(&mut self, ep: usize) {
        match self.ep0 {
            Ep0::Setup if ep == EP0_OUT => self.setup(),
            Ep0::DataIn if ep == EP0_IN => self.ep0 = Ep0::WaitStatus { three_stage: true },
            Ep0::Status => self.arm_setup(),
            _ => {}
        }
    }

    fn setup(&mut self) {
        let s: [u8; 8] = core::array::from_fn(|i| r8(self.base + SETUP + i));
        let request_type = s[0];
        let request = s[1];
        let value = u16::from_le_bytes([s[2], s[3]]);
        let length = u16::from_le_bytes([s[6], s[7]]) as usize;
        let mut reply = Vec::new();
        let ok = match (request_type, request) {
            // GET_STATUS
            (0x80, 0) | (0x81, 0) | (0x82, 0) => {
                reply.extend_from_slice(&[0, 0]);
                true
            }
            // GET_DESCRIPTOR
            (0x80, 6) => match (value >> 8) as u8 {
                1 => {
                    reply.extend_from_slice(&device_descriptor());
                    true
                }
                2 => {
                    reply.extend_from_slice(&config_descriptor());
                    true
                }
                3 => string_descriptor(value as u8, &mut reply),
                _ => false,
            },
            // GET_CONFIGURATION
            (0x80, 8) => {
                reply.push(self.configured as u8);
                true
            }
            // SET_ADDRESS
            (0x00, 5) => {
                self.pending_address = Some(value as u8 & 0x7f);
                true
            }
            // SET_CONFIGURATION
            (0x00, 9) => {
                if value == 1 && !self.configured {
                    self.configured = self.configure_bulk();
                    println!("usb: configured {}", self.configured);
                }
                true
            }
            // CLEAR_FEATURE(ENDPOINT_HALT)
            (0x02, 1) if value == 0 && self.configured && matches!(s[4], 0x01 | 0x81) => {
                self.clear_halt(if s[4] == 0x01 { BULK_OUT } else { BULK_IN });
                true
            }
            // SET_INTERFACE, CLEAR_FEATURE, SET_FEATURE: accept.
            (0x01, 11) | (0x00, 1) | (0x02, 1) | (0x00, 3) => true,
            _ => false,
        };
        if !ok {
            // macOS asks for a BOS descriptor over and over; there is none.
            if value != 0x0F00 {
                println!("usb: stall {request_type:#x} {request:#x} {value:#x}");
            }
            self.stall();
            return;
        }
        if request_type & 0x80 != 0 {
            reply.truncate(length.min(256));
            for (i, b) in reply.iter().enumerate() {
                w8(self.base + EP0_BUF + i, *b);
            }
            self.ep0 = Ep0::DataIn;
            self.start(EP0_IN, EP0_BUF, reply.len(), TRB_DATA);
        } else {
            self.ep0 = Ep0::WaitStatus { three_stage: false };
        }
    }

    fn configure_bulk(&mut self) -> bool {
        let ok = self.command(EP0_OUT, CMD_DEPSTARTCFG | (2 << 16), [0; 3])
            && self.configure_ep(BULK_OUT, 2, 512, false)
            && self.configure_ep(BULK_IN, 2, 512, false)
            && self.command(BULK_OUT, CMD_SETTRANSFRESOURCE, [1, 0, 0])
            && self.command(BULK_IN, CMD_SETTRANSFRESOURCE, [1, 0, 0]);
        if !ok {
            return false;
        }
        w32(DALEPENA, r32(DALEPENA) | (1 << BULK_OUT) | (1 << BULK_IN));
        self.in_busy = false;
        self.arm_out();
        true
    }

    /// The host starts over: end what was under way on the bulk endpoints,
    /// or the next configuration would wait for it for ever.
    fn unconfigure(&mut self) {
        self.configured = false;
        self.end(BULK_OUT);
        self.end(BULK_IN);
        self.received.clear();
        self.sending.clear();
        self.outgoing.clear();
        self.restarted = true;
    }

    /// Take back the transfer under way on a bulk endpoint.
    fn end(&mut self, ep: usize) {
        let active = if ep == BULK_OUT { &mut self.out_armed } else { &mut self.in_busy };
        if core::mem::take(active) {
            // The transfer's number is what the start command left.
            let resource = (r32(depcmd(ep) + 0xC) >> 16) & 0x7f;
            self.command(ep, CMD_ENDTRANSFER | 1 << 11 | resource << 16, [0; 3]);
        }
    }

    /// The host clears an endpoint's halt when it opens the interface: both
    /// sides count packets from zero again, and what was under way is void.
    fn clear_halt(&mut self, ep: usize) {
        self.end(ep);
        self.command(ep, CMD_CLEARSTALL, [0; 3]);
        if ep == BULK_OUT {
            self.received.clear();
            self.arm_out();
        } else {
            self.sending.clear();
            self.outgoing.clear();
        }
        self.restarted = true;
    }

    pub fn configured(&self) -> bool {
        self.configured
    }

    /// Has the host started over since the last call?
    pub fn restarted(&mut self) -> bool {
        core::mem::take(&mut self.restarted)
    }

    fn arm_out(&mut self) {
        if !self.out_armed {
            self.out_armed = self.start(BULK_OUT, OUT_BUF, OUT_SIZE, TRB_NORMAL);
        }
    }

    /// Start the next piece of the next transfer, if the endpoint is free.
    fn pump_in(&mut self) {
        if !self.configured || self.in_busy {
            return;
        }
        if self.sending.is_empty() {
            match self.outgoing.pop_front() {
                Some(t) => self.sending = t,
                None => return,
            }
        }
        // Pieces of IN_SIZE (a multiple of 512) keep the host reading on
        // until the short last packet or the length it asked for.
        let n = self.sending.len().min(IN_SIZE);
        for (i, b) in self.sending.drain(..n).enumerate() {
            w8(self.base + IN_BUF + i, b);
        }
        self.in_busy = self.start(BULK_IN, IN_BUF, n, TRB_NORMAL);
    }

    /// Move what the host sent into `out`.
    pub fn read(&mut self, out: &mut Vec<u8>) {
        self.poll();
        out.append(&mut self.received);
    }

    /// Queue adb packets: each packet's 24-byte header and its payload go
    /// as separate transfers, as the host's adb reads them.
    pub fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 24 {
            let len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
            let (header, rest) = bytes.split_at(24);
            self.outgoing.push_back(header.to_vec());
            let take = len.min(rest.len());
            if take > 0 {
                self.outgoing.push_back(rest[..take].to_vec());
            }
            bytes = &rest[take..];
        }
        if !bytes.is_empty() {
            self.outgoing.push_back(bytes.to_vec());
        }
        self.poll();
    }
}
