//! Miss-log tests: append/read round-trip, corrupt-line tolerance,
//! query truncation, and the amortized cap. Included via `#[path]`
//! forwarder, per repo convention. Hermetic: tempdir only.

use super::*;

#[test]
fn record_and_read_round_trip() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(
        read_misses(dir.path()).is_empty(),
        "missing log reads empty"
    );
    record_miss(dir.path(), "where does retry live", "Ownership");
    record_miss(dir.path(), "how does sync work", "HowTo");
    let rows = read_misses(dir.path());
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].query, "where does retry live");
    assert_eq!(rows[0].intent, "Ownership");
    assert!(rows[0].at_ms > 0);
}

#[test]
fn corrupt_lines_are_skipped_not_fatal() {
    let dir = tempfile::tempdir().expect("tempdir");
    record_miss(dir.path(), "real query", "GeneralSearch");
    std::fs::write(
        misses_path(dir.path()),
        "not json at all\n".to_string()
            + &std::fs::read_to_string(misses_path(dir.path())).expect("read"),
    )
    .expect("prepend garbage");
    let rows = read_misses(dir.path());
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].query, "real query");
}

#[test]
fn long_queries_truncate_to_the_bound() {
    let dir = tempfile::tempdir().expect("tempdir");
    record_miss(dir.path(), &"q".repeat(2000), "GeneralSearch");
    let rows = read_misses(dir.path());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].query.chars().count(), MAX_QUERY_CHARS);
}

#[test]
fn log_stays_capped_under_load() {
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..(MISS_CAP + 150) {
        record_miss(dir.path(), &format!("query {i}"), "GeneralSearch");
    }
    let rows = read_misses(dir.path());
    assert!(rows.len() <= MISS_CAP + 100, "{}", rows.len());
    assert_eq!(
        rows.last().expect("last").query,
        format!("query {}", MISS_CAP + 149)
    );
}

#[test]
fn candidates_dedupe_and_exclude_eval() {
    // The eval feed lists distinct misses minus held-out eval
    // questions: the loop cannot feed on itself. Nothing is written.
    let dir = tempfile::tempdir().expect("tempdir");
    record_miss(dir.path(), "how does sync decide", "HowTo");
    record_miss(dir.path(), "how does sync decide", "HowTo");
    record_miss(
        dir.path(),
        "where is the eval goldens file",
        "GeneralSearch",
    );
    let candidates =
        super::miss_candidates(dir.path(), &["where is the eval goldens file".to_string()]);
    assert_eq!(candidates, vec!["how does sync decide".to_string()]);
    let all = super::miss_candidates(dir.path(), &[]);
    assert_eq!(all.len(), 2, "{all:?}");
}
