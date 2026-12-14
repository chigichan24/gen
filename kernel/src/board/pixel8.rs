//! Google Pixel 8 ("shiba", Google Tensor G3 / "zuma").
//!
//! Booted with `fastboot boot` (docs/hardware.md). The bootloader (ABL)
//! enters the kernel at EL2, as on every pKVM phone, so gen's hypervisor
//! (`hyp.rs`) runs here and gen itself continues at EL1 with the physical
//! timer. zuma is not in mainline Linux; addresses are from the zuma device
//! tree and bring-up notes of the omarchy-mobile project (Pixel 8 Pro and
//! 8a, the same SoC and bootloader), checked there on phones:
//! - GICv3: distributor 0x1040_0000, redistributors 0x1044_0000.
//! - Timer: the EL1 physical timer, PPI 14, the standard wiring.
//! - Display: ABL's splash framebuffer at 0xfac0_0000 stays scanned out,
//!   a8r8g8b8; the Pixel 8's panel is 1080 x 2400. The panel runs in DSI
//!   command mode and ABL leaves the display controller's (DECON0) trigger
//!   masked (TRIG_CON reads 0x3070), so nothing drawn would reach the
//!   panel: writing 0x3061 unmasks it, as Linux bring-ups on the 8 Pro
//!   and 8a do.
//! - Watchdogs: two Samsung-style watchdogs (0x1006_0000, 0x1007_0000)
//!   that ABL leaves running; gen restarts them on every tick.
//! - No PL011 and no PL031: the debug UART is reached through the USB-C
//!   port with a special cable, and the clock is in the PMIC. gen logs to
//!   the screen instead.

use super::{DisplayKick, Framebuffer, GicRegions, Timer, Watchdog};

pub const NAME: &str = "Google Pixel 8";

pub const UART_PL011: Option<usize> = None;
pub const RTC_PL031: Option<usize> = None;

pub const GIC: GicRegions = GicRegions {
    distributor: 0x1040_0000,
    cpu_interface: 0,
    redistributors: 0x1044_0000,
};

pub const TIMER: Timer = Timer::Physical { irq: 16 + 14 };

pub const FRAMEBUFFER: Option<Framebuffer> = Some(Framebuffer {
    base: 0xfac0_0000,
    width: 1080,
    height: 2400,
    stride: 1080 * 4,
});

/// DECON0 TRIG_CON: hardware trigger on (bit 0), unmasked (bit 4 clear).
pub const DISPLAY_KICK: Option<DisplayKick> = Some(DisplayKick { register: 0x1947_0030, value: 0x3061 });

pub const WATCHDOG: Watchdog = Watchdog::Samsung(&[0x1006_0000, 0x1007_0000]);

/// No virtio on real hardware.
pub const VIRTIO_MMIO_BASE: usize = 0;
pub const VIRTIO_MMIO_STRIDE: usize = 0;
pub const VIRTIO_MMIO_SLOTS: usize = 0;

/// No semihosting: a panic stays on screen.
pub const CAN_EXIT: bool = false;
