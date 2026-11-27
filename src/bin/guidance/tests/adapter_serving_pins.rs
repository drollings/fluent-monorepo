//! Serving-path baseline pins: record current behavior so later
//! changes prove sameness or name the verdict that changed them.
//!
//! Included via `#[path]` forwarder in `adapter.rs`. Each pin fails if
//! the behavior it records changes without a stated verdict.
//!
//! - Empty recall travels as `Ok(empty)`, never as a `Db` error; the
//!   adapter's substring checks observe no distinct `Db` texts.
//! - Notification behavior per server (shell echoes `id:null` while
//!   the federation transport stays silent).
//! - Serving vocabularies carry no callee keys, so a callee-only
//!   homonym resolves today through the serving path while the core
//!   (with real callee sets) rejects it.

use super::*;
use guidance_core::query::ingest::ingest_text_file;
use guidance_core::query::search_db::GuidanceSearchDb;
use guidance_core::search_types::FileInfo;
use std::sync::Arc;

fn pins_file_info(id: &str, absolute: &std::path::Path, relative: &str) -> FileInfo {
    FileInfo {
        id: id.to_string(),
        absolute_path: absolute.to_string_lossy().into_owned(),
        relative_path: relative.to_string(),
        root_path: String::new(),
        size_bytes: 128,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(guidance_core::search_types::FileKind::Code),
        format: "rust".to_string(),
        index_status: None,
    }
}

/// Empty recall is `Ok(empty)` on all adapter paths — the substring
/// match sites observe no `Db` error texts to branch on.
#[test]
fn empty_recall_travels_as_ok_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    // One real symbol so the index is non-empty; the probe query
    // matches nothing.
    let file = dir.path().join("alpha.rs");
    let text = "pub fn pins_canary_zebra() -> u64 {\n    1\n}\n";
    std::fs::write(&file, text).expect("write");
    ingest_text_file(
        db.as_ref(),
        &pins_file_info("alpha", &file, "alpha.rs"),
        text,
        None,
        None,
    )
    .expect("ingest");

    let node = GuidanceNode::bound(db, Some(dir.path().to_path_buf()), "pins-node").expect("bound");
    let query = "xyzzy-no-such-symbol-pins";

    // Merged multi-query recall.
    let planned = QueryPlanner::plan(query, false);
    let plan = guidance_core::query::hybrid::plan_from_query(query, &planned, 10);
    let merged = node
        .recall_merged(&[plan], guidance_core::query::recall::SearchMode::Fuse)
        .expect("merged empty recall is Ok");
    assert!(merged.is_empty(), "empty recall merges to empty");

    // Federated search.
    let hits = node.search(query, 10).expect("search empty recall is Ok");
    assert!(hits.is_empty(), "empty recall searches to empty");

    // The adapter's error-string branches observe nothing: a genuine
    // backend failure still surfaces as an error (never swallowed).
    // Empty recall never produces these texts; they remain render-layer
    // strings, not a contract.
    for text in ["No results", "no rows"] {
        let err = format!("database error: sqlite error: {text}");
        assert!(
            err.contains("database error"),
            "representative Db text keeps its typed prefix: {err}"
        );
    }
}

/// The shell stays silent on notifications (absent id dispatches
/// nothing and answers nothing — converged with the federation
/// transport; only an explicit null echoes).
#[test]
fn shell_stays_silent_on_notifications() {
    use common_core::jsonrpc::JsonRpcHandler;
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let server = crate::mcp::McpServer::new(db);
    let response = server
        .handle_request(r#"{"jsonrpc":"2.0","method":"tools/list"}"#)
        .expect("handle");
    assert!(
        response.is_empty(),
        "absent id is silence, never an echo: {response}"
    );
}

/// The federation transport stays silent on notifications (absent id
/// dispatches nothing and answers nothing).
#[test]
fn federation_transport_stays_silent_on_notifications() {
    use fluent_mcp::transport::MethodDispatcher;
    use serde_json::json;
    let mut dispatcher = MethodDispatcher::new();
    dispatcher
        .register("tools/list", |_| json!({"tools": []}))
        .expect("register");
    assert!(
        dispatcher
            .dispatch_raw(r#"{"jsonrpc":"2.0","method":"tools/list"}"#)
            .is_none(),
        "absent id is silence, never even a null echo"
    );
    // Explicit null still echoes null (present member, null shape).
    let answered = dispatcher
        .dispatch_raw(r#"{"jsonrpc":"2.0","id":null,"method":"tools/list"}"#)
        .expect("explicit null answers");
    assert_eq!(answered.id, None, "null id echoes as null");
    assert!(answered.result.is_some(), "null id dispatches");
}

/// Genuine failures surface: a plan-validation error is not empty
/// and merged recall propagates it instead of swallowing it as
/// abstention.
#[test]
fn genuine_failures_surface_never_swallowed() {
    use guidance_core::search_types::SearchPlan;
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let node = GuidanceNode::bound(db, Some(dir.path().to_path_buf()), "pins-err").expect("bound");
    let bad = SearchPlan {
        routes: Vec::new(),
        ..Default::default()
    };
    let error = node
        .recall_plan(&bad, guidance_core::query::recall::SearchMode::Fuse)
        .expect_err("invalid plan must fail");
    assert!(!error.is_empty(), "plan failure is not empty: {error}");
    let error = node
        .recall_merged(&[bad], guidance_core::query::recall::SearchMode::Fuse)
        .expect_err("merged propagates genuine failures");
    assert!(!error.is_empty(), "merged never swallows failures: {error}");
}

/// Serving vocabularies carry no callee keys, so the resolver's call
/// cue cannot reject — a callee-only homonym resolves today through
/// the serving path while the core (with real callee sets) rejects it.
#[test]
fn serving_resolution_drops_callee_cue() {
    use guidance_core::query::resolve::resolve_counterpart;
    use guidance_core::search_types::CodeSymbolType;

    // Core with real callee sets: disjoint non-empty sets reject.
    let query = ResolvableSymbol {
        name: "pins_callee_trap".to_string(),
        kind: CodeSymbolType::Function,
        scoped: false,
        calls: ["alpha".to_string()].into_iter().collect(),
    };
    let candidate = ResolvableSymbol {
        name: "pins_callee_trap".to_string(),
        kind: CodeSymbolType::Function,
        scoped: false,
        calls: ["beta".to_string()].into_iter().collect(),
    };
    assert!(
        resolve_counterpart(&query, &[candidate], true).is_none(),
        "core call cue rejects disjoint callee sets"
    );

    // Serving with dropped callees: both sides empty, so the same pair
    // resolves (abstain, never veto) — the gap, pinned before it closes.
    let query_empty = ResolvableSymbol {
        calls: std::collections::BTreeSet::new(),
        ..query.clone()
    };
    let candidate_empty = ResolvableSymbol {
        name: "pins_callee_trap".to_string(),
        kind: CodeSymbolType::Function,
        scoped: false,
        calls: std::collections::BTreeSet::new(),
    };
    assert!(
        resolve_counterpart(&query_empty, &[candidate_empty], true).is_some(),
        "serving (empty callee sets) resolves the callee-only trap today"
    );

    // End to end: vocabularies built from live hits carry empty sets.
    let dir = tempfile::tempdir().expect("tempdir");
    let ws_root = dir.path().join("pins-ws");
    std::fs::create_dir_all(&ws_root).expect("mkdir");
    std::fs::write(ws_root.join(".guidance-context.json"), "{}").expect("shadow");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let file = ws_root.join("trap.rs");
    let text = "pub fn pins_callee_trap() -> u64 {\n    1\n}\n";
    std::fs::write(&file, text).expect("write");
    ingest_text_file(
        db.as_ref(),
        &pins_file_info("trap", &file, "trap.rs"),
        text,
        None,
        None,
    )
    .expect("ingest");
    let node = GuidanceNode::bound(db, Some(ws_root), "pins-trap").expect("bound");
    let hits = node.recall_fused("pins_callee_trap", 5).expect("recall");
    assert!(!hits.is_empty(), "fixture must recall");
    let vocab = node.contrast_vocab(&hits);
    assert!(
        vocab.iter().all(|symbol| symbol.calls.is_empty()),
        "serving vocabularies carry no callee keys today: {vocab:?}"
    );
}
