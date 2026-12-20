//! A guest virtual machine: what gen does with the exits `hyp.rs` reports.
//!
//! gen is the guest's whole platform. The guest's RAM is the guest region
//! (`stage2.rs`); every device it sees is emulated here, at EL1, by
//! ordinary gen code: a PL011 UART for its console, a GICv2 distributor
//! (`vgic.rs`), the virtual timer, PSCI for power, and a PCI bus with
//! virtio devices (`vpci.rs`). Any other access
//! outside its RAM stops the guest. The guest never keeps the
//! CPU: every physical interrupt (gen's timer tick included) exits to gen,
//! and `run` returns when the guest's time budget is used up.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::RefCell;

use crate::hyp::{self, sys, Context, Exit};
use crate::stage2::{self, GUEST_IPA_BASE};
use crate::vconsole::{Pipe, VirtioConsole};
use crate::vpci::Pci;
use crate::vgic::{self, Distributor};

/// The guest's view of its devices, as on QEMU `virt`.
pub const UART_IPA: u64 = 0x0900_0000;
pub const UART_IRQ: u32 = 33; // SPI 1
/// The virtual timer's interrupt (PPI 11), the guest's and gen's alike.
pub const TIMER_IRQ: u32 = 27;
const PAGE: u64 = 0x1000;
/// How many console lines `Vm::console` keeps.
const CONSOLE_LINES: usize = 256;

/// The VMID the one guest runs with (gen itself is VMID 0).
const VMID: u64 = 1;

/// Why a guest stopped running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// PSCI SYSTEM_OFF or CPU_OFF.
    PowerOff,
    /// PSCI SYSTEM_RESET.
    Reset,
    /// It did something gen does not allow or does not emulate; it cannot
    /// run again.
    Fault(String),
    /// Its time budget ran out. It can run again.
    OutOfTime,
    /// It wrote a whole line to the provider link (`yield_on_line`). It
    /// can run again.
    Line,
}

pub struct Vm {
    ctx: Box<Context>,
    _tables: Box<stage2::Tables>,
    /// The guest's interrupt controller, the same version as the host's;
    /// none if the host's cannot be virtualized.
    gic: Option<Distributor>,
    uart_imsc: u64,
    /// The guest's PCI bus (`vpci.rs`).
    pub pci: Pci,
    /// The provider link: the virtio console in PCI slot 0.
    pub link: Rc<RefCell<Pipe>>,
    /// More virtio consoles, whose output gen reads as logs: each is
    /// printed line by line through its filter (`None`: dropped).
    logs: Vec<(Rc<RefCell<Pipe>>, Option<fn(&str) -> bool>, &'static str)>,
    /// Return from `run` as soon as the guest has written a whole line to
    /// `link`.
    pub yield_on_line: bool,
    stopped: Option<Stop>,
    line: Vec<u8>,
    /// The last `CONSOLE_LINES` console lines the guest wrote, oldest first.
    pub console: Vec<String>,
    /// Print console lines as they come, prefixed with this.
    pub echo: Option<&'static str>,
    /// Bytes for the guest to read from its UART (`type_line`).
    uart_in: alloc::collections::VecDeque<u8>,
    pub stats: Stats,
}

/// Where a guest's time goes, in counter ticks (`cntpct`), for the debug
/// bridge's `guest stats`.
#[derive(Clone)]
pub struct Stats {
    /// Running guest code (inside `hyp::run`).
    pub in_guest: u64,
    /// In `run`, outside the guest: emulation, devices, logs.
    pub in_gen: u64,
    /// Waiting on behalf of the guest (its WFI).
    pub waiting: u64,
    /// Exits by exception class (ESR_EL2.EC), and for interrupts.
    pub exits: [u64; 64],
    pub irq_exits: u64,
}

impl Vm {
    /// A guest that starts at `entry` (an IPA in its RAM) at EL1, MMU off,
    /// interrupts masked, with `x0` in x0 (Linux: the device tree's IPA).
    pub fn new(entry: u64, x0: u64) -> Vm {
        assert!(hyp::available());
        let mut tables =
            Box::new(stage2::Tables { l1: [0; 512], l2: [0; 512], l2_dev: [0; 512], l3_dev: [0; 512] });
        let base = &raw const *tables as u64; // gen's memory is identity mapped
        let v2 = crate::gic::version() == 2;
        let v3 = crate::gic::version() == 3 && hyp::gic3_ok();
        stage2::build(&mut tables, base, v2, crate::mmu::guest_gibs());
        // The walker reads the tables from memory, not from gen's cache.
        clean_to_poc(base, core::mem::size_of::<stage2::Tables>() as u64);
        let vttbr = base | (VMID << 48);
        hyp::flush(vttbr);

        let mut ctx = Box::new(Context::zeroed());
        ctx.pc = entry;
        ctx.pstate = 0x3c5; // EL1h, DAIF masked
        ctx.x[0] = x0;
        ctx.sys[sys::SCTLR] = 0x30d0_0800; // RES1 bits, MMU and caches off
        ctx.hcr = hyp::GUEST_HCR;
        ctx.vttbr = vttbr;
        ctx.cnthctl = hyp::GUEST_CNTHCTL;
        let link = Rc::new(RefCell::new(Pipe::default()));
        let mut pci = Pci::default();
        pci.add(Box::new(VirtioConsole { pipe: link.clone() }));
        let gic = if v2 || v3 { Some(Distributor::new(v3, &mut ctx)) } else { None };
        Vm {
            ctx,
            _tables: tables,
            gic,
            uart_imsc: 0,
            pci,
            link,
            logs: Vec::new(),
            yield_on_line: false,
            stopped: None,
            line: Vec::new(),
            console: Vec::new(),
            echo: None,
            uart_in: alloc::collections::VecDeque::new(),
            stats: Stats { in_guest: 0, in_gen: 0, waiting: 0, exits: [0; 64], irq_exits: 0 },
        }
    }

    /// Plug in one more virtio console, whose lines gen prints with
    /// `prefix` when `filter` accepts them. Linux numbers consoles in PCI
    /// order: the provider link is `hvc0`, the first log `hvc1`, and so on.
    pub fn add_log_console(&mut self, filter: Option<fn(&str) -> bool>, prefix: &'static str) {
        let pipe = Rc::new(RefCell::new(Pipe::default()));
        self.pci.add(Box::new(VirtioConsole { pipe: pipe.clone() }));
        self.logs.push((pipe, filter, prefix));
    }

    fn print_logs(&mut self) {
        for (pipe, filter, prefix) in &self.logs {
            let mut pipe = pipe.borrow_mut();
            while let Some(end) = pipe.from_guest.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pipe.from_guest.drain(..=end).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim_end();
                if filter.is_some_and(|keep| keep(line)) {
                    crate::println!("{prefix}{line}");
                }
            }
        }
    }

    /// Copy `bytes` into the guest's RAM at `ipa`.
    pub fn load(&mut self, ipa: u64, bytes: &[u8]) {
        let pa = guest_pa(ipa, bytes.len() as u64).expect("load outside guest RAM");
        // SAFETY: `translate` checked the range is guest RAM, which gen maps
        // for itself as data and uses for nothing else.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), pa as *mut u8, bytes.len()) };
        // The guest starts with its MMU and caches off: it must see the
        // bytes in memory, and fetch them as instructions.
        clean_to_poc(pa, bytes.len() as u64);
        // SAFETY: cache maintenance only.
        unsafe { asm!("ic iallu", "dsb ish", "isb") };
    }

    /// Make `[ipa, ipa + len)` safe to execute after gen wrote it.
    pub fn sync_instructions(&mut self, ipa: u64, len: u64) {
        let pa = guest_pa(ipa, len).expect("outside guest RAM");
        clean_to_poc(pa, len);
        // SAFETY: cache maintenance only.
        unsafe { asm!("ic iallu", "dsb ish", "isb") };
    }

    /// Run the guest for at most `ticks` of gen's timer. Returns why it
    /// stopped; `Stop::OutOfTime` means it may run again.
    pub fn run(&mut self, ticks: u64) -> Stop {
        if let Some(stop) = &self.stopped {
            return stop.clone();
        }
        let start = crate::timer::ticks();
        loop {
            if crate::timer::ticks() - start >= ticks {
                return Stop::OutOfTime;
            }
            if self.yield_on_line && self.link.borrow().from_guest.contains(&b'\n') {
                return Stop::Line;
            }
            self.raise_interrupts();
            self.print_logs();
            let entered = counter();
            let exit = hyp::run(&mut self.ctx);
            let left = counter();
            let waited = self.stats.waiting;
            self.stats.in_guest += left - entered;
            match exit {
                Exit::Sync => self.stats.exits[((self.ctx.esr >> 26) & 0x3f) as usize] += 1,
                _ => self.stats.irq_exits += 1,
            }
            // A physical interrupt is still pending here, and gen takes it
            // now that it runs with interrupts unmasked again.
            let stop = match exit {
                Exit::Irq | Exit::Fiq => None,
                Exit::SError => Some(Stop::Fault(String::from("SError"))),
                Exit::Sync => self.on_trap(),
            };
            // Emulation and devices; the guest's WFI is counted apart.
            self.stats.in_gen += counter() - left - (self.stats.waiting - waited);
            if let Some(stop) = stop {
                if !matches!(stop, Stop::OutOfTime | Stop::Line) {
                    self.flush_line();
                    self.stopped = Some(stop.clone());
                }
                return stop;
            }
        }
    }

    /// Raise in the guest the interrupts its devices assert: the virtual
    /// timer once it has expired, and the UART while it signals.
    fn raise_interrupts(&mut self) {
        let ctl = self.ctx.sys[sys::CNTV_CTL];
        let uart = self.uart_mis() != 0;
        self.pci.pump();
        let devices: Vec<u32> = self.pci.asserted().collect();
        let Some(gic) = self.gic.as_mut() else { return };
        let ctx = &mut self.ctx;
        if ctl & 0b11 == 0b01 && ctx.sys[sys::CNTV_CVAL] <= counter() {
            // Masked until the guest programs it again, so it fires once,
            // as the hardware would deliver one level interrupt. Only once
            // it is raised: with every list register busy (several devices
            // interrupting) it is raised on a later exit instead, or the
            // guest would never hear from its timer again. For the same
            // reason, an expiry while the guest still handles the last one
            // is a new interrupt (`raise_event`).
            if gic.raise_event(ctx, TIMER_IRQ) {
                ctx.sys[sys::CNTV_CTL] |= 0b10;
            }
        }
        if uart {
            gic.raise(ctx, UART_IRQ);
        }
        for irq in devices {
            gic.raise(ctx, irq);
        }
    }

    /// The guest executed WFI: sleep until something it waits for can
    /// happen, which is an interrupt of gen's or its own timer expiring.
    fn wait(&mut self) {
        self.raise_interrupts();
        if self.gic.as_ref().is_some_and(|g| g.any_pending(&self.ctx)) {
            return;
        }
        let ctl = self.ctx.sys[sys::CNTV_CTL];
        let armed = ctl & 0b11 == 0b01 && self.gic.as_ref().is_some_and(|g| g.wants(TIMER_IRQ));
        // SAFETY: gen's own virtual timer, which it uses only here; the
        // hypervisor saves it as part of gen's state around a guest.
        unsafe {
            if armed {
                asm!("msr cntv_cval_el0, {}", "msr cntv_ctl_el0, {}", "isb",
                     in(reg) self.ctx.sys[sys::CNTV_CVAL], in(reg) 1u64);
            }
            let start = counter();
            asm!("wfi");
            self.stats.waiting += counter() - start;
            asm!("msr cntv_ctl_el0, xzr", "isb");
        }
    }

    /// Give the guest a line to read on its UART (its console: a shell on
    /// Android userdebug), with a newline.
    pub fn type_line(&mut self, line: &str) {
        self.uart_in.extend(line.bytes());
        self.uart_in.push_back(b'\r');
    }

    fn reg(&self, n: u64) -> u64 {
        if n == 31 { 0 } else { self.ctx.x[n as usize] }
    }

    fn set_reg(&mut self, n: u64, value: u64) {
        if n != 31 {
            self.ctx.x[n as usize] = value;
        }
    }

    fn on_trap(&mut self) -> Option<Stop> {
        let esr = self.ctx.esr;
        let class = (esr >> 26) & 0x3f;
        match class {
            0x01 => {
                // WFI or WFE: nothing to wait for that gen does not already
                // wake up for; give the CPU back to gen until its next
                // interrupt.
                self.ctx.pc += 4;
                if esr & 1 == 0 {
                    self.wait();
                }
                None
            }
            0x16 => self.psci(), // HVC: the return address is already next
            0x17 => {
                self.ctx.pc += 4; // SMC: the return address is the SMC
                self.psci()
            }
            0x18 => {
                // A trapped system register. An ID register (HCR_EL2.TID3):
                // the CPU's own value, without what gen does not give a
                // guest (`id_register`). ICC_SGI1R_EL1 (GICv3): the
                // guest sends itself an SGI. Anything else is one gen
                // keeps for itself (the EL1 physical timer): reads as
                // zero, writes are ignored.
                const ICC_SGI1R_EL1: u64 = (3 << 20) | (5 << 17) | (12 << 10) | (11 << 1);
                let rt = (esr >> 5) & 0x1f;
                let write = esr & 1 == 0;
                if let (Some(value), false) = (id_register(esr), write) {
                    self.set_reg(rt, value);
                } else if esr & 0x3f_fc1e == ICC_SGI1R_EL1 && write {
                    let id = ((self.reg(rt) >> 24) & 0xf) as u32;
                    if let Some(gic) = self.gic.as_mut() {
                        gic.sgi(&mut self.ctx, id);
                    }
                } else if !write {
                    self.set_reg(rt, 0);
                }
                self.ctx.pc += 4;
                None
            }
            0x24 => self.data_abort(esr),
            _ => Some(Stop::Fault(format!(
                "exception class {class:#x} at {:#x} (ESR {esr:#x}, FAR {:#x})",
                self.ctx.pc, self.ctx.far
            ))),
        }
    }

    fn data_abort(&mut self, esr: u64) -> Option<Stop> {
        let ipa = ((self.ctx.hpfar >> 4) << 12) | (self.ctx.far & 0xfff);
        let isv = esr & (1 << 24) != 0;
        let write = esr & (1 << 6) != 0;
        let uart = (UART_IPA..UART_IPA + PAGE).contains(&ipa);
        let gicd = self.gic.is_some() && (vgic::GICD_IPA..vgic::GICD_IPA + vgic::GICD_SIZE).contains(&ipa);
        let gicr = crate::gic::version() == 3
            && self.gic.is_some()
            && (vgic::GICR_IPA..vgic::GICR_IPA + vgic::GICR_SIZE).contains(&ipa);
        let pci = self.pci.claims(ipa);
        if !uart && !gicd && !gicr && !pci {
            return Some(Stop::Fault(format!(
                "{} {ipa:#x}, which is neither its RAM nor a device, at {:#x}",
                if write { "wrote" } else { "read" },
                self.ctx.pc
            )));
        }
        if !isv {
            return Some(Stop::Fault(format!("an MMIO access gen cannot decode at {:#x}", self.ctx.pc)));
        }
        let size = 1u64 << ((esr >> 22) & 0b11);
        let rt = (esr >> 16) & 0x1f;
        if write {
            let value = self.reg(rt) & mask(size);
            if uart {
                self.uart_write(ipa - UART_IPA, value);
            } else if pci {
                self.pci.write(ipa, size, value);
            } else if gicr {
                self.gic.as_mut().unwrap().write_redist(ipa - vgic::GICR_IPA, size, value);
            } else {
                self.gic.as_mut().unwrap().write(&mut self.ctx, ipa - vgic::GICD_IPA, size, value);
            }
        } else {
            let value = if uart {
                self.uart_read(ipa - UART_IPA)
            } else if pci {
                self.pci.read(ipa, size)
            } else if gicr {
                self.gic.as_ref().unwrap().read_redist(ipa - vgic::GICR_IPA, size)
            } else {
                self.gic.as_ref().unwrap().read(ipa - vgic::GICD_IPA, size)
            };
            self.set_reg(rt, value & mask(size));
        }
        self.ctx.pc += 4;
        None
    }

    /// PSCI 1.0 for one CPU, called with SMC Calling Convention: function
    /// id in x0, result in x0.
    fn psci(&mut self) -> Option<Stop> {
        const NOT_SUPPORTED: u64 = -1i64 as u64;
        let function = self.ctx.x[0] as u32;
        let (result, stop) = match function {
            0x8400_0000 => (0x1_0000, None),                // PSCI_VERSION: 1.0
            0x8400_0002 => (0, Some(Stop::PowerOff)),       // CPU_OFF
            0x8400_0006 => (2, None),                       // MIGRATE_INFO_TYPE: no trusted OS
            0x8400_0008 => (0, Some(Stop::PowerOff)),       // SYSTEM_OFF
            0x8400_0009 => (0, Some(Stop::Reset)),          // SYSTEM_RESET
            0x8400_0004 | 0xc400_0004 => (0, None),         // AFFINITY_INFO: on
            0x8400_000a => {
                // PSCI_FEATURES
                let known = matches!(
                    self.ctx.x[1] as u32,
                    0x8400_0000 | 0x8400_0002 | 0x8400_0006 | 0x8400_0008 | 0x8400_0009 | 0x8400_0004 | 0xc400_0004 | 0x8400_000a
                );
                (if known { 0 } else { NOT_SUPPORTED }, None)
            }
            _ => (NOT_SUPPORTED, None),
        };
        self.ctx.x[0] = result;
        stop
    }

    /// The UART's raw interrupt status: its transmit FIFO is always empty,
    /// so the transmit interrupt (TXRIS) is always asserted.
    const UART_RIS: u64 = 1 << 5;
    /// Receive interrupt (RXRIS), while gen has typed bytes waiting.
    const UART_RXRIS: u64 = 1 << 4;

    fn uart_ris(&self) -> u64 {
        Self::UART_RIS | if self.uart_in.is_empty() { 0 } else { Self::UART_RXRIS }
    }

    fn uart_mis(&self) -> u64 {
        self.uart_ris() & self.uart_imsc
    }

    fn uart_read(&mut self, offset: u64) -> u64 {
        match offset {
            0x000 => self.uart_in.pop_front().map_or(0, u64::from),
            // FR: transmit FIFO empty; receive FIFO empty unless gen typed.
            0x018 => 0x80 | if self.uart_in.is_empty() { 0x10 } else { 0 },
            0x038 => self.uart_imsc,
            0x03c => self.uart_ris(),
            0x040 => self.uart_mis(),
            // Peripheral and PrimeCell ids of a PL011, which Linux checks.
            0xfe0 => 0x11,
            0xfe4 => 0x10,
            0xfe8 => 0x14,
            0xfec => 0x00,
            0xff0 => 0x0d,
            0xff4 => 0xf0,
            0xff8 => 0x05,
            0xffc => 0xb1,
            _ => 0,
        }
    }

    fn uart_write(&mut self, offset: u64, value: u64) {
        if offset == 0x038 {
            self.uart_imsc = value & 0x7ff;
        }
        if offset != 0 {
            return; // other control registers: nothing to configure
        }
        match value as u8 {
            b'\n' => self.flush_line(),
            b'\r' => {}
            byte => {
                if self.line.len() < 4096 {
                    self.line.push(byte);
                }
            }
        }
    }

    fn flush_line(&mut self) {
        if self.line.is_empty() {
            return;
        }
        let line = String::from_utf8_lossy(&self.line).into_owned();
        self.line.clear();
        // SELinux audit lines (permissive Android) would flush the rest
        // out of gen's log; `guest console` still shows them.
        if let Some(prefix) = self.echo.filter(|_| !line.contains(" audit: ")) {
            crate::println!("{prefix}{line}");
        }
        // A long-running guest logs without end: keep the latest lines.
        if self.console.len() >= CONSOLE_LINES {
            self.console.remove(0);
        }
        self.console.push(line);
    }
}

/// gen's physical address for a range of the guest's RAM, or `None` if the
/// range is not all guest RAM (`stage2::translate`, proved to agree with
/// the guest's stage 2).
pub fn guest_pa(ipa: u64, len: u64) -> Option<u64> {
    stage2::translate(crate::mmu::guest_gibs(), ipa, len)
}

/// The virtual counter, which a guest sees too (CNTVOFF_EL2 is 0).
fn counter() -> u64 {
    let v: u64;
    // SAFETY: reading the counter has no side effects.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) v) };
    v
}

/// gen's own virtual timer fired while it waited for a guest's (`wait`).
/// It is turned off again there; masking it here stops it firing again
/// before that.
pub fn on_timer_irq() {
    // SAFETY: gen's own virtual timer; see `Vm::wait`.
    unsafe { asm!("msr cntv_ctl_el0, {}", "isb", in(reg) 0b10u64) };
}

fn mask(size: u64) -> u64 {
    if size >= 8 { u64::MAX } else { (1 << (size * 8)) - 1 }
}

/// Write `[addr, addr + len)` back from the data cache to memory.
fn clean_to_poc(addr: u64, len: u64) {
    let mut line = addr & !63;
    while line < addr + len {
        // SAFETY: cache maintenance on memory gen maps.
        unsafe { asm!("dc cvac, {}", in(reg) line) };
        line += 64;
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb ish") };
}

/// What a guest reads from the ID register a trapped access (`esr`, class
/// 0x18) names, if it names one: op0 3, op1 0, CRn 0, CRm 1 to 7.
///
/// The value is this CPU's own, with the features gen does not give a
/// guest taken out, so that a kernel built for the CPU (Android's GKI on a
/// Pixel 8, an Armv9 CPU) does not try to use them and trap:
/// - SVE and SME: CPTR_EL2 traps them, and gen does not switch their state;
/// - MTE: HCR_EL2.ATA is clear, so tag accesses trap, and gen's guest RAM
///   is not mapped as Tagged;
/// - the PMU, statistical profiling, trace, AMU, MPAM and RME: gen neither
///   shares nor emulates them.
/// Pointer authentication stays: HCR_EL2.API and APK let a guest use it.
/// On QEMU's Cortex-A72 (Armv8.0) none of these exist, so nothing changes.
pub fn id_register(esr: u64) -> Option<u64> {
    let (op0, op2, op1, crn, crm) = ((esr >> 20) & 3, (esr >> 17) & 7, (esr >> 14) & 7, (esr >> 10) & 0xf, (esr >> 1) & 0xf);
    if op0 != 3 || op1 != 0 || crn != 0 || !(1..=7).contains(&crm) {
        return None;
    }
    let value = read_id(crm, op2);
    let field = |shift: u64| 0xfu64 << shift;
    Some(match (crm, op2) {
        // ID_AA64PFR0_EL1: SVE, SEL2, MPAM, AMU, RME.
        (4, 0) => value & !(field(32) | field(36) | field(40) | field(44) | field(52)),
        // ID_AA64PFR1_EL1: keep BT, SSBS and CSV2_frac only (no MTE, SME,
        // MPAM_frac, RAS_frac, NMI, ...).
        (4, 1) => value & (field(0) | field(4) | field(32)),
        // ID_AA64ZFR0_EL1 (SVE), ID_AA64SMFR0_EL1 (SME).
        (4, 4) | (4, 5) => 0,
        // ID_AA64DFR0_EL1: keep DebugVer, BRPs, WRPs, CTX_CMPs, DoubleLock
        // (no trace, PMU, SPE, trace buffer, BRBE, ...).
        (5, 0) => value & (field(0) | field(12) | field(20) | field(28) | field(36)),
        // ID_AA64DFR1_EL1, ID_AA64AFR0/1_EL1.
        (5, 1) | (5, 4) | (5, 5) => 0,
        _ => value,
    })
}

/// This CPU's ID register `S3_0_C0_C<crm>_<op2>`, as gen at EL1 reads it
/// (gen's own HCR_EL2 traps none). Unallocated encodings in this space
/// read as zero.
fn read_id(crm: u64, op2: u64) -> u64 {
    macro_rules! id {
        ($($crm:literal, $op2:literal);* $(;)?) => {
            match (crm, op2) {
                $(($crm, $op2) => {
                    let v: u64;
                    // SAFETY: reading an ID register has no side effects.
                    unsafe { asm!(concat!("mrs {}, S3_0_C0_C", $crm, "_", $op2), out(reg) v) };
                    v
                })*
                _ => 0,
            }
        };
    }
    id!(
        1,0; 1,1; 1,2; 1,3; 1,4; 1,5; 1,6; 1,7;
        2,0; 2,1; 2,2; 2,3; 2,4; 2,5; 2,6; 2,7;
        3,0; 3,1; 3,2; 3,3; 3,4; 3,5; 3,6; 3,7;
        4,0; 4,1; 4,2; 4,3; 4,4; 4,5; 4,6; 4,7;
        5,0; 5,1; 5,2; 5,3; 5,4; 5,5; 5,6; 5,7;
        6,0; 6,1; 6,2; 6,3; 6,4; 6,5; 6,6; 6,7;
        7,0; 7,1; 7,2; 7,3; 7,4; 7,5; 7,6; 7,7;
    )
}

// ------------------------------------------------------------- self-test

macro_rules! guest_bytes {
    ($start:ident, $end:ident) => {{
        unsafe extern "C" {
            static $start: u8;
            static $end: u8;
        }
        // SAFETY: both labels are in the same section, start before end.
        unsafe {
            let start = &raw const $start;
            let len = (&raw const $end).offset_from(start) as usize;
            core::slice::from_raw_parts(start, len)
        }
    }};
}

// Tiny guests that check the hypervisor does what docs/hypervisor.md says.
// They run at EL1 in their own VM, from the start of their RAM.
core::arch::global_asm!(
    r#"
.section .rodata.guests, "a"
.balign 4

// Prints over its UART, asks PSCI for its version, prints it, powers off.
.global guest_hello_start, guest_hello_end
guest_hello_start:
    movz    x1, #0x0900, lsl #16        // UART data register
    adr     x2, 1f
0:  ldrb    w3, [x2], #1
    cbz     w3, 2f
    str     w3, [x1]
    b       0b
2:  movz    x0, #0x8400, lsl #16        // PSCI_VERSION
    hvc     #0
    lsr     x0, x0, #16                 // major version, one digit
    add     w0, w0, #'0'
    str     w0, [x1]
    mov     w0, #'\n'
    str     w0, [x1]
    movz    x0, #0x8400, lsl #16        // SYSTEM_OFF
    movk    x0, #0x0008
    hvc     #0
    b       .
1:  .asciz  "hello from a guest at EL1, PSCI major version "
.balign 4
guest_hello_end:

// Reads the first byte past its RAM. Stage 2 has nothing there.
.global guest_escape_start, guest_escape_end
guest_escape_start:
    movz    x1, #0x5000, lsl #16        // 0x4000_0000 + 256 MiB
    ldr     x0, [x1]
    b       .
.balign 4
guest_escape_end:

// Reads the GIC's hypervisor control interface, where gen keeps the
// guest's list registers. Only gen may touch it.
.global guest_gic_start, guest_gic_end
guest_gic_start:
    movz    x1, #0x0803, lsl #16
    ldr     w0, [x1]
    b       .
.balign 4
guest_gic_end:

// Never stops on its own.
.global guest_spin_start, guest_spin_end
guest_spin_start:
    b       .
.balign 4
guest_spin_end:
"#
);

/// Run the guests above and check each one ends the documented way. Any
/// surprise panics, which fails every CI job that boots with the
/// hypervisor.
pub fn self_test() {
    let hello = run_test("hello", guest_bytes!(guest_hello_start, guest_hello_end));
    assert_eq!(hello.0, Stop::PowerOff, "hypervisor self-test: hello");
    assert_eq!(hello.1, ["hello from a guest at EL1, PSCI major version 1"], "hypervisor self-test: hello output");

    let escape = run_test("escape", guest_bytes!(guest_escape_start, guest_escape_end));
    assert!(
        matches!(&escape.0, Stop::Fault(why) if why.starts_with("read 0x50000000,")),
        "hypervisor self-test: escape: {:?}",
        escape.0
    );
    let gic = run_test("gic", guest_bytes!(guest_gic_start, guest_gic_end));
    assert!(
        matches!(&gic.0, Stop::Fault(why) if why.starts_with("read 0x8030000,")),
        "hypervisor self-test: gic: {:?}",
        gic.0
    );
    let spin = run_test("spin", guest_bytes!(guest_spin_start, guest_spin_end));
    assert_eq!(spin.0, Stop::OutOfTime, "hypervisor self-test: spin");
    timer_waits_for_a_list_register();
}

/// The guest's timer expires while every list register is busy (devices
/// interrupting): it must stay unmasked until gen can raise it, or the
/// guest never hears from its timer again.
fn timer_waits_for_a_list_register() {
    let mut vm = Vm::new(GUEST_IPA_BASE, 0);
    let Some(v3) = vm.gic.as_ref().map(Distributor::is_v3) else { return };
    // What the guest's GIC driver does: enable the distributor, the timer
    // and the shared interrupts.
    let enable = |vm: &mut Vm| {
        let gic = vm.gic.as_mut().unwrap();
        gic.write(&mut vm.ctx, 0x000, 4, 0b11);
        gic.write(&mut vm.ctx, 0x104, 4, 0xffff_ffff);
        if v3 {
            gic.write_redist(0x1_0100, 4, 1 << TIMER_IRQ);
        } else {
            gic.write(&mut vm.ctx, 0x100, 4, 1 << TIMER_IRQ);
        }
    };
    enable(&mut vm);
    let mut spi = 32;
    while vm.gic.as_mut().unwrap().raise(&mut vm.ctx, spi) {
        spi += 1;
    }
    vm.ctx.sys[sys::CNTV_CTL] = 0b01; // enabled, not masked, and expired:
    vm.ctx.sys[sys::CNTV_CVAL] = 0;
    vm.raise_interrupts();
    assert_eq!(vm.ctx.sys[sys::CNTV_CTL], 0b01, "hypervisor self-test: timer masked but not raised");
    // The guest completes its interrupts: the list registers are free.
    vm.gic = Some(Distributor::new(v3, &mut vm.ctx));
    enable(&mut vm);
    vm.raise_interrupts();
    let gic = vm.gic.as_ref().unwrap();
    assert!(gic.in_flight(&vm.ctx, TIMER_IRQ), "hypervisor self-test: timer not raised");
    assert_eq!(vm.ctx.sys[sys::CNTV_CTL], 0b11, "hypervisor self-test: timer raised but not masked");
    // The guest takes it, and while it handles it, programs the timer
    // again, which expires before it completes: that is one more interrupt.
    if v3 {
        let lr = (0..hyp::ICH_LRS).find(|&i| vm.ctx.ich_lr[i] as u32 == TIMER_IRQ).unwrap();
        vm.ctx.ich_lr[lr] = (vm.ctx.ich_lr[lr] & !(0b11 << 62)) | (0b10 << 62);
        vm.ctx.sys[sys::CNTV_CTL] = 0b01;
        vm.raise_interrupts();
        assert_eq!(vm.ctx.ich_lr[lr] >> 62, 0b11, "hypervisor self-test: timer expiry lost while active");
    }
    crate::println!("gen: guest timer with busy list registers: ok");
}

fn run_test(name: &str, code: &[u8]) -> (Stop, Vec<String>) {
    crate::println!("gen: running guest '{name}'");
    let mut vm = Vm::new(GUEST_IPA_BASE, 0);
    vm.echo = Some("guest: ");
    vm.load(GUEST_IPA_BASE, code);
    let stop = vm.run(3);
    crate::println!("gen: -> {stop:?}");
    (stop, vm.console)
}
