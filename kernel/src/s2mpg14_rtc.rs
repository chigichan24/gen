//! The date in the Pixel 8's main PMIC (S2MPG14, block 2), decoded as
//! Google's driver does (rtc-s2mpg14.c). Reading it over ACPM is in
//! `zuma::rtc`.

/// The registers from SEC to YEAR, in order: second, minute, hour, weekday
/// (one bit per day), day, month, year since 2000. Binary, not BCD.
pub const FIRST: u8 = 0x06;
pub const COUNT: usize = 7;

/// CTRL bit 1: 24-hour mode. Clear only when the clock lost its power and
/// its registers were reset.
pub const CTRL: u8 = 0x00;
pub const CTRL_24H: u8 = 1 << 1;

/// UPDATE bit 0: copy the running time into the registers above. It does
/// not change the time.
pub const UPDATE: u8 = 0x01;
pub const UPDATE_READ: u8 = 1 << 0;

/// Seconds since the Unix epoch, or None if this is no date.
pub fn unix(r: [u8; COUNT]) -> Option<u64> {
    // Bit 6 of the hour is a PM flag, set beside the 24-hour value.
    let (sec, min, hour) = (r[0] & 0x7f, r[1] & 0x7f, r[2] & 0x1f);
    let (day, month, year) = (r[4] & 0x1f, r[5] & 0x0f, 2000 + (r[6] & 0x7f) as u64);
    crate::date::unix(year, month as u64, day as u64, hour as u64, min as u64, sec as u64)
}
