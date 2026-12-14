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
use alloc::string::String;
use alloc::vec::Vec;

use crate::fdt::Fdt;
use crate::model::LineLink;
use crate::vm::Stop;
use crate::isolation::GUEST_RAM_SIZE;
use crate::stage2::{self, GUEST_IPA_BASE, GUEST_IPA_END};
use crate::vgic;
use crate::vpci;
use crate::vm::{Vm, UART_IPA};

/// Where gen looks for a bundle: 192 MiB into guest RAM.
pub const BUNDLE_IPA: u64 = GUEST_IPA_BASE + 0x0c00_0000;
/// Where the guest's RAM is laid out for Linux.
const KERNEL_IPA: u64 = GUEST_IPA_BASE + 0x0020_0000; // 2 MiB aligned
const DTB_IPA: u64 = GUEST_IPA_BASE + 0x07e0_0000;
const INITRD_IPA: u64 = GUEST_IPA_BASE + 0x0800_0000;

const MAGIC: &[u8; 8] = b"GENGUEST";
const HEADER: u64 = 48 + 256;

pub struct Bundle {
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

/// The bundle QEMU loaded, if there is one. Its contents are checked
/// before anything is copied.
pub fn find() -> Result<Option<Bundle>, String> {
    let header = guest_slice(BUNDLE_IPA, HEADER).ok_or("no room for a bundle")?;
    if &header[..8] != MAGIC {
        return Ok(None);
    }
    if u32::from_le_bytes(header[8..12].try_into().unwrap()) != 1 {
        return Err(String::from("guest bundle: unknown version"));
    }
    let available = GUEST_IPA_END - BUNDLE_IPA;
    let part = |at: usize| -> Result<(u64, u64), String> {
        let (off, len) = (read_u64(header, at), read_u64(header, at + 8));
        if off < HEADER || off > available || len > available - off {
            return Err(String::from("guest bundle: a part lies outside guest RAM"));
        }
        Ok((BUNDLE_IPA + off, len))
    };
    let kernel = part(16)?;
    let initrd = part(32)?;
    let cmd = &header[48..48 + 256];
    let end = cmd.iter().position(|&b| b == 0).ok_or("guest bundle: unterminated command line")?;
    let cmdline = String::from(core::str::from_utf8(&cmd[..end]).map_err(|_| "guest bundle: command line is not UTF-8")?);
    Ok(Some(Bundle { kernel, initrd, cmdline }))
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
    if i_len > BUNDLE_IPA - INITRD_IPA {
        return Err(format!("the initrd is {i_len} bytes; there is room for {}", BUNDLE_IPA - INITRD_IPA));
    }
    // Copy the kernel, then the initrd, out of the bundle. Every range is
    // inside guest RAM and none overlaps the bundle header (checked above).
    let mut vm = Vm::new(entry, DTB_IPA);
    copy_within_guest(k_ipa, entry, k_len);
    if i_len > 0 {
        copy_within_guest(i_ipa, INITRD_IPA, i_len);
    }
    let dtb = device_tree(&bundle.cmdline, if i_len > 0 { Some((INITRD_IPA, i_len)) } else { None }, v3);
    vm.load(DTB_IPA, &dtb);
    vm.sync_instructions(entry, image_size);
    Ok(vm)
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
    let high = crate::mmu::guest_gibs() * crate::isolation::BLOCK_1G;
    if high > 0 {
        dt.u64s("reg", &[GUEST_IPA_BASE, GUEST_RAM_SIZE, stage2::GUEST_HIGH_IPA, high]);
    } else {
        dt.u64s("reg", &[GUEST_IPA_BASE, GUEST_RAM_SIZE]);
    }
    dt.end();

    dt.begin("cpus");
    dt.u32("#address-cells", 1);
    dt.u32("#size-cells", 0);
    dt.begin("cpu@0");
    dt.str("device_type", "cpu");
    dt.str("compatible", "arm,armv8");
    dt.u32("reg", 0);
    dt.str("enable-method", "psci");
    dt.end();
    dt.end();

    dt.begin("psci");
    dt.strs("compatible", &["arm,psci-1.0", "arm,psci-0.2"]);
    dt.str("method", "hvc");
    dt.end();

    dt.begin("intc@8000000");
    if gic3 {
        dt.str("compatible", "arm,gic-v3");
        dt.u64s("reg", &[vgic::GICD_IPA, vgic::GICD_SIZE, vgic::GICR_IPA, vgic::GICR_SIZE]);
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
/// console (`vconsole.rs`, on PCI). While gen waits for a reply, the guest runs.
pub struct GuestLink {
    pub vm: Vm,
}

impl LineLink for GuestLink {
    fn send_line(&mut self, line: &str) {
        let mut pipe = self.vm.link.borrow_mut();
        pipe.to_guest.extend(line.as_bytes());
        pipe.to_guest.push_back(b'\n');
    }

    fn try_line(&mut self) -> Option<String> {
        let mut pipe = self.vm.link.borrow_mut();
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
        match self.vm.run(1) {
            Stop::OutOfTime | Stop::Line => {}
            // A guest that has stopped answers nothing: let the caller's
            // deadline pass.
            _ => {
                // SAFETY: sleeps until the next interrupt.
                unsafe { core::arch::asm!("wfi") };
            }
        }
    }
}

impl GuestLink {
    pub fn new(mut vm: Vm) -> GuestLink {
        vm.echo = Some("guest: ");
        vm.yield_on_line = true;
        GuestLink { vm }
    }
}

static mut LINK: Option<GuestLink> = None;

/// Keep the booted guest as the provider link until `provider::attach`
/// takes it.
pub fn offer(link: GuestLink) {
    // SAFETY: one core; set at boot before `take`.
    unsafe { *(&raw mut LINK) = Some(link) };
}

pub fn take() -> Option<GuestLink> {
    // SAFETY: as for `offer`.
    unsafe { (*(&raw mut LINK)).take() }
}
