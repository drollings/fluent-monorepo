//! Earned-persistence store tests: hash-keyed verdict rows,
//! replace-on-rekey, missing rows, per-file listing. Hermetic:
//! tempdirs, no network, no inference.

use super::scores::{ScoreRecord, ScoreSource, get_score, open_scores, upsert_score};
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
        prompt_shape: 1,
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
    let got = get_score(
        &conn,
        "abc123",
        "a.rs",
        "alpha",
        ScoreSource::Model,
        "chat",
        1,
    )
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
    let got = get_score(
        &conn,
        "abc123",
        "a.rs",
        "alpha",
        ScoreSource::Model,
        "chat",
        1,
    )
    .expect("get")
    .expect("row present");
    assert_eq!(got, second, "re-score wins; no duplicates");
}

#[test]
fn get_missing_returns_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    let got = get_score(
        &conn,
        "nope",
        "a.rs",
        "alpha",
        ScoreSource::Model,
        "chat",
        1,
    )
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

#[test]
fn cross_model_rows_coexist_and_partition() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    let mut other = record();
    other.model = "decision".to_string();
    other.verdict = ClosedVerdict::Ok;
    upsert_score(&conn, &record()).expect("upsert chat");
    upsert_score(&conn, &other).expect("upsert decision");
    let chat = get_score(
        &conn,
        "abc123",
        "a.rs",
        "alpha",
        ScoreSource::Model,
        "chat",
        1,
    )
    .expect("get")
    .expect("chat row");
    let judged = get_score(
        &conn,
        "abc123",
        "a.rs",
        "alpha",
        ScoreSource::Model,
        "decision",
        1,
    )
    .expect("get")
    .expect("decision row");
    assert_eq!(chat.verdict, ClosedVerdict::Stale);
    assert_eq!(judged.verdict, ClosedVerdict::Ok);
    assert_ne!(chat.model, judged.model, "cross-model rows never mix");
}

#[test]
fn model_bump_busts_the_cache() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    upsert_score(&conn, &record()).expect("upsert");
    assert!(
        get_score(
            &conn,
            "abc123",
            "a.rs",
            "alpha",
            ScoreSource::Model,
            "decision",
            1
        )
        .expect("get")
        .is_none(),
        "a model bump never serves a foreign row"
    );
}

#[test]
fn shape_bump_busts_the_cache() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    upsert_score(&conn, &record()).expect("upsert");
    assert!(
        get_score(
            &conn,
            "abc123",
            "a.rs",
            "alpha",
            ScoreSource::Model,
            "chat",
            2
        )
        .expect("get")
        .is_none(),
        "a prompt-shape bump never serves a stale shape"
    );
    let mut reshaped = record();
    reshaped.prompt_shape = 2;
    upsert_score(&conn, &reshaped).expect("upsert reshaped");
    assert!(
        get_score(
            &conn,
            "abc123",
            "a.rs",
            "alpha",
            ScoreSource::Model,
            "chat",
            2
        )
        .expect("get")
        .is_some(),
        "the new shape lands beside the old one"
    );
}

#[test]
fn doc_edit_busts_the_cache() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    upsert_score(&conn, &record()).expect("upsert");
    assert!(
        get_score(
            &conn,
            "zzz999",
            "a.rs",
            "alpha",
            ScoreSource::Model,
            "chat",
            1
        )
        .expect("get")
        .is_none(),
        "an edited doc never serves the old verdict"
    );
}

#[test]
fn old_schema_migrates_with_data_intact() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join(super::scores::SCORES_FILE);
    let conn = rusqlite::Connection::open(&db).expect("open");
    conn.execute_batch(
        "CREATE TABLE model_scores(
           doc_hash TEXT NOT NULL, file_path TEXT NOT NULL, symbol_name TEXT NOT NULL,
           source TEXT NOT NULL, verdict TEXT NOT NULL, confidence REAL,
           model TEXT NOT NULL DEFAULT '', spans_json TEXT NOT NULL DEFAULT '[]',
           note TEXT NOT NULL DEFAULT '', scored_at INTEGER NOT NULL,
           PRIMARY KEY (doc_hash, file_path, symbol_name, source))",
    )
    .expect("old schema");
    conn.execute(
        "INSERT INTO model_scores VALUES ('abc123','a.rs','alpha','model','stale',0.9,'chat','[]','note',1)",
        [],
    )
    .expect("old row");
    drop(conn);
    let conn = open_scores(dir.path()).expect("migrate");
    let got = get_score(
        &conn,
        "abc123",
        "a.rs",
        "alpha",
        ScoreSource::Model,
        "chat",
        1,
    )
    .expect("get")
    .expect("migrated row serves under shape 1");
    assert_eq!(got.verdict, ClosedVerdict::Stale);
    assert_eq!(got.prompt_shape, 1, "pre-shape rows read as shape 1");
    assert!(
        get_score(
            &conn,
            "abc123",
            "a.rs",
            "alpha",
            ScoreSource::Model,
            "chat",
            2
        )
        .expect("get")
        .is_none(),
        "migration does not grant the new shape"
    );
    let mut other = record();
    other.model = "decision".to_string();
    upsert_score(&conn, &other).expect("upsert after migrate");
    assert_eq!(
        get_score(
            &conn,
            "abc123",
            "a.rs",
            "alpha",
            ScoreSource::Model,
            "decision",
            1
        )
        .expect("get")
        .expect("partitioned row")
        .model,
        "decision"
    );
}

#[test]
fn latest_shape_wins_per_model_and_unfiltered() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_scores(dir.path()).expect("open");
    let mut old = record();
    old.model = "decision".to_string();
    old.prompt_shape = 1;
    old.verdict = ClosedVerdict::Ok;
    upsert_score(&conn, &old).expect("upsert old");
    let mut new = record();
    new.model = "decision".to_string();
    new.prompt_shape = 2;
    new.verdict = ClosedVerdict::Stale;
    upsert_score(&conn, &new).expect("upsert new");
    let got = super::scores::get_score_latest_shape(
        &conn,
        "abc123",
        "a.rs",
        "alpha",
        ScoreSource::Model,
        Some("decision"),
    )
    .expect("get")
    .expect("latest shape serves");
    assert_eq!(got.prompt_shape, 2);
    assert_eq!(got.verdict, ClosedVerdict::Stale);
    let unfiltered = super::scores::get_score_latest_shape(
        &conn,
        "abc123",
        "a.rs",
        "alpha",
        ScoreSource::Model,
        None,
    )
    .expect("get")
    .expect("unfiltered serves");
    assert_eq!(unfiltered.prompt_shape, 2);
    assert!(
        super::scores::get_score_latest_shape(
            &conn,
            "abc123",
            "a.rs",
            "alpha",
            ScoreSource::Model,
            Some("ghost"),
        )
        .expect("get")
        .is_none()
    );
}
