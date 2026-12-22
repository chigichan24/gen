//! The date a server puts on its answer (RFC 9110, `Date`).

/// Seconds from the Unix epoch to a date and time in UTC, or None if there
/// is no such date. Years from 1970.
pub fn unix(year: u64, month: u64, day: u64, hour: u64, min: u64, sec: u64) -> Option<u64> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 => 28 + leap as u64,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(1970..=9999).contains(&year) || sec > 59 || min > 59 || hour > 23 || day == 0 || day > days_in_month {
        return None;
    }
    // Howard Hinnant's days-from-civil, with years that start in March.
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec)
}

/// Can it be `now`, for a gen built at `built`? A clock that was reset
/// starts in the past, and one more than 20 years ahead is wrong too.
pub fn believable(now: u64, built: u64) -> bool {
    now >= built && now - built < 20 * 365 * 86_400
}

/// Read `Tue, 22 Dec 2026 08:45:45 GMT`, the only form servers may send.
pub fn parse(value: &str) -> Option<u64> {
    const MONTHS: &[u8] = b"JanFebMarAprMayJunJulAugSepOctNovDec";
    let b = value.as_bytes();
    let gaps = [(3, b','), (4, b' '), (7, b' '), (11, b' '), (16, b' '), (19, b':'), (22, b':'), (25, b' ')];
    if b.len() != 29 || !b.ends_with(b"GMT") || gaps.iter().any(|&(i, c)| b[i] != c) {
        return None;
    }
    let number = |from: usize, to: usize| {
        b[from..to].iter().try_fold(0, |n, d| d.is_ascii_digit().then(|| n * 10 + (d - b'0') as u64))
    };
    let month = MONTHS.chunks(3).position(|m| *m == b[8..11])? as u64 + 1;
    unix(number(12, 16)?, month, number(5, 7)?, number(17, 19)?, number(20, 22)?, number(23, 25)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(parse("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777)); // RFC 9110's example
        assert_eq!(parse("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse("Tue, 29 Feb 2028 23:59:59 GMT"), Some(1_835_481_599));
        for bad in [
            "", "Sunday, 06-Nov-94 08:49:37 GMT", "Sun Nov  6 08:49:37 1994", "Sun, 06 Nov 1994 08:49:37 UTC",
            "Mon, 29 Feb 2027 00:00:00 GMT", "Sun, 06 Nov 1994 24:00:00 GMT", "Sun, 06 nov 1994 08:49:37 GMT",
            "Sun, +6 Nov 1994 08:49:37 GMT", "Sun, 06 Nov 1969 08:49:37 GMT", "日, 06 Nov 1994 08:49:3 GMT",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
