//! The debug bridge: lets a host (a developer, or an agent such as Claude)
//! see and drive gen without a person at the device. It speaks the Android
//! Debug Bridge protocol (`adb_proto.rs`), so the stock `adb` client works:
//!
//! ```sh
//! adb exec-out screencap -p > screen.png
//! adb shell input tap 540 1200
//! adb shell dmesg
//! adb exec-out memdump 0x40080000 4096 > mem.bin
//! ```
//!
//! Transports: on QEMU a virtio-console that `tools/qemu.py --bridge PORT`
//! wires to a TCP port (`adb connect 127.0.0.1:PORT`). On the Pixel 8 it
//! will be the USB port (docs/debug-bridge.md has the plan). Without a
//! transport the bridge is off and costs nothing.
//!
//! The model link can ride on the bridge too: the host opens the stream
//! `localabstract:gen-model` (`adb forward tcp:7001
//! localabstract:gen-model`, then `tools/model_bridge.py
//! tcp:127.0.0.1:7001 fake`), and gen's Generator sends its JSON lines
//! there (`model_link`). On the phone that is how gen reaches the model.
//! A camera's frame source rides the same way on
//! `localabstract:gen-camera` (`camera_link`, docs/camera.md), and a
//! microphone's sound source on `localabstract:gen-mic` (`mic_link`,
//! docs/voice.md).
//!
//! Coordinates are the screenshot's pixels: what `screencap` returns is
//! what `input tap` takes, on QEMU and on a phone's full-resolution panel.
//!
//! The bridge can read and write any mapped address (`peek`, `poke`,
//! `memdump`), which breaks every isolation guarantee gen makes. It is a
//! development tool: it is off unless the host side is wired up.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use core::cell::RefCell;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::adb_proto::{number, words, Bytes, Services, Session, Stream};
use crate::console::Console;

/// SMCCC_VERSION as asked through EL2 at the very start of boot, before
/// gen touched any device (`early_smc_probe`); 0 if not asked.
static EARLY_SMC: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// On a phone with gen at EL2: ask the monitor its SMCCC version before
/// gen sets up anything. Later SMCs hang on the Pixel 8; if this one
/// returns, something gen does on the way breaks them. EL2 paints the top
/// of the screen yellow before the call and blue after it, so a hang here
/// shows as a yellow band and no USB.
pub fn early_smc_probe() {
    let Some(fb) = crate::board::FRAMEBUFFER else {
        return;
    };
    if !crate::hyp::available() {
        return;
    }
    crate::hyp::set_marker(fb.base, crate::board::DISPLAY_KICK.map(|k| (k.register, k.value)));
    let r = crate::hyp::smc([0x8000_0000, 0, 0, 0, 0]);
    EARLY_SMC.store(r[0], Ordering::Relaxed);
    crate::println!("gen: early SMC through EL2: SMCCC_VERSION -> {:#x}", r[0]);
}

/// Note that gen's boot reached `stage`, with the time since the SoC came
/// out of reset (the physical counter), for `adb shell boottimes`. Cheap:
/// no output, nothing drawn.
pub fn mark(stage: &'static str) {
    let c: u64;
    // SAFETY: reading the physical counter has no side effects.
    unsafe { core::arch::asm!("isb", "mrs {}, cntpct_el0", out(reg) c) };
    // SAFETY: only gen's core marks, during its boot.
    unsafe {
        let m = &mut *(&raw mut MARKS);
        if m.1 < m.0.len() {
            m.0[m.1] = (stage, c);
            m.1 += 1;
        }
    }
}

static mut MARKS: ([(&str, u64); 32], usize) = ([("", 0); 32], 0);

fn boottimes() -> String {
    let f: u64;
    // SAFETY: reading the counter frequency has no side effects.
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) f) };
    // SAFETY: written only during boot, before the bridge answers.
    let m = unsafe { &*(&raw const MARKS) };
    let mut prev = None;
    m.0[..m.1]
        .iter()
        .map(|&(stage, c)| {
            let line = format!("{:>8} ms (+{:>6} ms) {stage}", c * 1000 / f, prev.map_or(0, |p: u64| (c - p) * 1000 / f));
            prev = Some(c);
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Something the host asked gen's shell to do.
pub enum Event {
    /// A tap at gen's logical surface coordinates.
    Tap(u32, u32),
    /// A line typed, as on the serial console.
    Text(String),
    /// A notification from an app (kernel/src/signals.rs).
    Notification(String, String),
    /// Measure the network with up to so many bytes of a URL.
    Speed(gen_https::Url, usize),
}

enum Link {
    Virtio(Console),
    #[cfg(feature = "board-pixel8")]
    Usb(crate::dwc3::Usb),
}

impl Link {
    fn read(&mut self, out: &mut Vec<u8>) {
        match self {
            Link::Virtio(c) => c.read(out),
            #[cfg(feature = "board-pixel8")]
            Link::Usb(u) => u.read(out),
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        match self {
            Link::Virtio(c) => c.write(bytes),
            #[cfg(feature = "board-pixel8")]
            Link::Usb(u) => u.write(bytes),
        }
    }

    /// Start the controller afresh: the host sees the phone leave and come
    /// back.
    #[cfg(feature = "board-pixel8")]
    fn renew(&mut self) {
        if let Link::Usb(u) = self {
            if u.configured() {
                crate::println!("debug bridge: the host went quiet; starting USB again");
                if let Some(new) = crate::dwc3::Usb::init() {
                    *u = new;
                }
            }
        }
    }

    /// Did the connection start over since the last call?
    fn restarted(&mut self) -> bool {
        match self {
            Link::Virtio(_) => false,
            #[cfg(feature = "board-pixel8")]
            Link::Usb(u) => u.restarted(),
        }
    }
}

/// Seconds, doubled after each fresh start that did not help.
const PATIENCE: u64 = 30;

struct Bridge {
    link: Link,
    /// When the host was last heard, and how many seconds of silence are
    /// too many while something is expected of it.
    heard: u64,
    #[cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]
    patience: u64,
    session: Session,
    events: VecDeque<Event>,
    model: Rc<RefCell<Pipe>>,
    /// The camera's frame source (`localabstract:gen-camera`, docs/camera.md).
    camera: Rc<RefCell<Pipe>>,
    /// The microphone's sound source (`localabstract:gen-mic`, docs/voice.md).
    mic: Rc<RefCell<Pipe>>,
    /// Ethernet frames through the host (`localabstract:gen-net`, nic.rs).
    net: Rc<RefCell<Pipe>>,
}

/// A line stream's two directions, shared by the stream (the host's side)
/// and `PipeLink` (gen's side): the model's, the camera's and the
/// microphone's.
#[derive(Default)]
struct Pipe {
    /// Lines from the host, not yet read.
    inbound: Vec<u8>,
    /// Lines for the host, not yet sent.
    outbound: Vec<u8>,
    /// A host has the stream open.
    open: bool,
    /// Bumped on every open; an older stream object is dead.
    generation: u32,
}

/// The host's end of a line link: an adb stream that stays open.
struct PipeStream {
    pipe: Rc<RefCell<Pipe>>,
    generation: u32,
}

impl Stream for PipeStream {
    fn next(&mut self, max: usize) -> Option<Vec<u8>> {
        let mut p = self.pipe.borrow_mut();
        if p.generation != self.generation {
            return None; // a newer host took over
        }
        let n = p.outbound.len().min(max);
        Some(p.outbound.drain(..n).collect())
    }

    fn write(&mut self, data: &[u8]) {
        let mut p = self.pipe.borrow_mut();
        if p.generation == self.generation {
            p.inbound.extend_from_slice(data);
        }
    }
}

impl Drop for PipeStream {
    fn drop(&mut self) {
        let mut p = self.pipe.borrow_mut();
        if p.generation == self.generation {
            p.open = false;
        }
    }
}

/// gen's end of a line link (`model::LineLink`).
pub struct PipeLink(Rc<RefCell<Pipe>>);

/// The model link over the bridge, if there is a bridge.
pub fn model_link() -> Option<PipeLink> {
    Some(PipeLink(bridge()?.model.clone()))
}

/// The camera's link over the bridge, if there is a bridge.
pub fn camera_link() -> Option<PipeLink> {
    Some(PipeLink(bridge()?.camera.clone()))
}

/// The microphone's link over the bridge, if there is a bridge.
pub fn mic_link() -> Option<PipeLink> {
    Some(PipeLink(bridge()?.mic.clone()))
}

/// The stream of Ethernet frames over the bridge, if there is a bridge.
pub fn net_link() -> Option<PipeLink> {
    Some(PipeLink(bridge()?.net.clone()))
}

impl PipeLink {
    /// Send raw bytes, on the next `service`.
    pub fn write(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().outbound.extend_from_slice(bytes);
    }

    /// Append every byte that has arrived to `out`.
    pub fn read(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.0.borrow_mut().inbound);
    }
}

impl crate::model::LineLink for PipeLink {
    fn send_line(&mut self, line: &str) {
        let mut p = self.0.borrow_mut();
        p.outbound.extend_from_slice(line.as_bytes());
        p.outbound.push(b'\n');
    }

    fn try_line(&mut self) -> Option<String> {
        let mut p = self.0.borrow_mut();
        let end = p.inbound.iter().position(|&b| b == b'\n')?;
        let line: Vec<u8> = p.inbound.drain(..=end).collect();
        Some(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned())
    }

    fn connected(&self) -> bool {
        self.0.borrow().open
    }

    fn idle(&mut self) {
        // Send what is queued and take what came; then wait a tick.
        service();
        // SAFETY: sleeps until the next interrupt.
        unsafe { asm!("wfi") };
        service();
    }
}

static mut BRIDGE: Option<Bridge> = None;

fn bridge() -> Option<&'static mut Bridge> {
    // SAFETY: one core, and only the kernel's main flow (never an interrupt
    // handler) calls into the bridge.
    unsafe { (*(&raw mut BRIDGE)).as_mut() }
}

/// Start the bridge if the board has a transport for it.
pub fn init() {
    #[cfg(feature = "board-pixel8")]
    let usb = crate::dwc3::Usb::init().map(Link::Usb);
    #[cfg(not(feature = "board-pixel8"))]
    let usb = None;
    let Some(link) = usb.or_else(|| Console::init_bridge().map(Link::Virtio)) else {
        return;
    };
    let name: String = crate::board::NAME.chars().map(|c| if c == ' ' { '_' } else { c }).collect();
    let banner = format!("ro.product.name=gen;ro.product.model={name};ro.product.device=gen;features=");
    match &link {
        Link::Virtio(_) => {
            crate::println!("debug bridge: on virtio-console (adb connect to the port tools/qemu.py --bridge opened)")
        }
        #[cfg(feature = "board-pixel8")]
        Link::Usb(_) => crate::println!("debug bridge: on USB (adb devices on the host)"),
    }
    let b = Bridge {
        link,
        heard: counter().0,
        patience: PATIENCE,
        session: Session::new(&banner),
        events: VecDeque::new(),
        model: Rc::new(RefCell::new(Pipe::default())),
        camera: Rc::new(RefCell::new(Pipe::default())),
        mic: Rc::new(RefCell::new(Pipe::default())),
        net: Rc::new(RefCell::new(Pipe::default())),
    };
    // A hang inside the monitor can't be reported over the bridge; let EL2
    // show on screen how far an SMC got (hyp.rs, host_smc).
    if let (true, Some(fb)) = (crate::hyp::available(), crate::board::FRAMEBUFFER) {
        crate::hyp::set_marker(fb.base, crate::board::DISPLAY_KICK.map(|k| (k.register, k.value)));
    }
    // SAFETY: see `bridge`; this runs once, before anything polls.
    unsafe { *(&raw mut BRIDGE) = Some(b) };
}

fn counter() -> (u64, u64) {
    let (now, freq): (u64, u64);
    // SAFETY: reads the generic timer's counter and frequency.
    unsafe {
        asm!("isb", "mrs {}, cntpct_el0", out(reg) now);
        asm!("mrs {}, cntfrq_el0", out(reg) freq);
    }
    (now, freq)
}

/// Serve the host. Call from any loop that waits; it returns at once when
/// nothing is going on. While a reply is being sent it keeps going until
/// the reply is out, for up to two seconds per call.
pub fn service() {
    let Some(b) = bridge() else {
        return;
    };
    let (start, freq) = counter();
    let mut incoming = Vec::new();
    let mut out = Vec::new();
    let mut last = start;
    loop {
        incoming.clear();
        b.link.read(&mut incoming);
        if b.link.restarted() {
            b.session.reset();
        }
        if !incoming.is_empty() {
            last = counter().0;
            b.heard = last;
            b.patience = PATIENCE;
        }
        // The host sends a packet in one go: a pause in the middle means it
        // gave up, and what comes next is not the rest.
        if b.session.receiving() && counter().0 - b.heard > 2 * freq {
            b.session.reset();
        }
        // Without a working bridge only the phone's buttons are left, so
        // when it seems dead, try a fresh start, less and less often.
        #[cfg(feature = "board-pixel8")]
        if b.session.waiting_for_host() && counter().0 - b.heard > b.patience * freq {
            b.session.reset();
            b.link.renew();
            b.heard = counter().0;
            b.patience = (b.patience * 2).min(900);
        }
        let mut commands = Commands { events: &mut b.events, model: &b.model, camera: &b.camera, mic: &b.mic, net: &b.net };
        if incoming.is_empty() {
            b.session.pump(&mut out);
        } else {
            b.session.receive(&incoming, &mut commands, &mut out);
        }
        if !out.is_empty() {
            b.link.write(&out);
            out.clear();
        }
        if RESTART.load(Ordering::Relaxed) {
            // The host has the answer to `reboot`; now do it.
            restart();
        }
        // Queued lines go out on the next pump.
        let model_waiting = [&b.model, &b.camera, &b.mic, &b.net].iter().any(|pipe| {
            let p = pipe.borrow();
            p.open && !p.outbound.is_empty()
        });
        // The rest of a packet is on its way, unless the host went quiet.
        let more = b.session.receiving() && counter().0 - last < freq / 50;
        if !b.session.busy() && !model_waiting && !more || counter().0 - start > 2 * freq {
            return;
        }
        core::hint::spin_loop();
    }
}

/// The next thing the host asked for, if any.
pub fn next_event() -> Option<Event> {
    bridge()?.events.pop_front()
}

/// The next tap the host asked for; what else it asked stays in line.
pub fn next_tap() -> Option<(u32, u32)> {
    let events = &mut bridge()?.events;
    let at = events.iter().position(|e| matches!(e, Event::Tap(..)))?;
    match events.remove(at)? {
        Event::Tap(x, y) => Some((x, y)),
        _ => None,
    }
}

struct Commands<'a> {
    events: &'a mut VecDeque<Event>,
    model: &'a Rc<RefCell<Pipe>>,
    camera: &'a Rc<RefCell<Pipe>>,
    mic: &'a Rc<RefCell<Pipe>>,
    net: &'a Rc<RefCell<Pipe>>,
}

fn text(s: impl Into<String>) -> Option<Box<dyn Stream>> {
    let mut s = s.into();
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    Some(Box::new(Bytes::new(s.into_bytes())))
}

const HELP: &str = "gen debug bridge commands (adb shell CMD, or adb exec-out CMD for binary output):
  screencap [-p]            the screen: Android raw RGBA, or PNG with -p
  wm size                   the screen size, in screencap pixels
  input tap X Y             tap at screencap pixel (X, Y)
  input text TEXT           type a line, as on the serial console
  notify APP TEXT           a notification from APP comes in (gen may propose an Intent)
  dmesg | logcat            the kernel log (the last 16 KiB)
  boottimes                 how long each step of gen's boot took
  getprop [NAME]            device properties
  peek ADDR [WORDS]         read 32-bit words (hex)
  poke ADDR VALUE           write one 32-bit word
  memdump ADDR LEN          raw bytes (use exec-out)
  dcinval ADDR LEN          drop the CPU's cached lines of a DMA buffer, dirty ones
                            unwritten (before a device writes it, and before reading it)
  smc [--el2] FID [X1..X4]  call the secure monitor and show x0..x3 (may hang);
                            --el2 makes the call from gen's hypervisor
  pmu-poke ADDR VALUE       write a PMU register through the secure monitor (Pixel 8)
  functions                 the Functions gen holds, and the provider's state
  guest stats|console [N]|type TEXT   the guest's time, disk, console
  ufs init [hsN|pwmN]|status|gpt N|cap N|read N LBA BLOCKS   the Pixel 8's storage, read-only
  i2c BUS up|state|scan|read ADDR REG[/16] N|write ADDR REG[/16] BYTE..|w16|w8 ADDR (REG VAL|d US)..   the Pixel 8's I2C buses
  campower state|pmic|sensor wide|main|front   the Pixel 8's camera power (S2MPG15 LDO12S/GPIOs, SLG51002 on i2c14)
  pmic read BUS BLOCK REG|update BUS BLOCK REG VALUE MASK   PMIC registers via ACPM (bus 0 S2MPG14, 1 S2MPG15)
  camtable put NAME HEX|clear [NAME]|list   camera tables from the host (tools/camtable.py; Pixel 8)
  camera shoot [main|front|wide]|focus N|auto [main|wide]|sweep STEP [main|wide]|burst N|speed full|slow|look phone|plain|state   the cameras: a photo into gen's album; the main or ultra wide one's lens (0..4095), a sharpness sweep, frames in a row, the HAL's rates with INT and the front end's NOC clock raised while streaming, developing with or without the shading and colour corrections (Pixel 8)
  model load                         load the model on this device, after gen.model=later
  dvfs get DOMAIN..|set DOMAIN KHZ   ACPM DVFS rates (MIF 0, INT 1, INTCAM 10, CAM 12; set changes a voltage)
  pcie state|up [isolation|power|phy|link]|config   the Pixel 8's PCIe link to the Wi-Fi chip: bring it up (to a stage), read the chip's ID
  s2mpu state|test|confine   limit what the Wi-Fi chip (and the storage) can reach in memory; test tries it with storage reads (restart after it; Pixel 8)
  wifi load NAME BYTES|clear|cores|start|scan|state|marks|restrict 0|1|pm [0|1|2]|log   the Pixel 8's Wi-Fi chip: its files from the host (tools/wifi_files.py), its cores, its firmware (Pixel 8)
  aoc load BYTES|state|trusty [gsa]|map|verify|start|up|services|record MS [MIC [GAIN]]   the Pixel 8's audio processor: its firmware from the host (tools/aoc_file.py), one step or all of its start, and its microphones (record: 16 kHz s16le, use exec-out)
  net speed URL [MB]        read up to MB (default 2) from a server the user allowed, and time it; see dmesg
  reboot [bootloader]       restart (bootloader: stop in Fastboot; Pixel 8)
Addresses must be mapped; device registers are read as 32-bit words.";

impl Services for Commands<'_> {
    fn open(&mut self, service: &str) -> Option<Box<dyn Stream>> {
        crate::println!("debug bridge: {service}");
        if let Some(mode) = service.strip_prefix("reboot:") {
            // `adb reboot [bootloader]`.
            return reboot(mode == "bootloader");
        }
        let pipe = match service {
            "localabstract:gen-model" => Some(self.model),
            "localabstract:gen-camera" => Some(self.camera),
            "localabstract:gen-mic" => Some(self.mic),
            "localabstract:gen-net" => Some(self.net),
            _ => None,
        };
        if let Some(pipe) = pipe {
            let mut p = pipe.borrow_mut();
            p.generation = p.generation.wrapping_add(1);
            p.open = true;
            // A request half sent to an earlier host is lost; the wait
            // for it ends when that host goes away.
            p.inbound.clear();
            p.outbound.clear();
            return Some(Box::new(PipeStream { pipe: pipe.clone(), generation: p.generation }));
        }
        let line = service.strip_prefix("shell:").or_else(|| service.strip_prefix("exec:"))?;
        let args = words(line);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match args.as_slice() {
            [] => text("gen has no interactive shell; run `adb shell help`"),
            ["help"] => text(HELP),
            ["echo", rest @ ..] => text(rest.join(" ")),
            ["screencap", rest @ ..] => screencap(rest),
            ["wm", "size"] => match screen() {
                Some(s) => text(format!("Physical size: {}x{}", s.width(), s.height())),
                None => text("no screen"),
            },
            ["input", "tap", x, y] => {
                let (Some(x), Some(y)) = (number(x), number(y)) else {
                    return text("input tap: X and Y are numbers");
                };
                match screen().and_then(|s| s.to_logical(x as u32, y as u32)) {
                    Some((lx, ly)) => {
                        self.events.push_back(Event::Tap(lx, ly));
                        text(format!("tap {x},{y} (gen surface {lx},{ly})"))
                    }
                    None => text(format!("tap {x},{y} is outside gen's surface")),
                }
            }
            ["input", "text", rest @ ..] => {
                self.events.push_back(Event::Text(rest.join(" ")));
                text("")
            }
            ["notify", app, rest @ ..] if !rest.is_empty() => {
                self.events.push_back(Event::Notification(String::from(*app), rest.join(" ")));
                text("")
            }
            ["net", "speed", url, rest @ ..] if rest.len() < 2 => {
                let mb = rest.first().map_or(Some(2), |m| number(m)).filter(|m| (1..=100).contains(m));
                match (gen_https::Url::parse(url), mb) {
                    (Ok(url), Some(mb)) => {
                        self.events.push_back(Event::Speed(url, mb as usize * 1_000_000));
                        text("measuring; see dmesg")
                    }
                    (Err(e), _) => text(format!("net speed: {}", e.message())),
                    (_, None) => text("net speed: MB is 1 to 100"),
                }
            }
            ["notify", ..] => text("notify: give APP and TEXT"),
            ["dmesg" | "logcat", ..] => {
                let mut log = Vec::new();
                crate::uart::with_log(|part| log.extend_from_slice(part));
                log.retain(|&b| b != b'\r');
                Some(Box::new(Bytes::new(log)))
            }
            ["boottimes"] => text(boottimes()),
            ["getprop"] => text(props().iter().map(|(k, v)| format!("[{k}]: [{v}]")).collect::<Vec<_>>().join("\n")),
            ["getprop", name] => text(props().into_iter().find(|(k, _)| k == name).map(|(_, v)| v).unwrap_or_default()),
            ["peek", addr, rest @ ..] => {
                let words = rest.first().and_then(|n| number(n)).unwrap_or(1);
                match number(addr).filter(|a| a % 4 == 0) {
                    Some(addr) if words <= 4096 => peek(addr, words),
                    _ => text("peek: ADDR must be a 4-byte aligned number, WORDS at most 4096"),
                }
            }
            ["poke", addr, value] => match (number(addr).filter(|a| a % 4 == 0), number(value)) {
                (Some(addr), Some(value)) if value <= u32::MAX as u64 => poke(addr, value as u32),
                _ => text("poke: ADDR must be a 4-byte aligned number, VALUE a 32-bit number"),
            },
            #[cfg(feature = "board-pixel8")]
            ["pmu-poke", addr, value] => match (number(addr).filter(|a| a % 4 == 0), number(value)) {
                (Some(addr), Some(value)) if value <= u32::MAX as u64 => {
                    let status = pmu_smc(addr as usize, 1, value, 0);
                    // SAFETY: as `peek`; the PMU is in a device GiB of the map.
                    let back = unsafe { (addr as *const u32).read_volatile() };
                    text(format!("{addr:#x} <- {value:#010x} via the monitor (status {status:#x}, reads back {back:#010x})"))
                }
                _ => text("pmu-poke: ADDR must be a 4-byte aligned number, VALUE a 32-bit number"),
            },
            ["smc", args @ ..] if !args.is_empty() => {
                // `smc --el2 FID ...` makes the call from gen's hypervisor.
                let (el2, args) = match args {
                    ["--el2", rest @ ..] => (true, rest),
                    _ => (false, args),
                };
                if el2 && !crate::hyp::available() {
                    return text("smc --el2: gen does not hold EL2 here");
                }
                let [fid, rest @ ..] = args else {
                    return text("smc: give FID");
                };
                if rest.len() > 4 {
                    return text("smc: at most 4 arguments");
                }
                let mut x = [0u64; 5];
                for (i, a) in core::iter::once(fid).chain(rest.iter()).enumerate() {
                    match number(a) {
                        Some(v) => x[i] = v,
                        None => return text("smc: FID and ARGS are numbers"),
                    }
                }
                let r = if el2 { crate::hyp::smc(x) } else { smc(x) };
                if el2 && r[0] >> 48 == 0xdead {
                    return text(format!(
                        "the SMC trapped in EL2 instead of reaching the monitor: ESR_EL2 {:#x} (EC {:#x}), FAR {:#x}",
                        r[0] & 0xffff_ffff,
                        (r[0] >> 26) & 0x3f,
                        r[1]
                    ));
                }
                text(format!("x0..x3 = {:#x} {:#x} {:#x} {:#x}", r[0], r[1], r[2], r[3]))
            }
            ["dcinval", addr, len] => match (number(addr), number(len)) {
                (Some(addr), Some(len)) if len <= 256 * 1024 * 1024 => text(dcinval(addr, len)),
                _ => text("dcinval: ADDR and LEN are numbers, LEN at most 256 MiB"),
            },
            ["memdump", addr, len] => match (number(addr), number(len)) {
                (Some(addr), Some(len)) if len <= 64 * 1024 * 1024 => memdump(addr, len),
                _ => text("memdump: ADDR and LEN are numbers, LEN at most 64 MiB"),
            },
            ["guest", rest @ ..] => text(guest_command(rest)),
            ["functions"] => text(functions_text()),
            #[cfg(feature = "board-pixel8")]
            ["ufs", rest @ ..] => text(ufs_command(rest)),
            ["i2c", rest @ ..] => text(i2c_command(rest)),
            ["campower", rest @ ..] => text(campower_command(rest)),
            ["pmic", rest @ ..] => text(pmic_command(rest)),
            ["model", "load"] => {
                crate::local_model::want();
                text("loading the model on this device; see dmesg")
            }
            ["dvfs", rest @ ..] => text(dvfs_command(rest)),
            #[cfg(feature = "board-pixel8")]
            ["pcie", rest @ ..] => text(crate::zuma_pcie::command(rest)),
            #[cfg(feature = "board-pixel8")]
            ["s2mpu", rest @ ..] => text(crate::zuma_s2mpu::command(rest)),
            #[cfg(feature = "board-pixel8")]
            ["wifi", "load", name, bytes] => match number(bytes).and_then(|n| crate::zuma_wifi::Load::new(name, n)) {
                Some(load) => Some(Box::new(load)),
                None => text("wifi load: NAME is firmware, settings, clm or txcap, BYTES at most 3 MiB"),
            },
            #[cfg(feature = "board-pixel8")]
            ["wifi", rest @ ..] => text(crate::zuma_wifi::command(rest)),
            #[cfg(feature = "board-pixel8")]
            ["aoc", "load", bytes] => match number(bytes).and_then(crate::zuma_aoc::Load::new) {
                Some(load) => Some(Box::new(load)),
                None => text("aoc load: BYTES is the size of aoc.bin, and only before `aoc map`"),
            },
            #[cfg(feature = "board-pixel8")]
            ["aoc", "record", rest @ ..] => match crate::zuma_aoc::record(rest) {
                Ok(sound) => Some(Box::new(Bytes::new(sound))),
                Err(e) => text(format!("aoc record: {e}")),
            },
            #[cfg(feature = "board-pixel8")]
            ["aoc", rest @ ..] => text(crate::zuma_aoc::command(rest)),
            #[cfg(feature = "board-pixel8")]
            ["camtable", rest @ ..] => text(crate::zuma_csis::camtable_command(rest)),
            #[cfg(feature = "board-pixel8")]
            ["camera", rest @ ..] => text(crate::zuma_csis::camera_command(rest)),
            ["reboot", rest @ ..] => reboot(rest.first() == Some(&"bootloader")),
            [cmd, ..] => text(format!("{cmd}: not a gen command; run `adb shell help`")),
        }
    }
}

/// `functions`: every Function gen holds, and the external provider.
fn functions_text() -> String {
    let mut lines: Vec<String> = crate::function::registry()
        .iter()
        .map(|f| {
            let from = match &f.implementation {
                crate::function::Implementation::External { package } => package.as_str(),
                _ => "gen",
            };
            format!("{} ({from}{})", f.id, if f.enabled { "" } else { ", disabled" })
        })
        .collect();
    lines.push(crate::provider::status());
    lines.join("\n")
}

#[cfg(feature = "board-pixel8")]
fn ufs_line(ms: impl Fn(u64) -> u64) -> String {
    // SAFETY: one core.
    let (n, t) = unsafe { *(&raw const crate::ufs::COMMANDS) };
    format!("\nufs commands {n} ({} ms)", ms(t))
}

#[cfg(not(feature = "board-pixel8"))]
fn ufs_line(_: impl Fn(u64) -> u64) -> String {
    String::new()
}

/// `guest stats`: where the guest's time goes and its disk traffic;
/// `guest console [N]`: its last N console lines; `guest type TEXT`: a
/// line for its console (a shell on Android userdebug).
fn guest_command(args: &[&str]) -> String {
    let hz = {
        let f: u64;
        // SAFETY: reading the counter frequency has no side effects.
        unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) f) };
        f.max(1)
    };
    let ms = |t: u64| t * 1000 / hz;
    let result = crate::guest::with_guest(|vm| match args {
        ["exits"] | ["exits", _] => {
            let n = args.get(1).and_then(|a| a.parse::<usize>().ok()).unwrap_or(20);
            vm.top_exits(n)
                .iter()
                .map(|(v, class, detail, count)| format!("vCPU {v} class {class:#x} {detail:#x}: {count}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
        ["stats"] => {
            let s = &vm.stats;
            let d = crate::vblk::stats();
            let mut exits: Vec<String> = s
                .exits
                .iter()
                .enumerate()
                .filter(|(_, n)| **n > 0)
                .map(|(ec, n)| format!("{ec:#x}:{n}"))
                .collect();
            exits.push(format!("irq:{}", s.irq_exits));
            format!(
                "uptime {} ms\nin guest {} ms, in gen for the guest {} ms, waiting (guest WFI) {} ms\nexits {}\ndisk reads {} ({} KiB, {} ms), writes {} ({} KiB, {} ms), flushes {}",
                ms({
                    let c: u64;
                    // SAFETY: reading the physical counter has no side effects.
                    unsafe { core::arch::asm!("mrs {}, cntpct_el0", out(reg) c) };
                    c
                }),
                ms(s.in_guest),
                ms(s.in_gen),
                ms(s.waiting),
                exits.join(" "),
                d.reads,
                d.read_bytes / 1024,
                ms(d.read_ticks),
                d.writes,
                d.write_bytes / 1024,
                ms(d.write_ticks),
                d.flushes
            ) + &ufs_line(ms)
                + &crate::vm::remote_stats()
                    .iter()
                    .map(|(v, g, w, [e, i, wfi, sgi, k])| {
                        format!(
                            "\nvCPU {v}: in guest {} ms, waiting {} ms, exits to gen {e} (kicks {k}), irq {i}, wfi {wfi}, sgi {sgi}",
                            ms(*g),
                            ms(*w)
                        )
                    })
                    .collect::<String>()
        }
        ["console"] | ["console", _] => {
            let n = args.get(1).and_then(|a| a.parse::<usize>().ok()).unwrap_or(40);
            let lines = &vm.console[vm.console.len().saturating_sub(n)..];
            lines.join("\n")
        }
        ["type", words @ ..] if !words.is_empty() => {
            vm.type_line(&words.join(" "));
            String::from("typed; see `guest console`")
        }
        _ => String::from("guest stats | exits [N] | console [N] | type TEXT"),
    });
    result.unwrap_or_else(|| String::from("no guest"))
}

/// `i2c ...`: the Pixel 8's I2C buses (`zuma_i2c`).
#[cfg(feature = "board-pixel8")]
fn i2c_command(args: &[&str]) -> String {
    crate::zuma_i2c::command(args)
}

#[cfg(not(feature = "board-pixel8"))]
fn i2c_command(_: &[&str]) -> String {
    String::from("i2c: only on the Pixel 8")
}

/// `campower ...`: the Pixel 8's camera power, step by step (`zuma_camera`).
#[cfg(feature = "board-pixel8")]
fn campower_command(args: &[&str]) -> String {
    crate::zuma_camera::command(args)
}

#[cfg(not(feature = "board-pixel8"))]
fn campower_command(_: &[&str]) -> String {
    String::from("campower: only on the Pixel 8")
}

/// `pmic ...`: any PMIC register through ACPM (`zuma_camera`).
#[cfg(feature = "board-pixel8")]
fn pmic_command(args: &[&str]) -> String {
    crate::zuma_camera::pmic_command(args)
}

#[cfg(not(feature = "board-pixel8"))]
fn pmic_command(_: &[&str]) -> String {
    String::from("pmic: only on the Pixel 8")
}

/// `dvfs ...`: ACPM DVFS domain rates (`zuma_camera`).
#[cfg(feature = "board-pixel8")]
fn dvfs_command(args: &[&str]) -> String {
    crate::zuma_camera::dvfs_command(args)
}

#[cfg(not(feature = "board-pixel8"))]
fn dvfs_command(_: &[&str]) -> String {
    String::from("dvfs: only on the Pixel 8")
}

/// `ufs init`, `ufs gpt LUN`, `ufs cap LUN`, `ufs read LUN LBA BLOCKS`
/// (the Pixel 8's storage, read-only; the data stays at `ufs::BUFFER` for
/// `memdump`).
#[cfg(feature = "board-pixel8")]
fn ufs_command(args: &[&str]) -> String {
    let n = |i: usize| args.get(i).and_then(|a| number(a));
    match args {
        ["init", speed @ ..] => {
            use crate::ufs::Speed;
            let gear = |w: &str, p: &str| w.strip_prefix(p).and_then(|g| g.parse::<u32>().ok()).filter(|g| (1..=4).contains(g));
            let speed = match speed {
                [] | ["auto"] => Speed::Auto,
                [w] if gear(w, "hs").is_some() => Speed::Hs(gear(w, "hs").unwrap()),
                [w] if gear(w, "pwm").is_some() => Speed::Pwm(gear(w, "pwm").unwrap()),
                _ => return String::from("ufs init [auto|hsN|pwmN] (N 1-4)"),
            };
            match crate::ufs::init(speed) {
                Ok(log) => log.join("\n") + "\nufs: ready",
                Err((log, e)) => log.join("\n") + "\nufs: failed: " + &e,
            }
        }
        ["status"] => {
            let log = crate::ufs::last_log();
            let state = if crate::ufs::ready() { "ready" } else { "not ready" };
            if log.is_empty() { format!("ufs: {state}, never initialized") } else { log.join("\n") + "\nufs: " + state }
        }
        ["gpt", _] => match n(1).map(|l| crate::ufs::gpt(l as u8)) {
            Some(Ok(lines)) => lines.join("\n"),
            Some(Err(e)) => e,
            None => String::from("ufs gpt LUN"),
        },
        ["cap", _] => match n(1).map(|l| crate::ufs::capacity(l as u8)) {
            Some(Ok((last, size))) => format!("{} blocks of {size} bytes", last as u64 + 1),
            Some(Err(e)) => e,
            None => String::from("ufs cap LUN"),
        },
        ["read", _, _, _] => match (n(1), n(2), n(3)) {
            (Some(lun), Some(lba), Some(blocks)) if lba <= u32::MAX as u64 && blocks <= 256 => {
                match crate::ufs::read(lun as u8, lba as u32, blocks as u16) {
                    Ok(()) => {
                        let head = crate::ufs::copy_out(64);
                        format!("{} bytes at {:#x}; first 64: {:02x?}", blocks * 4096, crate::ufs::BUFFER, head)
                    }
                    Err(e) => e,
                }
            }
            _ => String::from("ufs read LUN LBA BLOCKS (at most 256)"),
        },
        _ => String::from("ufs init [auto|hsN|pwmN] | status | gpt LUN | cap LUN | read LUN LBA BLOCKS"),
    }
}

fn props() -> Vec<(String, String)> {
    let mut props = Vec::new();
    let mut add = |k: &str, v: String| props.push((k.to_string(), v));
    add("ro.product.name", "gen".into());
    add("ro.product.model", crate::board::NAME.into());
    add("ro.build.version.release", env!("CARGO_PKG_VERSION").into());
    add("ro.adb.secure", "0".into());
    add("gen.early_smc", format!("{:#x}", EARLY_SMC.load(Ordering::Relaxed)));
    let (mpidr, midr): (u64, u64);
    // SAFETY: reading this core's identity registers has no side effects.
    unsafe { core::arch::asm!("mrs {}, mpidr_el1", "mrs {}, midr_el1", out(reg) mpidr, out(reg) midr) };
    add("gen.core", format!("mpidr={:#x} midr={:#x}", mpidr & 0xff_00ff_ffff, midr));
    add(
        "gen.workers",
        (0..crate::smp::MAX_WORKERS).filter_map(crate::smp::worker_core).map(|c| format!("{c:#x}")).collect::<Vec<_>>().join(","),
    );
    if let Some(s) = screen() {
        add("gen.screen.size", format!("{}x{}", s.width(), s.height()));
    }
    props
}

/// Where screenshots come from.
enum Screen {
    /// The panel memory the bootloader left scanning out (phones, and QEMU
    /// with `simple-framebuffer`): exactly what is shown, boot log
    /// included.
    Panel(crate::board::Framebuffer),
    /// gen's own buffer on a virtio-gpu scanout.
    Buffer { pixels: *const u32, width: u32, height: u32 },
}

/// virtio-gpu when gen draws there (QEMU), else the board's panel.
fn screen() -> Option<Screen> {
    if let Some((pixels, width, height)) = crate::gpu::shown() {
        return Some(Screen::Buffer { pixels, width, height });
    }
    crate::board::FRAMEBUFFER.map(Screen::Panel)
}

impl Screen {
    fn width(&self) -> u32 {
        match self {
            Screen::Panel(fb) => fb.width,
            Screen::Buffer { width, .. } => *width,
        }
    }

    fn height(&self) -> u32 {
        match self {
            Screen::Panel(fb) => fb.height,
            Screen::Buffer { height, .. } => *height,
        }
    }

    /// Pixel (x, y) as 0x00RRGGBB.
    fn pixel(&self, x: u32, y: u32) -> u32 {
        // A capture that started before the password's keyboard opened.
        if crate::input::PRIVATE.load(Ordering::Relaxed) {
            return 0;
        }
        match self {
            // SAFETY: inside the board's framebuffer; aligned 32-bit read,
            // as the framebuffer may be mapped as device memory.
            Screen::Panel(fb) => unsafe { ((fb.base + (y * fb.stride + x * 4) as usize) as *const u32).read_volatile() },
            // SAFETY: inside gen's pixel buffer, which lives forever.
            Screen::Buffer { pixels, width, .. } => unsafe { pixels.add((y * width + x) as usize).read_volatile() },
        }
    }

    /// A screenshot pixel to gen's logical surface, as the touch screen
    /// maps it (`input.rs`).
    fn to_logical(&self, x: u32, y: u32) -> Option<(u32, u32)> {
        if x >= self.width() || y >= self.height() {
            return None;
        }
        match self {
            Screen::Buffer { .. } => Some((x, y)),
            Screen::Panel(fb) => {
                let (w, h) = (crate::generator::SCREEN_WIDTH, crate::generator::SCREEN_HEIGHT);
                let (ox, oy, scale) = crate::framebuffer::fit(fb, w, h);
                let (lx, ly) = (x.checked_sub(ox)? / scale, y.checked_sub(oy)? / scale);
                (lx < w && ly < h).then_some((lx, ly))
            }
        }
    }
}

fn screencap(args: &[&str]) -> Option<Box<dyn Stream>> {
    let Some(screen) = screen() else {
        return text("screencap: no screen");
    };
    if crate::input::PRIVATE.load(Ordering::Relaxed) {
        return text("screencap: not while a password is typed");
    }
    match args {
        ["-p"] => {
            let encoder = crate::png::Encoder::new(screen.width(), screen.height(), move |y, row: &mut [u8]| {
                for (x, px) in row.chunks_exact_mut(3).enumerate() {
                    let p = screen.pixel(x as u32, y);
                    px.copy_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
                }
            });
            Some(Box::new(Png(encoder)))
        }
        [] => Some(Box::new(Raw { screen, y: 0, header: true })),
        _ => text("screencap: gen writes to stdout only: adb exec-out screencap [-p] > FILE"),
    }
}

struct Png<F: FnMut(u32, &mut [u8])>(crate::png::Encoder<F>);

impl<F: FnMut(u32, &mut [u8])> Stream for Png<F> {
    fn next(&mut self, max: usize) -> Option<Vec<u8>> {
        self.0.next_chunk(max)
    }
}

/// Android's `screencap` raw format: width, height, pixel format
/// (1 = RGBA_8888) and color space (0), then the pixels.
struct Raw {
    screen: Screen,
    y: u32,
    header: bool,
}

impl Stream for Raw {
    fn next(&mut self, max: usize) -> Option<Vec<u8>> {
        let (w, h) = (self.screen.width(), self.screen.height());
        let mut out = Vec::new();
        if self.header {
            for v in [w, h, 1, 0] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            self.header = false;
        }
        if self.y >= h && out.is_empty() {
            return None;
        }
        // Whole rows, at least one per piece.
        let rows = (max.saturating_sub(out.len()) / (4 * w as usize).max(1)).max(1) as u32;
        for y in self.y..(self.y + rows).min(h) {
            for x in 0..w {
                let p = self.screen.pixel(x, y);
                out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, 0xff]);
            }
            self.y = y + 1;
        }
        Some(out)
    }
}

/// Is `va` mapped for reading (or writing) at the current exception level?
/// Asks the MMU (AT), so a bad address is refused instead of faulting.
fn mapped(va: u64, write: bool) -> bool {
    let el: u64;
    let par: u64;
    // SAFETY: address translation instructions only update PAR_EL1.
    unsafe {
        asm!("mrs {}, CurrentEL", out(reg) el);
        match ((el >> 2) & 3, write) {
            (2, false) => asm!("at s1e2r, {}", in(reg) va),
            (2, true) => asm!("at s1e2w, {}", in(reg) va),
            (_, false) => asm!("at s1e1r, {}", in(reg) va),
            (_, true) => asm!("at s1e1w, {}", in(reg) va),
        }
        asm!("isb", "mrs {}, par_el1", out(reg) par);
    }
    par & 1 == 0
}

pub fn range_mapped(addr: u64, len: u64, write: bool) -> bool {
    let Some(end) = addr.checked_add(len.max(1)) else {
        return false;
    };
    let mut page = addr & !0xfff;
    while page < end {
        if !mapped(page, write) {
            return false;
        }
        page += 0x1000;
    }
    true
}

fn peek(addr: u64, words: u64) -> Option<Box<dyn Stream>> {
    if !range_mapped(addr, words * 4, false) {
        return text(format!("peek: {addr:#x} is not mapped"));
    }
    let mut s = String::new();
    for i in 0..words {
        let a = addr + i * 4;
        if i % 4 == 0 {
            s.push_str(&format!("{}{a:#011x}:", if i == 0 { "" } else { "\n" }));
        }
        // SAFETY: the MMU maps it (checked above); aligned 32-bit read.
        let v = unsafe { (a as *const u32).read_volatile() };
        s.push_str(&format!(" {v:08x}"));
    }
    text(s)
}

fn poke(addr: u64, value: u32) -> Option<Box<dyn Stream>> {
    if !range_mapped(addr, 4, true) {
        return text(format!("poke: {addr:#x} is not mapped for writing"));
    }
    // SAFETY: the MMU maps it writable (checked above); the host asked for
    // exactly this write.
    unsafe { (addr as *mut u32).write_volatile(value) };
    // SAFETY: as above.
    let back = unsafe { (addr as *const u32).read_volatile() };
    text(format!("{addr:#x} <- {value:#010x} (reads back {back:#010x})"))
}

/// `dcinval ADDR LEN`: invalidate the data cache over a buffer a device
/// writes (the camera's WDMA is not coherent with the CPU): `memdump` reads
/// through the cache, so without this it shows the lines it read, or that
/// gen wrote, before the device did. Dirty lines are dropped, not written
/// back, so this is only for memory nothing in gen holds.
fn dcinval(addr: u64, len: u64) -> String {
    if !range_mapped(addr, len, true) {
        return format!("dcinval: {addr:#x}..{:#x} is not all mapped for writing", addr.saturating_add(len));
    }
    let mut line = addr & !63;
    while line < addr + len {
        // SAFETY: mapped writable (DC IVAC counts as a write); the caller
        // owns the buffer's contents.
        unsafe { asm!("dc ivac, {}", in(reg) line) };
        line += 64;
    }
    // SAFETY: completes the invalidation before later reads.
    unsafe { asm!("dsb sy") };
    format!("dcinval: {addr:#x}..{:#x}", addr + len)
}

fn memdump(addr: u64, len: u64) -> Option<Box<dyn Stream>> {
    if !range_mapped(addr, len, false) {
        return text(format!("memdump: {addr:#x}..{:#x} is not all mapped", addr.saturating_add(len)));
    }
    Some(Box::new(Memory { at: addr, end: addr + len }))
}

/// Memory read as it is sent, in aligned 32-bit words where possible so
/// device registers are accessed the way they expect.
struct Memory {
    at: u64,
    end: u64,
}

impl Stream for Memory {
    fn next(&mut self, max: usize) -> Option<Vec<u8>> {
        if self.at >= self.end {
            return None;
        }
        let stop = self.end.min(self.at + max as u64);
        let mut out = Vec::with_capacity((stop - self.at) as usize);
        while self.at < stop {
            if self.at % 4 == 0 && stop - self.at >= 4 {
                // SAFETY: mapped (checked when opened); aligned.
                let v = unsafe { (self.at as *const u32).read_volatile() };
                out.extend_from_slice(&v.to_le_bytes());
                self.at += 4;
            } else {
                // SAFETY: as above.
                out.push(unsafe { (self.at as *const u8).read_volatile() });
                self.at += 1;
            }
        }
        Some(out)
    }
}

/// Set once a `reboot` answer is out: `service` restarts after sending it.
static RESTART: AtomicBool = AtomicBool::new(false);
static RESTART_TO_BOOTLOADER: AtomicBool = AtomicBool::new(false);

/// The answer to `reboot`: one line, then the restart as soon as it is
/// sent (the host may close the stream without acknowledging it).
struct Reboot;

impl Stream for Reboot {
    fn next(&mut self, _max: usize) -> Option<Vec<u8>> {
        if RESTART.swap(true, Ordering::Relaxed) {
            return None;
        }
        Some(b"restarting\n".to_vec())
    }
}

fn reboot(bootloader: bool) -> Option<Box<dyn Stream>> {
    if bootloader && !cfg!(feature = "board-pixel8") {
        return text("reboot bootloader: only the Pixel 8 knows how");
    }
    RESTART_TO_BOOTLOADER.store(bootloader, Ordering::Relaxed);
    Some(Box::new(Reboot))
}

/// After a panic: leave the reason on screen for `seconds`, then restart
/// into the bootloader (Pixel 8), as `adb reboot bootloader` does.
#[cfg(feature = "board-pixel8")]
pub fn restart_after_panic(seconds: u64) {
    let (freq, start): (u64, u64);
    // SAFETY: reading the counter has no side effects.
    unsafe { asm!("mrs {}, cntfrq_el0", "mrs {}, cntpct_el0", out(reg) freq, out(reg) start) };
    loop {
        let now: u64;
        // SAFETY: as above.
        unsafe { asm!("mrs {}, cntpct_el0", out(reg) now) };
        if now - start >= seconds * freq {
            break;
        }
    }
    RESTART_TO_BOOTLOADER.store(true, Ordering::Relaxed);
    PANICKED.store(true, Ordering::Relaxed);
    restart();
}

/// After a panic a restart to anywhere is better than none.
#[cfg(feature = "board-pixel8")]
static PANICKED: AtomicBool = AtomicBool::new(false);

/// An SMC with x0..x4 as given; returns x0..x3.
fn smc(x: [u64; 5]) -> [u64; 4] {
    let r: [u64; 4];
    // SAFETY: the host asked for exactly this call; the monitor may change
    // only what the call says.
    unsafe {
        let (r0, r1, r2, r3): (u64, u64, u64, u64);
        asm!(
            "smc #0",
            inout("x0") x[0] => r0,
            inout("x1") x[1] => r1,
            inout("x2") x[2] => r2,
            inout("x3") x[3] => r3,
            inout("x4") x[4] => _,
            out("x5") _, out("x6") _, out("x7") _,
            options(nostack)
        );
        r = [r0, r1, r2, r3];
    }
    r
}

/// Write a PMU register through the Tensor secure monitor:
/// TENSOR_SMC_PMU_SEC_REG with op 1 (write `a`) or 2 (update the bits in
/// mask `a` to `b`). Returns the monitor's status.
#[cfg(feature = "board-pixel8")]
fn pmu_smc(addr: usize, op: u64, a: u64, b: u64) -> u64 {
    monitor([0x8200_0504, addr as u64, op, a, b])[0]
}

/// Leave the "bootloader" reboot reason in PMU SYSIP_DAT0 now, so that a
/// reset that keeps it (warm resets; maybe the watchdog's) stops in
/// Fastboot.
#[cfg(feature = "board-pixel8")]
pub fn arm_fastboot_on_reset() {
    const PMU_SYSIP_DAT0: usize = 0x1546_0810;
    let status = pmu_smc(PMU_SYSIP_DAT0, 1, 0xfc, 0);
    crate::println!("gen: resets go to Fastboot (SYSIP_DAT0 = 0xfc, monitor said {status:#x})");
}

/// An SMC from gen's hypervisor if it holds EL2 (as pKVM makes them on
/// Android), else from gen at EL1.
fn monitor(x: [u64; 5]) -> [u64; 4] {
    if crate::hyp::available() { crate::hyp::smc(x) } else { smc(x) }
}

/// PSCI SYSTEM_RESET. On the Pixel 8, a restart into the bootloader first
/// leaves the reboot reason the bootloader reads (PMU SYSIP_DAT0 = 0xfc,
/// as Linux's syscon-reboot-mode does on gs101) and warm-resets, so it
/// stops in Fastboot.
fn restart() {
    RESTART.store(false, Ordering::Relaxed);
    let bootloader = RESTART_TO_BOOTLOADER.load(Ordering::Relaxed);
    crate::println!("debug bridge: restarting{}", if bootloader { " into the bootloader" } else { "" });
    #[cfg(feature = "board-pixel8")]
    if bootloader {
        // The bootloader reads the reason from SYSIP_DAT0 (0xfc, as on
        // gs101), which only a warm reset keeps. PMU writes from EL2 only
        // stick through the secure monitor (TENSOR_SMC_PMU_SEC_REG), and it
        // refuses SWRESET_SYSTEM; PSCI SYSTEM_RESET2's architectural warm
        // reset works (tested on the phone: Fastboot in about 16 s).
        const PMU_SYSIP_DAT0: usize = 0x1546_0810;
        const MODE_BOOTLOADER: u32 = 0xfc;
        // Without the reason the bootloader goes on to Android, which ends
        // in its recovery on a phone whose `userdata` is a guest's: so
        // write it until it reads back, or stay; and keep the log for the
        // next boot.
        let mut kept = false;
        for _ in 0..10 {
            let status = pmu_smc(PMU_SYSIP_DAT0, 1, MODE_BOOTLOADER as u64, 0);
            // SAFETY: the PMU's always-on block, in a device GiB of the map.
            let back = unsafe { (PMU_SYSIP_DAT0 as *const u32).read_volatile() };
            crate::println!("debug bridge: SYSIP_DAT0 = {back:#x} (monitor said {status:#x}); warm reset");
            kept = back == MODE_BOOTLOADER;
            if kept {
                break;
            }
            crate::zuma::delay_us(1_000);
        }
        if !kept && !PANICKED.load(Ordering::Relaxed) {
            crate::println!("debug bridge: the reason does not stay, so no restart");
            return;
        }
        crate::zuma_pcie::off();
        crate::lastlog::save();
        // PSCI SYSTEM_RESET2, reset type 0: warm reset.
        let r = monitor([0xc400_0012, 0, 0, 0, 0]);
        crate::println!("debug bridge: warm reset refused ({:#x}); trying a cold one", r[0]);
    }
    // QEMU's own PSCI answers HVC when there is no EL2, and SMC when gen's
    // hypervisor holds EL2; phones always have a secure monitor.
    let hvc = !crate::hyp::available() && cfg!(not(any(feature = "board-pixel4", feature = "board-pixel8")));
    if hvc {
        // SAFETY: SYSTEM_RESET does not return when it works; when it does
        // not, x0 holds an error code and nothing else changed.
        unsafe { asm!("hvc #0", inout("x0") 0x8400_0009u64 => _, options(nostack)) };
    } else {
        monitor([0x8400_0009, 0, 0, 0, 0]);
    }
    // Refused (as on some Pixel 8 firmware): let the watchdogs fire now,
    // with interrupts masked so the tick stops petting them.
    #[cfg(feature = "board-pixel8")]
    if let crate::board::Watchdog::Samsung(bases) = crate::board::WATCHDOG {
        // SAFETY: masks interrupts on this core; nothing runs after this.
        unsafe { asm!("msr daifset, #3") };
        for &base in bases {
            // SAFETY: the board's watchdog registers (WTCNT), in a device
            // GiB of the map.
            unsafe { ((base + 8) as *mut u32).write_volatile(0x100) };
        }
        loop {
            core::hint::spin_loop();
        }
    }
    crate::println!("debug bridge: the firmware did not restart");
}
