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
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 => 28 + leap as u8,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if sec > 59 || min > 59 || hour > 23 || day == 0 || day > days_in_month {
        return None;
    }
    // Days since 1970-01-01 (Howard Hinnant's days-from-civil), with years
    // that start in March.
    let (y, m) = if month > 2 { (year, month as u64 - 3) } else { (year - 1, month as u64 + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + day as u64 - 1 - 719_468;
    Some(days * 86_400 + hour as u64 * 3600 + min as u64 * 60 + sec as u64)
}

/// Can it be `now`, for a gen built at `built`? A clock that was reset
/// starts in the past, and one more than 20 years ahead is wrong too.
pub fn plausible(now: u64, built: u64) -> bool {
    now >= built && now - built < 20 * 365 * 86_400
}
