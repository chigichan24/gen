//! The date, for certificates and A2UI timestamps: a PL031 real-time clock
//! at `board::RTC_PL031`, or the Pixel 8's PMIC. gen never sets a clock.

use alloc::format;
use alloc::string::String;

/// Seconds since the Unix epoch, or 0 (1970-01-01) if this device does not
/// know the date.
pub fn now() -> u64 {
    match crate::board::RTC_PL031 {
        // SAFETY: the board's PL031; the data register is at offset 0.
        Some(base) => unsafe { (base as *const u32).read_volatile() as u64 },
        #[cfg(feature = "board-pixel8")]
        None => pmic(),
        #[cfg(not(feature = "board-pixel8"))]
        None => 0,
    }
}

/// The PMIC's date. It is read once; from then on the CPU's counter tells
/// how much time went by. A failed read is tried again at the next call.
#[cfg(feature = "board-pixel8")]
fn pmic() -> u64 {
    use crate::zuma;
    /// The date when the CPU's counter was 0.
    static mut START: Option<u64> = None;
    let uptime = zuma::counter() / zuma::frequency();
    // SAFETY: one core runs kernel code, and never from an interrupt here.
    if let Some(start) = unsafe { START } {
        return start + uptime;
    }
    let Some(now) = zuma::rtc() else {
        crate::println!("gen: clock: the PMIC gives no date");
        return 0;
    };
    let built = env!("GEN_BUILT").parse().unwrap_or(u64::MAX);
    if !crate::s2mpg14_rtc::plausible(now, built) {
        crate::println!("gen: clock: the PMIC says {}, but gen was built {}: not used", utc(now), utc(built));
        return 0;
    }
    crate::println!("gen: clock: {} from the PMIC", utc(now));
    // SAFETY: as above.
    unsafe { START = Some(now.saturating_sub(uptime)) };
    now
}

/// `now()` as an ISO 8601 UTC timestamp, e.g. `2026-12-13T14:42:00Z`.
pub fn iso8601() -> String {
    utc(now())
}

fn utc(secs: u64) -> String {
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
