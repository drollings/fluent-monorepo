//! Time utilities: epoch-second helpers.

use std::time::{SystemTime, UNIX_EPOCH};

/// Current system time as seconds since the Unix epoch.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Wall clock now, in nanoseconds since the UNIX epoch.
///
/// Canonical home of the former `common_core::io::now_ns`; the old
/// path stays as a deprecated re-export while callers migrate.
#[must_use]
pub fn now_ns() -> u64 {
    crate::io::system_time_ns(SystemTime::now())
}

/// Days since the Unix epoch to a civil date (Hinnant's algorithm).
#[must_use]
pub fn days_to_civil(days: u64) -> (i64, u32, u32) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

/// Today in UTC as `YYYY-MM-DD` for audit stamps.
#[must_use]
pub fn today_utc() -> String {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() / 86_400);
    let (year, month, day) = days_to_civil(days);
    format!("{year:04}-{month:02}-{day:02}")
}
