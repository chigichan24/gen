//! PL031 real-time clock at `board::RTC_PL031`, for A2UI timestamps.

use alloc::format;
use alloc::string::String;

const PL031_DR: usize = crate::board::RTC_PL031; // data register at offset 0

/// Seconds since the Unix epoch.
pub fn now() -> u64 {
    // SAFETY: the board's PL031 data register.
    unsafe { (PL031_DR as *const u32).read_volatile() as u64 }
}

/// `now()` as an ISO 8601 UTC timestamp, e.g. `2026-12-13T14:42:00Z`.
pub fn iso8601() -> String {
    let secs = now();
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil-from-days, after Howard Hinnant's algorithm.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}
