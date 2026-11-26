//! UTC calendar helpers: epoch-day conversion and today stamping.
//! Hermetic: pure arithmetic plus a format check (never asserts the
//! actual clock).

use common_core::time::{days_to_civil, today_utc};

#[test]
fn epoch_is_1970_01_01() {
    assert_eq!(days_to_civil(0), (1970, 1, 1));
}

#[test]
fn known_dates_round_trip() {
    assert_eq!(days_to_civil(18628), (2021, 1, 1));
    assert_eq!(days_to_civil(19723), (2024, 1, 1));
}

#[test]
fn today_utc_is_yyyy_mm_dd() {
    let today = today_utc();
    assert_eq!(today.len(), 10);
    assert_eq!(&today[4..5], "-");
    assert_eq!(&today[7..8], "-");
    assert!(today[..4].parse::<i64>().is_ok());
    assert!(today[5..7].parse::<u32>().is_ok());
    assert!(today[8..10].parse::<u32>().is_ok());
}
