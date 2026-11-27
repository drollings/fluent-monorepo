//! Abstention calibration: control goldens that must never fire,
//! answerable goldens that must never abstain, and the gate-emptied
//! case with its named reason. Abstention correctness is the
//! task-value axis; reported scores stay producer self-doubt.
//! Hermetic: tempdirs, no model.

use super::gate::{Surface, abstention_reason, apply_gate, no_match_reason, policy_for_surface};
use super::recall::{RecallHit, RecallOutput, Rung};

fn fixture(root: &std::path::Path) {
    std::fs::write(
        root.join("app.rs"),
        "fn keeper() {\n    wicket();\n}\nfn wicket() {}\nfn zebra_crossing() {}\n",
    )
    .expect("write");
}

fn index_db(root: &std::path::Path) -> rusqlite::Connection {
    let plugins = super::extract::plugins();
    let text = std::fs::read_to_string(root.join("app.rs")).expect("read");
    let table = super::extract::extract_file(&plugins, "app.rs", &text)
        .expect("extract")
        .expect("claimed");
    let db = root.join("index.db");
    super::index::build_index(&db, root, &[("app.rs".to_string(), table)], &[]).expect("build");
    super::index::open_readonly(&db).expect("open")
}

/// One abstention decision: recall, then the strict search gate.
/// Returns kept hits plus the abstention verdict (reason or not).
fn decide(
    conn: &rusqlite::Connection,
    query: &str,
) -> (Vec<RecallHit>, Option<String>, RecallOutput) {
    let staged = super::vectors::Memtable::default();
    let out = super::recall::recall(conn, &staged, query, None, 10).expect("recall");
    if out.hits.is_empty() {
        return (Vec::new(), Some(no_match_reason(&out.attempted)), out);
    }
    let terms = common_core::string::fts_match_tokens(query);
    let gate = policy_for_surface(terms.len(), Surface::Search);
    let (kept, report) = apply_gate(conn, out.hits.clone(), query, &gate).expect("gate");
    let reason = abstention_reason(&gate, &out.attempted, &report);
    (kept, reason, out)
}

#[test]
fn control_goldens_always_abstain_with_reasons() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    for query in ["asdf qwerty", "missing_symbol_xyz", "zzzqq", ""] {
        let (kept, reason, _) = decide(&conn, query);
        assert!(kept.is_empty(), "{query} must abstain");
        let reason = reason.expect("abstention names its reason");
        assert!(!reason.is_empty());
    }
}

#[test]
fn partial_evidence_below_floor_abstains_through_the_gate() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    // Phrase recall fires on the partial match, but one grounded
    // term cannot clear a two-term floor — diluted queries abstain
    // instead of serving thin matches.
    let (kept, reason, out) = decide(&conn, "keeper alpha beta gamma");
    assert!(kept.is_empty());
    assert_eq!(out.rung, Some(Rung::Phrase), "recalled, then refused");
    let reason = reason.expect("gate names its cause");
    assert!(
        reason.contains("term floor"),
        "reason names the floor: {reason}"
    );
    assert!(
        reason.contains("phrase"),
        "reason names attempted rungs: {reason}"
    );
}

#[test]
fn answerable_goldens_never_abstain() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    // "zebra" serves zebra_crossing: token-level grounding counts —
    // stem protection is disambiguation's job (exact symbols), not
    // the gate's (which would hide related identifiers).
    for query in ["keeper", "wicket", "keeper wicket", "zebra"] {
        let (kept, reason, out) = decide(&conn, query);
        assert!(!kept.is_empty(), "{query} has evidence and must serve");
        assert!(reason.is_none(), "{query} names no reason: {reason:?}");
        assert!(out.rung.is_some());
    }
}

#[test]
fn abstention_calibration_report() {
    // Task-value axis only: did the abstain decision match the labels?
    // Answerable = evidence exists in the fixture; controls = the set
    // above; the gate-dropped query abstains with a named cause.
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let answerable = ["keeper", "wicket", "keeper wicket", "zebra"];
    let controls = ["asdf qwerty", "missing_symbol_xyz", "zzzqq", ""];
    let gate_dropped = ["keeper alpha beta gamma"];
    let mut abstained_when_should = 0;
    for query in controls {
        let (kept, reason, _) = decide(&conn, query);
        if kept.is_empty() && reason.is_some() {
            abstained_when_should += 1;
        }
    }
    let mut served_when_should = 0;
    for query in answerable {
        let (kept, reason, _) = decide(&conn, query);
        if !kept.is_empty() && reason.is_none() {
            served_when_should += 1;
        }
    }
    let recall = abstained_when_should as f64 / controls.len() as f64;
    let precision = served_when_should as f64 / answerable.len() as f64;
    eprintln!("abstain recall={recall:.3} serve-precision={precision:.3}");
    assert_eq!(abstained_when_should, controls.len(), "controls 100%");
    assert_eq!(served_when_should, answerable.len(), "answerable 100%");
    for query in gate_dropped {
        let (kept, reason, out) = decide(&conn, query);
        assert!(kept.is_empty(), "{query} abstains below the floor");
        assert_eq!(out.rung, Some(super::recall::Rung::Phrase));
        assert!(reason.unwrap_or_default().contains("term floor"));
    }
}

#[test]
fn fail_open_surfaces_keep_instead_of_abstaining() {
    use super::gate::RecallGate;
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let staged = super::vectors::Memtable::default();
    let out = super::recall::recall(&conn, &staged, "zebra", None, 10).expect("recall");
    assert!(!out.hits.is_empty(), "recall finds the prefix row");
    let gate = RecallGate {
        min_matched_terms: 5,
        vector_margin: 1.0,
        fail_open: true,
        require_subject_naming: false,
    };
    let (kept, report) = apply_gate(&conn, out.hits, "zebra", &gate).expect("gate");
    assert!(!kept.is_empty());
    assert_eq!(report.dropped, 0);
    assert!(abstention_reason(&gate, &out.attempted, &report).is_none());
}
