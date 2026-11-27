//! Earned-persistence store tests: hash-keyed verdict rows,
//! replace-on-rekey, missing rows, per-file listing. Hermetic:
//! tempdirs, no network, no inference.

use super::scores::{open_scores, upsert_score, ScoreRecord, ScoreSource};
use super::scoring::ClosedVerdict;

fn record() -> ScoreRecord {
    ScoreRecord {
        doc_hash: "abc123".to_string(),
        file_path: "a.rs".to_string(),
        symbol_name: "alpha".to_string(),
        source: ScoreSource::Model,
        verdict: ClosedVerdict::Stale,
        confidence: Some(0.9),
        model: "chat".to_string(),
        spans_json: "[]".to_string(),
        note: "references missing symbol".to_string(),
        scored_at: 1_700_000_000,
    }
}

#[test]
fn open_creates_the_scores_db() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='model_scores'",
            [],
            |row| row.get(0),
        )
        .expect("table exists");
    assert_eq!(count, 1);
}

#[test]
fn upsert_then_get_round_trips() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    upsert_score(&conn, &record()).expect("upsert");
    let got = super::scores::get_score(&conn, "abc123", "a.rs", "alpha", ScoreSource::Model)
        .expect("get")
        .expect("row present");
    assert_eq!(got, record());
}

#[test]
fn upsert_replaces_same_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    upsert_score(&conn, &record()).expect("upsert");
    let mut second = record();
    second.verdict = ClosedVerdict::Ok;
    second.confidence = Some(0.4);
    upsert_score(&conn, &second).expect("upsert");
    let got = super::scores::get_score(&conn, "abc123", "a.rs", "alpha", ScoreSource::Model)
        .expect("get")
        .expect("row present");
    assert_eq!(got, second, "re-score wins; no duplicates");
}

#[test]
fn get_missing_returns_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    let got = super::scores::get_score(&conn, "nope", "a.rs", "alpha", ScoreSource::Model)
        .expect("get");
    assert!(got.is_none());
}

#[test]
fn scores_for_file_lists_in_symbol_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    let mut beta = record();
    beta.symbol_name = "beta".to_string();
    beta.doc_hash = "def456".to_string();
    upsert_score(&conn, &beta).expect("upsert");
    upsert_score(&conn, &record()).expect("upsert");
    let rows = super::scores::scores_for_file(&conn, "a.rs").expect("list");
    let names: Vec<&str> = rows.iter().map(|row| row.symbol_name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "beta"]);
}
