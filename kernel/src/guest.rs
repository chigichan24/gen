//! Booting a Linux guest: from a guest bundle to a running `Vm`.
//!
//! A guest bundle is the kernel and initial RAM disk of a guest, with its
//! command line, in one file (format below). gen finds it in guest RAM at
//! `BUNDLE_IPA`, where QEMU loads it (`tools/qemu.py --guest`); a board
//! would read it from storage. gen lays the guest's RAM out as Linux's
//! arm64 boot protocol asks (Documentation/arch/arm64/booting.rst), writes
//! a device tree describing exactly the machine `vm.rs` emulates, and
//! starts the kernel with x0 pointing at it.
//!
//! Bundle format, version 1 (little-endian):
//!
//! | Offset | Size | Field |
//! | --- | --- | --- |
//! | 0 | 8 | magic `GENGUEST` |
//! | 8 | 4 | version, 1 |
//! | 12 | 4 | reserved, 0 |
//! | 16 | 8 | kernel offset in the bundle |
//! | 24 | 8 | kernel size (an arm64 `Image`) |
//! | 32 | 8 | initrd offset |
//! | 40 | 8 | initrd size (0: none) |
//! | 48 | 256 | kernel command line, NUL-terminated |
//!
//! Guest bundles are built in gen-AppFunctions (`guest/`).

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use crate::fdt::Fdt;
use crate::model::LineLink;
use crate::vm::Stop;
use crate::isolation::GUEST_RAM_SIZE;
use crate::stage2::{self, GUEST_IPA_BASE, GUEST_IPA_END};
use crate::vgic;
use crate::vpci;
use crate::vconsole::Pipe;
use crate::vm::{Vm, UART_IPA};
use core::cell::RefCell;

/// Where gen looks for a bundle: 192 MiB into guest RAM (up to 64 MiB),
/// or, for a bigger one such as Android's, at the start of high guest RAM
/// when there is some (`tools/qemu.py --guest-gib`).
pub const BUNDLE_IPA: u64 = GUEST_IPA_BASE + 0x0c00_0000;
pub const BUNDLE_HIGH_IPA: u64 = stage2::GUEST_HIGH_IPA;
/// Where the guest's RAM is laid out for Linux.
const KERNEL_IPA: u64 = GUEST_IPA_BASE + 0x0020_0000; // 2 MiB aligned
const DTB_IPA: u64 = GUEST_IPA_BASE + 0x07e0_0000;
const INITRD_IPA: u64 = GUEST_IPA_BASE + 0x0800_0000;

const MAGIC: &[u8; 8] = b"GENGUEST";
const HEADER: u64 = 48 + 256;

pub struct Bundle {
    /// Where the bundle is: `BUNDLE_IPA` or `BUNDLE_HIGH_IPA`.
    at: u64,
    kernel: (u64, u64),
    initrd: (u64, u64),
    pub cmdline: String,
}

fn read_u64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// A slice of guest RAM, if `[ipa, ipa + len)` is all guest RAM.
fn guest_slice(ipa: u64, len: u64) -> Option<&'static mut [u8]> {
    let pa = crate::vm::guest_pa(ipa, len)?;
    // SAFETY: `translate` checked the range is guest RAM, which gen maps
    // for itself as data and uses for nothing else.
    Some(unsafe { core::slice::from_raw_parts_mut(pa as *mut u8, len as usize) })
}

/// Where a bundle from the initial RAM disk was copied, and how big it is.
pub struct Loaded {
    pub from: u64,
    pub to: u64,
    pub len: u64,
}

/// Where gen's raw image puts an appended guest bundle: this far after the
/// start of the image, the image's own bytes rounded up to 64 KiB
/// (`tools/pixel8_bootimg.py --guest`).
pub fn appended_offset() -> u64 {
    unsafe extern "C" {
        static _start: u8;
        static __image_end: u8;
    }
    // Only the addresses of the linker symbols are taken.
    let len = (&raw const __image_end as u64) - (&raw const _start as u64);
    (len + 0xffff) & !0xffff
}

/// The range of a guest bundle appended to gen's image loaded at
/// `loaded_at`, if one is there: only its header is read (through a
/// temporary mapping), so nothing past it is touched when there is none.
pub fn appended_bundle(loaded_at: u64) -> Option<crate::fdt_read::Range> {
    let at = loaded_at + appended_offset();
    let header = crate::mmu::with_mapped_read_only(at, at + HEADER, || {
        let mut h = [0u8; HEADER as usize];
        // SAFETY: mapped for the call; the bootloader loaded the whole
        // kernel part of the boot image, which holds the header when a
        // bundle is there (and is RAM it copied anyway when not).
        unsafe { core::ptr::copy_nonoverlapping(at as *const u8, h.as_mut_ptr(), h.len()) };
        h
    });
    if &header[..8] != MAGIC {
        return None;
    }
    let len = [16, 32]
        .iter()
        .map(|&f| read_u64(&header, f).saturating_add(read_u64(&header, f + 8)))
        .max()
        .unwrap()
        .max(HEADER);
    Some(crate::fdt_read::Range { start: at, size: len })
}

/// Find a guest bundle in the initial RAM disk the bootloader loaded and
/// copy it to where `find` looks: `BUNDLE_IPA` if it fits in 64 MiB, else
/// the start of high guest RAM (`high_gibs` GiB of it). This is how a guest
/// reaches a phone: `tools/pixel8_bootimg.py --guest` puts the bundle in the
/// boot image's ramdisk. The bootloader may put other ramdisks before it
/// (the board's vendor ramdisk) and boot configuration after it, so gen
/// scans the whole range for the bundle's magic.
///
/// Runs with the MMU on and `initrd` mapped (`mmu::with_mapped_read_only`):
/// with the MMU off every access is uncached, and scanning the Pixel 8's
/// 50 MiB of ramdisks took about a minute, long enough to upset the board's
/// firmware.
///
/// # Safety
/// `initrd` must be mapped and RAM, and guest RAM (low, and the `high_gibs`
/// high GiBs) must be free RAM nobody else uses.
pub unsafe fn load_from_initrd(initrd: crate::fdt_read::Range, high_gibs: u64) -> Result<Option<Loaded>, String> {
    use crate::isolation::{BLOCK_1G, GUEST_HIGH_START, GUEST_RAM_START};
    let (start, end) = (initrd.start, initrd.end());
    let word = |at: u64| -> u64 {
        // SAFETY: the caller guarantees the initrd is RAM; `at` is aligned
        // and at most 7 bytes past its end, inside the same word.
        unsafe { core::ptr::read_volatile(at as *const u64) }
    };
    // Bytes `at..at + 8`, from aligned words.
    let read = |at: u64| -> u64 {
        let (base, shift) = (at & !7, (at & 7) * 8);
        if shift == 0 { word(base) } else { (word(base) >> shift) | (word(base + 8) << (64 - shift)) }
    };
    let magic = u64::from_le_bytes(*MAGIC);
    let mut base = start & !7;
    let mut next = word(base);
    while base + 16 <= end {
        let (w0, w1) = (next, word(base + 8));
        next = w1;
        for shift in 0..8u64 {
            let at = base + shift;
            let candidate = if shift == 0 { w0 } else { (w0 >> (shift * 8)) | (w1 << (64 - shift * 8)) };
            if candidate != magic || at < start || at + HEADER > end {
                continue;
            }
            let mut header = [0u8; HEADER as usize];
            for (i, chunk) in header.chunks_mut(8).enumerate() {
                chunk.copy_from_slice(&read(at + 8 * i as u64).to_le_bytes()[..chunk.len()]);
            }
            if u32::from_le_bytes(header[8..12].try_into().unwrap()) != 1 {
                continue;
            }
            let len = [16, 32]
                .iter()
                .map(|&f| read_u64(&header, f).saturating_add(read_u64(&header, f + 8)))
                .max()
                .unwrap()
                .max(HEADER);
            if len > end - at {
                return Err(format!("guest bundle at {at:#x}: {len} bytes, but the ramdisk ends {} bytes after it", end - at));
            }
            let low_room = GUEST_IPA_END - BUNDLE_IPA;
            let to = if len <= low_room {
                GUEST_RAM_START + (BUNDLE_IPA - GUEST_IPA_BASE)
            } else if len <= high_gibs * BLOCK_1G {
                GUEST_HIGH_START
            } else {
                return Err(format!("guest bundle of {len} bytes does not fit in guest RAM"));
            };
            let len8 = (len + 7) & !7;
            if to < at + len8 && at < to + len8 {
                return Err(format!("the ramdisk at {start:#x}..{end:#x} overlaps guest RAM at {to:#x}"));
            }
            // SAFETY: the caller guarantees guest RAM is free and mapped,
            // and the initrd mapped; the two do not overlap (checked above).
            unsafe { core::ptr::copy_nonoverlapping(at as *const u8, to as *mut u8, len as usize) };
            return Ok(Some(Loaded { from: at, to, len }));
        }
        base += 8;
    }
    Ok(None)
}

/// The bundle QEMU loaded, if there is one. Its contents are checked
/// before anything is copied.
pub fn find() -> Result<Option<Bundle>, String> {
    let high = crate::mmu::guest_gibs() * crate::isolation::BLOCK_1G;
    let places = [(BUNDLE_IPA, GUEST_IPA_END - BUNDLE_IPA), (BUNDLE_HIGH_IPA, high)];
    for (at, available) in places {
        let Some(header) = guest_slice(at, HEADER.min(available)) else { continue };
        if header.len() as u64 == HEADER && &header[..8] == MAGIC {
            return parse(at, available, header).map(Some);
        }
    }
    Ok(None)
}

fn parse(at: u64, available: u64, header: &[u8]) -> Result<Bundle, String> {
    if u32::from_le_bytes(header[8..12].try_into().unwrap()) != 1 {
        return Err(String::from("guest bundle: unknown version"));
    }
    let part = |field: usize| -> Result<(u64, u64), String> {
        let (off, len) = (read_u64(header, field), read_u64(header, field + 8));
        if off < HEADER || off > available || len > available - off {
            return Err(String::from("guest bundle: a part lies outside guest RAM"));
        }
        Ok((at + off, len))
    };
    let kernel = part(16)?;
    let initrd = part(32)?;
    let cmd = &header[48..48 + 256];
    let end = cmd.iter().position(|&b| b == 0).ok_or("guest bundle: unterminated command line")?;
    let cmdline = String::from(core::str::from_utf8(&cmd[..end]).map_err(|_| "guest bundle: command line is not UTF-8")?);
    Ok(Bundle { at, kernel, initrd, cmdline })
}

/// Lay out guest RAM for Linux from `bundle` and return the VM, ready to run.
pub fn boot(bundle: &Bundle) -> Result<Vm, String> {
    let v3 = crate::gic::version() == 3;
    if v3 && !crate::hyp::gic3_ok() {
        return Err(String::from("this GICv3 has too few list registers for a guest"));
    }
    // The arm64 Image header: text_offset at 8, image_size (with .bss) at 16,
    // magic "ARM\x64" at 56.
    let (k_ipa, k_len) = bundle.kernel;
    let image = guest_slice(k_ipa, k_len).ok_or("kernel outside guest RAM")?;
    if k_len < 64 || &image[56..60] != b"ARM\x64" {
        return Err(String::from("the kernel is not an arm64 Image"));
    }
    let text_offset = read_u64(image, 8);
    let image_size = read_u64(image, 16).max(k_len);
    let entry = KERNEL_IPA + text_offset;
    if entry + image_size > DTB_IPA {
        return Err(format!("the kernel needs {image_size} bytes; there is room for {}", DTB_IPA - entry));
    }
    let (i_ipa, i_len) = bundle.initrd;
    // The initrd goes up to the bundle, or the end of the first part of
    // guest RAM if the bundle is in the high part.
    let room = if bundle.at == BUNDLE_IPA { BUNDLE_IPA } else { GUEST_IPA_END } - INITRD_IPA;
    if i_len > room {
        return Err(format!("the initrd is {i_len} bytes; there is room for {room}"));
    }
    // Copy the kernel, then the initrd, out of the bundle. Every range is
    // inside guest RAM and none overlaps the bundle (checked above).
    // vCPUs: one on gen's core, and with GICv3 one more per worker core
    // (smp.rs), at most `gen.vcpus=N` (default: as many as there are).
    let want = args().get("vcpus").and_then(|n| n.parse().ok()).unwrap_or(vgic::MAX_VCPUS);
    let vcpus = if v3 { want.min(1 + crate::smp::up()) } else { 1 };
    vgic::set_vcpus(vcpus);
    if vcpus > 1 {
        crate::println!("gen: the guest gets {vcpus} vCPUs");
    }
    let mut vm = Vm::new(entry, DTB_IPA);
    // Two log consoles: hvc1, unused, and hvc2, where an Android guest
    // writes its log (logcat, as on Cuttlefish); gen prints its warnings
    // and errors and the system server's progress.
    vm.add_log_console(None, "");
    vm.add_log_console(Some(android_log_worth_printing), "logcat: ");
    // The disk the host set aside for the guest, if any.
    if let Some(disk) = guest_disk() {
        crate::println!("gen: the guest's disk: {} MiB", disk.sectors() / 2048);
        vm.pci.add(alloc::boxed::Box::new(crate::vblk::VirtioBlk::new(disk)));
        // A guest with a disk is Android, which needs a display.
        vm.pci.add(alloc::boxed::Box::new(crate::vgpu::VirtioGpu));
    }
    copy_within_guest(k_ipa, entry, k_len);
    if i_len > 0 {
        copy_within_guest(i_ipa, INITRD_IPA, i_len);
    }
    let dtb = device_tree(&bundle.cmdline, if i_len > 0 { Some((INITRD_IPA, i_len)) } else { None }, v3);
    vm.load(DTB_IPA, &dtb);
    vm.sync_instructions(entry, image_size);
    Ok(vm)
}

/// gen's boot arguments (`fdt_read::Args`), kept for the guest.
static mut ARGS: crate::fdt_read::Args = crate::fdt_read::Args::new();

pub fn set_args(args: crate::fdt_read::Args) {
    // SAFETY: one core; set once at boot.
    unsafe { *(&raw mut ARGS) = args };
}

pub fn args() -> crate::fdt_read::Args {
    // SAFETY: one core.
    unsafe { *(&raw const ARGS) }
}

/// The most the guest's writes to a read-only disk may take in RAM (gen's
/// heap is 32 MiB).
#[cfg(feature = "board-pixel8")]
const OVERLAY_LIMIT: usize = 4 << 20;
/// Read-ahead for the phone's storage: 4 MiB in 256 KiB pieces.
#[cfg(feature = "board-pixel8")]
const READ_CACHE: usize = 4 << 20;

/// The guest's disk: the one the host gave it (QEMU), or on the Pixel 8 the
/// partition `gen.guest_disk=NAME` names: `userdata` writable (it holds
/// the Android guest's disk), any other read-only with the guest's writes
/// kept in RAM (`overlay.rs`).
fn guest_disk() -> Option<alloc::boxed::Box<dyn crate::overlay::Storage>> {
    if let Some(disk) = crate::blk::Disk::guest() {
        return Some(alloc::boxed::Box::new(disk));
    }
    let args = args();
    let name = args.get("guest_disk")?;
    #[cfg(feature = "board-pixel8")]
    match crate::ufs::Partition::find(name) {
        Ok(p) if p.writable => {
            crate::println!("gen: the guest's disk is the phone's {name} partition, writable");
            return Some(alloc::boxed::Box::new(crate::overlay::ReadCache::new(p, READ_CACHE)));
        }
        Ok(p) => {
            crate::println!("gen: the guest's disk is the phone's {name} partition, read-only (writes stay in RAM)");
            let p = crate::overlay::ReadCache::new(p, READ_CACHE);
            return Some(alloc::boxed::Box::new(crate::overlay::Overlay::new(p, OVERLAY_LIMIT)));
        }
        Err(e) => crate::println!("gen: no guest disk {name}: {e}"),
    }
    #[cfg(not(feature = "board-pixel8"))]
    crate::println!("gen: gen.guest_disk={name} needs the phone's storage; no guest disk");
    None
}

/// A logcat line (`-v threadtime`: date, time, pid, tid, priority, tag) of
/// priority warning or above, or from the services that tell how far
/// Android's boot has come.
fn android_log_worth_printing(line: &str) -> bool {
    // The HALs a phone has and gen's guest does not (NFC, radio, UWB,
    // Bluetooth, Thread) are looked up again every second: not worth gen's
    // log.
    if line.contains("Could not find") || line.contains("is not supported") {
        return false;
    }
    let mut fields = line.split_whitespace().skip(4);
    let priority = fields.next().unwrap_or("");
    let tag = fields.next().unwrap_or("");
    matches!(priority, "W" | "E" | "F")
        || ["SystemServer", "ActivityManager", "BootReceiver", "AppFunction"].iter().any(|t| tag.starts_with(t))
}

fn copy_within_guest(from: u64, to: u64, len: u64) {
    let src = crate::vm::guest_pa(from, len).expect("checked by the caller");
    let dst = crate::vm::guest_pa(to, len).expect("checked by the caller");
    // SAFETY: both ranges are guest RAM; `copy` allows overlap.
    unsafe { core::ptr::copy(src as *const u8, dst as *mut u8, len as usize) };
}

/// The machine `vm.rs` emulates, for Linux: one CPU with PSCI over HVC,
/// the generic timer, a GICv2 or GICv3 (`gic3`, as the host has), a PL011
/// UART, a virtio console, and RAM. Nothing else.
pub fn device_tree(cmdline: &str, initrd: Option<(u64, u64)>, gic3: bool) -> Vec<u8> {
    const GIC: u32 = 1;
    const CLOCK: u32 = 2;
    // GIC interrupt specifiers: <type number flags>.
    const SPI: u32 = 0;
    const PPI: u32 = 1;
    const LEVEL_HIGH: u32 = 4;
    const PPI_ONE_CPU: u32 = 1 << 8;

    let mut dt = Fdt::new();
    dt.str("compatible", "linux,dummy-virt");
    dt.str("model", "gen guest");
    dt.u32("#address-cells", 2);
    dt.u32("#size-cells", 2);
    dt.u32("interrupt-parent", GIC);

    dt.begin("chosen");
    dt.str("bootargs", cmdline);
    dt.str("stdout-path", "/pl011@9000000");
    if let Some((start, len)) = initrd {
        dt.u64s("linux,initrd-start", &[start]);
        dt.u64s("linux,initrd-end", &[start + len]);
    }
    dt.end();

    dt.begin("memory@40000000");
    dt.str("device_type", "memory");
    // On the Pixel 8 the top of guest RAM keeps gen's log across resets.
    #[cfg(feature = "board-pixel8")]
    let low = GUEST_RAM_SIZE - crate::lastlog::AREA_SIZE;
    #[cfg(not(feature = "board-pixel8"))]
    let low = GUEST_RAM_SIZE;
    let high = crate::mmu::guest_gibs() * crate::isolation::BLOCK_1G;
    if high > 0 {
        dt.u64s("reg", &[GUEST_IPA_BASE, low, stage2::GUEST_HIGH_IPA, high]);
    } else {
        dt.u64s("reg", &[GUEST_IPA_BASE, low]);
    }
    dt.end();

    dt.begin("cpus");
    dt.u32("#address-cells", 1);
    dt.u32("#size-cells", 0);
    let vcpus = if gic3 { vgic::vcpus() } else { 1 };
    for v in 0..vcpus {
        dt.begin(&format!("cpu@{v}"));
        dt.str("device_type", "cpu");
        dt.str("compatible", "arm,armv8");
        dt.u32("reg", v as u32);
        dt.str("enable-method", "psci");
        dt.end();
    }
    dt.end();

    dt.begin("psci");
    dt.strs("compatible", &["arm,psci-1.0", "arm,psci-0.2"]);
    dt.str("method", "hvc");
    dt.end();

    dt.begin("intc@8000000");
    if gic3 {
        dt.str("compatible", "arm,gic-v3");
        dt.u64s("reg", &[vgic::GICD_IPA, vgic::GICD_SIZE, vgic::GICR_IPA, vgic::gicr_size(vcpus)]);
    } else {
        dt.str("compatible", "arm,cortex-a15-gic");
        dt.u64s("reg", &[vgic::GICD_IPA, vgic::GICD_SIZE, stage2::GICC_IPA, stage2::GICV_SIZE]);
    }
    dt.u32("#interrupt-cells", 3);
    // No unit address in interrupt-map entries that point here.
    dt.u32("#address-cells", 0);
    dt.empty("interrupt-controller");
    dt.u32("phandle", GIC);
    dt.end();

    dt.begin("timer");
    dt.str("compatible", "arm,armv8-timer");
    // GICv2 PPI specifiers carry a CPU mask; GICv3 ones do not.
    let cpus = if gic3 { 0 } else { PPI_ONE_CPU };
    let ppi = |n: u32| [PPI, n, cpus | LEVEL_HIGH];
    let irqs: Vec<u32> = [13, 14, 11, 10].iter().flat_map(|&n| ppi(n)).collect();
    dt.u32s("interrupts", &irqs);
    dt.empty("always-on");
    dt.end();

    dt.begin("apb-pclk");
    dt.str("compatible", "fixed-clock");
    dt.u32("#clock-cells", 0);
    dt.u32("clock-frequency", 24_000_000);
    dt.str("clock-output-names", "clk24mhz");
    dt.u32("phandle", CLOCK);
    dt.end();

    // A generic ECAM host bridge; slot n interrupts with SPI FIRST_IRQ + n.
    dt.begin("pcie@3f000000");
    dt.str("compatible", "pci-host-ecam-generic");
    dt.str("device_type", "pci");
    dt.u64s("reg", &[vpci::ECAM_IPA, vpci::ECAM_SIZE]);
    dt.u32s("bus-range", &[0, 0]);
    dt.u32("#address-cells", 3);
    dt.u32("#size-cells", 2);
    dt.u32("#interrupt-cells", 1);
    dt.empty("dma-coherent");
    const MEM32: u32 = 0x0200_0000;
    let window = [MEM32, 0, vpci::MMIO_IPA as u32, 0, vpci::MMIO_IPA as u32, 0, vpci::MMIO_SIZE as u32];
    dt.u32s("ranges", &window);
    let map: Vec<u32> = (0..vpci::SLOTS_MAX)
        .flat_map(|n| [(n as u32) << 11, 0, 0, 1, GIC, SPI, vpci::Pci::irq(n) - 32, LEVEL_HIGH])
        .collect();
    dt.u32s("interrupt-map", &map);
    dt.u32s("interrupt-map-mask", &[0xf800, 0, 0, 7]);
    dt.end();

    dt.begin("pl011@9000000");
    dt.strs("compatible", &["arm,pl011", "arm,primecell"]);
    dt.u64s("reg", &[UART_IPA, 0x1000]);
    dt.u32s("interrupts", &[SPI, crate::vm::UART_IRQ - 32, LEVEL_HIGH]);
    dt.u32s("clocks", &[CLOCK, CLOCK]);
    dt.strs("clock-names", &["uartclk", "apb_pclk"]);
    dt.end();

    dt.finish()
}

/// The provider link to a guest: lines go through the guest's virtio
/// console (`vconsole.rs`, on PCI). While gen waits for a reply, the guest
/// runs, and returns to gen as soon as it has written a whole line.
pub struct GuestLink {
    pipe: Rc<RefCell<Pipe>>,
}

impl LineLink for GuestLink {
    fn send_line(&mut self, line: &str) {
        let mut pipe = self.pipe.borrow_mut();
        pipe.to_guest.extend(line.as_bytes());
        pipe.to_guest.push_back(b'\n');
    }

    fn try_line(&mut self) -> Option<String> {
        let mut pipe = self.pipe.borrow_mut();
        let from = &mut pipe.from_guest;
        let end = from.iter().position(|&b| b == b'\n')?;
        let line: Vec<u8> = from.drain(..=end).collect();
        // A terminal in the guest may end lines with CR LF (and echo what
        // gen sent that way before the provider makes it raw); the
        // protocol's lines end at LF.
        let line = line.strip_suffix(b"\n").unwrap_or(&line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        Some(String::from_utf8_lossy(line).into_owned())
    }

    fn idle(&mut self) {
        run_guest(true);
    }
}

/// The one guest, once booted. It lives here rather than in its link so
/// that it keeps running when nothing talks to it (`idle`).
static mut GUEST: Option<Vm> = None;
static mut LINK_TAKEN: bool = false;

/// Keep the booted guest; it runs whenever gen is idle or waits for it.
pub fn offer(mut vm: Vm) {
    vm.echo = Some("guest: ");
    // SAFETY: one core; set once at boot, before anything runs the guest.
    unsafe { *(&raw mut GUEST) = Some(vm) };
}

/// Was a guest booted?
pub fn present() -> bool {
    with_guest(|_| ()).is_some()
}

/// Run `f` on the booted guest, if there is one (the debug bridge's
/// `guest` commands).
pub fn with_guest<R>(f: impl FnOnce(&mut Vm) -> R) -> Option<R> {
    // SAFETY: one core; only gen's main flow touches the guest, and the
    // bridge runs there, never while the guest runs.
    unsafe { (*(&raw mut GUEST)).as_mut().map(f) }
}

/// The provider link to the guest, once (`provider::attach`).
pub fn take() -> Option<GuestLink> {
    // SAFETY: one core; only touched from gen's main flow.
    unsafe {
        let vm = (*(&raw const GUEST)).as_ref()?;
        if *(&raw const LINK_TAKEN) {
            return None;
        }
        *(&raw mut LINK_TAKEN) = true;
        Some(GuestLink { pipe: vm.link.clone() })
    }
}

/// Let the guest run for up to one tick (`until_line`: or until it has
/// written a line to the provider link). Sleeps until the next interrupt
/// instead if there is no running guest.
fn run_guest(until_line: bool) {
    // SAFETY: one core; the guest is only run from gen's main flow, never
    // from an interrupt handler, so this is the only reference.
    let vm = unsafe { (*(&raw mut GUEST)).as_mut() };
    let stop = vm.map(|vm| {
        vm.yield_on_line = until_line;
        vm.run(1)
    });
    #[cfg(feature = "board-pixel8")]
    if vm_ran(&stop) {
        crate::lastlog::save_now_and_then();
    }
    if !matches!(stop, Some(Stop::OutOfTime | Stop::Line)) {
        // No guest, or one that has stopped: nothing to run.
        // SAFETY: sleeps until the next interrupt.
        unsafe { core::arch::asm!("wfi") };
    }
}

#[cfg(feature = "board-pixel8")]
fn vm_ran(stop: &Option<Stop>) -> bool {
    stop.is_some()
}

/// gen has nothing to do until the next interrupt: give the time to the
/// guest, if there is one, or sleep.
pub fn idle() {
    crate::provider::poll();
    #[cfg(feature = "board-pixel8")]
    crate::zuma_wifi::idle();
    #[cfg(feature = "board-pixel8")]
    crate::zuma_aoc::idle();
    run_guest(false);
}
