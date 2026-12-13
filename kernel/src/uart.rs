//! Minimal driver for the PL011 UART that QEMU `virt` maps at 0x0900_0000.
//!
//! QEMU's model is ready after reset, so we only write to the data register.
//! Real hardware needs baud-rate and line-control setup first.

use core::fmt;

const PL011_BASE: usize = 0x0900_0000;
const DR: usize = 0x00; // data register
const FR: usize = 0x18; // flag register
const FR_TXFF: u32 = 1 << 5; // transmit FIFO full
const FR_RXFE: u32 = 1 << 4; // receive FIFO empty

pub struct Uart;

impl Uart {
    fn reg(offset: usize) -> *mut u32 {
        (PL011_BASE + offset) as *mut u32
    }

    pub fn put_byte(&mut self, byte: u8) {
        // SAFETY: the address is the PL011 MMIO region on QEMU `virt`,
        // and only this single-core boot path touches it so far.
        unsafe {
            while Self::reg(FR).read_volatile() & FR_TXFF != 0 {}
            Self::reg(DR).write_volatile(byte as u32);
        }
    }
}

impl Uart {
    /// A byte typed on the serial console, if one is waiting.
    pub fn try_read_byte(&mut self) -> Option<u8> {
        // SAFETY: PL011 MMIO on QEMU `virt`.
        unsafe {
            if Self::reg(FR).read_volatile() & FR_RXFE != 0 {
                None
            } else {
                Some(Self::reg(DR).read_volatile() as u8)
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
