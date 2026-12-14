//! The kernel's console: a PL011 UART where the board has one, and always
//! a ring of the most recent output that the screen log (`screen_log.rs`)
//! can show on boards without a serial port.
//!
//! QEMU's PL011 is ready after reset, so we only write to the data
//! register. Real hardware needs baud-rate and line-control setup first.

use core::fmt;
use core::sync::atomic::{AtomicUsize, Ordering};

const DR: usize = 0x00; // data register
const FR: usize = 0x18; // flag register
const FR_TXFF: u32 = 1 << 5; // transmit FIFO full
const FR_RXFE: u32 = 1 << 4; // receive FIFO empty

pub struct Uart;

/// The last `LOG_SIZE` bytes printed.
pub const LOG_SIZE: usize = 16 * 1024;
static mut LOG: [u8; LOG_SIZE] = [0; LOG_SIZE];
/// Bytes ever written; the newest is at `(WRITTEN - 1) % LOG_SIZE`.
static WRITTEN: AtomicUsize = AtomicUsize::new(0);

/// Call `f` with the logged bytes, oldest first (at most two slices).
pub fn with_log(mut f: impl FnMut(&[u8])) {
    let written = WRITTEN.load(Ordering::Relaxed);
    // SAFETY: one core; the log is only appended to, and a torn read shows
    // at worst a garbled character.
    let log = unsafe { &*(&raw const LOG) };
    if written <= LOG_SIZE {
        f(&log[..written]);
    } else {
        let at = written % LOG_SIZE;
        f(&log[at..]);
        f(&log[..at]);
    }
}

impl Uart {
    fn reg(offset: usize) -> Option<*mut u32> {
        crate::board::UART_PL011.map(|base| (base + offset) as *mut u32)
    }

    pub fn put_byte(&mut self, byte: u8) {
        let at = WRITTEN.fetch_add(1, Ordering::Relaxed) % LOG_SIZE;
        // SAFETY: one core writes the log; see `with_log`.
        unsafe { (*(&raw mut LOG))[at] = byte };
        if let (Some(dr), Some(fr)) = (Self::reg(DR), Self::reg(FR)) {
            // SAFETY: the board's PL011 MMIO region; only this core uses it.
            unsafe {
                while fr.read_volatile() & FR_TXFF != 0 {}
                dr.write_volatile(byte as u32);
            }
        }
    }

    /// A byte typed on the serial console, if one is waiting.
    pub fn try_read_byte(&mut self) -> Option<u8> {
        let (dr, fr) = (Self::reg(DR)?, Self::reg(FR)?);
        // SAFETY: the board's PL011 MMIO region.
        unsafe {
            if fr.read_volatile() & FR_RXFE != 0 {
                None
            } else {
                Some(dr.read_volatile() as u8)
            }
        }
    }
}

impl fmt::Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                self.put_byte(b'\r');
            }
            self.put_byte(b);
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _ = write!($crate::uart::Uart, $($arg)*);
    }};
}

#[macro_export]
macro_rules! println {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _ = writeln!($crate::uart::Uart, $($arg)*);
    }};
}
