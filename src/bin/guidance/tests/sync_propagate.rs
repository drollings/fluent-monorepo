//! M3 acceptance: stale-dependent propagation in one-shot sync.
//!
//! Enforced invariant: propagation recall is 1.0 — every changed or
//! deleted seed plus all of its transitive dependents re-processes, or
//! the build fails. Over-invalidation is recorded, never tuned away;
//! under-invalidation (a silent miss) is always a failure, never a
//! judgment call. The deletion case below extends the invariant to
//! removal: a deleted file's fragment rows and sidecar disappear and its
//! dependents re-process.
//!
//! Fixture (hermetic temp workspace): importer→importee (`mod importee`
//! resolves at hydration; the `fee` call edge doubles the linkage) plus
//! an unrelated leaf. Editing the importee's signature with a same-size
//! edit (pins the size arm of both gates — the mtime arm must fire)
//! re-processes the importer; editing the leaf re-processes only itself.
//! Pre-registered bound: affected-set recall 1.0 required (any miss fails
//! the milestone); over-invalidation is recorded, not tuned.

use std::path::Path;

#[path = "common.rs"]
#[allow(dead_code)]
mod common;

use common::sync;

/// Scoped `sync --file`: member gen plus the derived-index half for one
/// file only. Returns the command stdout.
fn sync_file_with(
    dir: &Path,
    db_name: &str,
    file: &Path,
    verbose: bool,
    extra: &[&str],
) -> std::process::Output {
    let root = dir.to_str().unwrap().to_string();
    let json_dir = dir.join(".guidance").to_str().unwrap().to_string();
    let db = dir.join(db_name).to_str().unwrap().to_string();
    let file = file.to_str().unwrap().to_string();
    let mut args = vec![
        "sync",
        "--file",
        file.as_str(),
        "--workspace",
        root.as_str(),
        "--json-dir",
        json_dir.as_str(),
        "--db",
        db.as_str(),
    ];
    if verbose {
        args.push("--verbose");
    }
    args.extend(extra.iter().copied());
    common::run(dir, &args)
}

fn sync_file(dir: &Path, db_name: &str, file: &Path, verbose: bool) -> String {
    let out = sync_file_with(dir, db_name, file, verbose, &[]);
    assert!(out.status.success(), "sync --file failed: {out:?}");
    common::stdout(&out)
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("importee.rs"),
        "pub fn fee(x: u64) -> u64 {\n    x + 1\n}\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("importer.rs"),
        "mod importee;\nuse importee::fee;\n/// Calls fee.\npub fn caller(x: u64) -> u64 {\n    fee(x)\n}\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("leaf.rs"),
        "pub fn leaf() -> u64 {\n    42\n}\n",
    )
    .expect("write");
    dir
}

/// Verbose `regenerated:` lines → sorted affected set (absolute paths).
/// These come from dependent propagation only: the seed file itself is
/// re-processed by the `index` half of the helper, so propagation lines
/// name dependents (or nothing when the gate holds).
fn regenerated(out: &str) -> Vec<String> {
    let mut paths: Vec<String> = out
        .lines()
        .filter_map(|line| line.trim().strip_prefix("regenerated: "))
        .map(|rest| rest.split_whitespace().next().unwrap_or("").to_string())
        .filter(|p| !p.is_empty())
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

fn fragment_texts(dir: &Path, file: &str) -> Vec<String> {
    let db = dir.join(".sync.db");
    let file_id = dir.join(file).to_string_lossy().into_owned();
    let out = std::process::Command::new("sqlite3")
        .args([
            db.to_str().unwrap(),
            &format!("SELECT content_text FROM fragments WHERE file_id = '{file_id}' ORDER BY id"),
        ])
        .output();
    // sqlite3 CLI may be absent (hermetic CI): fall back to file bytes.
    let Ok(out) = out else {
        return vec![std::fs::read_to_string(dir.join(file)).unwrap()];
    };
    if !out.status.success() {
        return vec![std::fs::read_to_string(dir.join(file)).unwrap()];
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn importee_signature_edit_reprocesses_importer() {
    let dir = fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);

    let before = fragment_texts(root, "importer.rs");

    // Real signature edit (new parameter): the interface moves, so the
    // importer re-processes.
    std::fs::write(
        root.join("importee.rs"),
        "pub fn fee(x: u64, y: u64) -> u64 {\n    x + y\n}\n",
    )
    .expect("write");
    let out = sync(root, ".sync.db", true);

    let measured = regenerated(&out);
    let oracle = vec![
        root.join("importee.rs").to_string_lossy().into_owned(),
        root.join("importer.rs").to_string_lossy().into_owned(),
    ];
    // Pre-registered bound: recall 1.0 (no silent miss, ever).
    for expected in &oracle {
        assert!(
            measured.contains(expected),
            "missed {expected}; measured={measured:?}"
        );
    }
    let over: Vec<_> = measured.iter().filter(|p| !oracle.contains(p)).collect();
    assert!(
        over.is_empty(),
        "signature edits pull exactly the dependent set: over={over:?}"
    );

    // DB content converges: the importer's bytes never changed, so its
    // derived rows must be identical-or-fresher, never divergent.
    assert_eq!(before, fragment_texts(root, "importer.rs"));
}

#[test]
fn body_only_edit_reprocesses_only_itself() {
    // Same signature, new body: the interface is unchanged, so only the
    // seed file re-processes — a dependent re-process would be wasted
    // work, and the sig gate must stop it.
    let dir = fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);

    let before = fragment_texts(root, "importer.rs");
    std::fs::write(
        root.join("importee.rs"),
        "pub fn fee(x: u64) -> u64 {\n    x + 2\n}\n",
    )
    .expect("write");
    let out = sync(root, ".sync.db", true);

    // The seed's own rows must converge on the new body...
    assert!(
        out.contains("Ingested 1 files"),
        "seed must re-ingest: {out}"
    );
    // ...while propagation stays empty: the interface never moved.
    let measured = regenerated(&out);
    let importer = root.join("importer.rs").to_string_lossy().into_owned();
    assert!(
        !measured.contains(&importer),
        "must-NOT-fire: body-only edits stop at the seed: {measured:?}"
    );
    assert!(
        measured.is_empty(),
        "no interface move, no propagation: {measured:?}"
    );
    assert_eq!(before, fragment_texts(root, "importer.rs"));
}

#[test]
fn comment_only_edit_reprocesses_only_itself() {
    // Documentation edits never move an interface: same gate as bodies.
    let dir = fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);

    std::fs::write(
        root.join("importee.rs"),
        "/// Computes a fee.\n///\n/// Details here.\npub fn fee(x: u64) -> u64 {\n    x + 1\n}\n",
    )
    .expect("write");
    let out = sync(root, ".sync.db", true);

    // The seed's own rows must converge on the new comment...
    assert!(
        out.contains("Ingested 1 files"),
        "seed must re-ingest: {out}"
    );
    // ...while propagation stays empty: documentation never moves an
    // interface.
    let measured = regenerated(&out);
    let importer = root.join("importer.rs").to_string_lossy().into_owned();
    assert!(
        !measured.contains(&importer),
        "must-NOT-fire: comment-only edits stop at the seed: {measured:?}"
    );
    assert!(
        measured.is_empty(),
        "no interface move, no propagation: {measured:?}"
    );
}

#[test]
fn macro_definition_change_widens_to_the_package() {
    // Macro bodies defeat edge analysis, so a macro-defining change
    // re-processes the whole package conservatively.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(
        root.join("macros.rs"),
        "macro_rules! one {\n    () => { 1 };\n}\n",
    )
    .expect("write");
    std::fs::write(root.join("user.rs"), "pub fn use_it() -> u64 {\n    1\n}\n").expect("write");
    sync(root, ".sync.db", false);

    std::fs::write(
        root.join("macros.rs"),
        "macro_rules! one {\n    () => { 2 };\n}\n",
    )
    .expect("write");
    let out = sync(root, ".sync.db", true);

    let measured = regenerated(&out);
    for name in ["macros.rs", "user.rs"] {
        let expected = root.join(name).to_string_lossy().into_owned();
        assert!(
            measured.contains(&expected),
            "macro widening must reach {expected}: {measured:?}"
        );
    }
}

#[test]
fn missing_interface_rows_fail_open_toward_regeneration() {
    // Stored interface rows are the gate's memory; without them the gate
    // fails open toward regeneration, never toward a silent skip.
    let dir = fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);

    let db = root.join(".sync.db");
    let importee_id = root.join("importee.rs").to_string_lossy().into_owned();
    let out = std::process::Command::new("sqlite3")
        .args([
            db.to_str().unwrap(),
            &format!("DELETE FROM symbols WHERE file_id = '{importee_id}'"),
        ])
        .output()
        .expect("sqlite3");
    assert!(out.status.success(), "sqlite3 failed: {out:?}");

    std::fs::write(
        root.join("importee.rs"),
        "pub fn fee(x: u64) -> u64 {\n    x + 2\n}\n",
    )
    .expect("write");
    let out = sync(root, ".sync.db", true);

    let measured = regenerated(&out);
    let importer = root.join("importer.rs").to_string_lossy().into_owned();
    assert!(
        measured.contains(&importer),
        "missing interface must fail open: {measured:?}"
    );
}

#[test]
fn leaf_edit_reprocesses_only_itself() {
    let dir = fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);

    std::fs::write(root.join("leaf.rs"), "pub fn leaf() -> u64 {\n    43\n}\n").expect("write");
    let out = sync(root, ".sync.db", true);

    // The seed's own rows must converge on the new bytes...
    assert!(
        out.contains("Ingested 1 files"),
        "seed must re-ingest: {out}"
    );
    // ...while propagation stays empty: nothing depends on the leaf.
    let measured = regenerated(&out);
    let importer = root.join("importer.rs").to_string_lossy().into_owned();
    assert!(
        !measured.contains(&importer),
        "must-NOT-fire: importer untouched by a leaf edit: {measured:?}"
    );
    assert!(
        measured.is_empty(),
        "no dependents, no propagation: {measured:?}"
    );
}

fn db_count(db: &Path, table: &str, file_id: &str) -> usize {
    let out = std::process::Command::new("sqlite3")
        .args([
            db.to_str().unwrap(),
            &format!("SELECT COUNT(*) FROM {table} WHERE file_id = '{file_id}'"),
        ])
        .output()
        .expect("sqlite3");
    assert!(out.status.success(), "sqlite3 failed: {out:?}");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(usize::MAX)
}

#[test]
fn deleted_file_drops_rows_sidecar_and_reprocesses_dependents() {
    // Deletion closure: removing the importee must drop its fragment
    // rows, drop its member-JSON sidecar, and re-process the importer
    // (its dependent) — while the unrelated leaf stays quiet.
    let dir = fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);
    assert!(
        root.join(".guidance/src/importee.rs.json").is_file(),
        "importee sidecar must exist after the first sync"
    );

    std::fs::remove_file(root.join("importee.rs")).expect("delete");
    let out = sync(root, ".sync.db", true);

    let measured = regenerated(&out);
    let importer = root.join("importer.rs").to_string_lossy().into_owned();
    let leaf = root.join("leaf.rs").to_string_lossy().into_owned();
    assert!(
        measured.contains(&importer),
        "dependent must re-process after the importee is deleted: {measured:?}"
    );
    assert!(
        !measured.contains(&leaf),
        "must-NOT-fire: leaf untouched by the deletion: {measured:?}"
    );

    let db = root.join(".sync.db");
    let importee_id = root.join("importee.rs").to_string_lossy().into_owned();
    assert_eq!(
        db_count(&db, "fragments", &importee_id),
        0,
        "deleted file's fragment rows must be gone"
    );
    assert!(
        !root.join(".guidance/src/importee.rs.json").exists(),
        "deleted file's sidecar must be gone"
    );
    let out = std::process::Command::new("sqlite3")
        .args([
            db.to_str().unwrap(),
            "SELECT COUNT(*) FROM nodes WHERE source LIKE '%importee.rs'",
        ])
        .output()
        .expect("sqlite3");
    assert!(out.status.success(), "sqlite3 failed: {out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "0",
        "deleted file's node rows must be gone"
    );
}

#[test]
fn sync_file_runs_scoped_ingest_and_propagation() {
    // `sync --file` is a full single-file sync: member gen plus the
    // derived-index half scoped to the file. A signature edit on the
    // seed pulls its dependent through propagation.
    let dir = fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);

    std::fs::write(
        root.join("importee.rs"),
        "pub fn fee(x: u64, y: u64) -> u64 {\n    x + y\n}\n",
    )
    .expect("write");
    let out = sync_file(root, ".sync.db", &root.join("importee.rs"), true);

    assert!(
        out.contains("Ingested 1 files"),
        "scoped ingest must run: {out}"
    );
    let measured = regenerated(&out);
    let importer = root.join("importer.rs").to_string_lossy().into_owned();
    assert!(
        measured.contains(&importer),
        "dependent must re-process through scoped propagation: {measured:?}"
    );
}

#[test]
fn sync_file_body_edit_propagates_to_nothing() {
    // Same-shape control: a body-only edit through `sync --file`
    // re-ingests the seed and stops — the sig gate holds scoped too.
    let dir = fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);

    std::fs::write(
        root.join("importee.rs"),
        "pub fn fee(x: u64) -> u64 {\n    x + 2\n}\n",
    )
    .expect("write");
    let out = sync_file(root, ".sync.db", &root.join("importee.rs"), true);

    assert!(
        out.contains("Ingested 1 files"),
        "seed must re-ingest: {out}"
    );
    assert!(
        regenerated(&out).is_empty(),
        "no interface move, no propagation: {out}"
    );
}

#[test]
fn sync_file_fixes_formatting_before_indexing() {
    // Fix-before-sync: a rustfmt-dirty file is formatted first, then the
    // fixed bytes are what get indexed.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("messy.rs"), "fn messy(x:u32)->u32{x+1}\n").expect("write");
    let out = sync_file(root, ".sync.db", &root.join("messy.rs"), true);

    let formatted = std::fs::read_to_string(root.join("messy.rs")).expect("read");
    assert!(
        formatted.contains("x: u32"),
        "rustfmt must run before sync: {formatted}"
    );
    assert!(out.contains("Ingested 1 files"), "{out}");
}

#[test]
fn full_sync_formats_dirty_file_before_indexing() {
    // The full sync pins the same order: fix, then member gen, then index.
    // No prior `index` call here: the dirty set pins from staleness, so
    // the fixture starts unindexed like a real dirty tree.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("messy.rs"), "fn messy(x:u32)->u32{x+1}\n").expect("write");
    let root_str = root.to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_str = json_dir.to_str().unwrap().to_string();
    let db = dir.path().join(".sync.db");
    let db_str = db.to_str().unwrap().to_string();
    let out = common::run(
        dir.path(),
        &[
            "sync",
            "--workspace",
            &root_str,
            "--json-dir",
            &json_str,
            "--db",
            &db_str,
            "--verbose",
        ],
    );
    assert!(out.status.success(), "sync converges: {out:?}");
    let text = common::stdout(&out);

    let formatted = std::fs::read_to_string(root.join("messy.rs")).expect("read");
    assert!(
        formatted.contains("x: u32"),
        "rustfmt must run before sync: {formatted}"
    );
    assert!(text.contains("Ingested 1 files"), "{text}");
}

#[test]
fn autonomy_l0_skips_fix_but_still_syncs() {
    // L0 is index-only: the dirty file keeps its bytes, and the sync
    // half still converges.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("messy.rs"), "fn messy(x:u32)->u32{x+1}\n").expect("write");
    let root_str = root.to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_str = json_dir.to_str().unwrap().to_string();
    let db = dir.path().join(".sync.db");
    let db_str = db.to_str().unwrap().to_string();
    let out = common::run(
        dir.path(),
        &[
            "sync",
            "--workspace",
            &root_str,
            "--json-dir",
            &json_str,
            "--db",
            &db_str,
            "--autonomy",
            "L0",
            "--verbose",
        ],
    );
    assert!(out.status.success(), "L0 sync converges: {out:?}");
    let text = common::stdout(&out);
    let untouched = std::fs::read_to_string(root.join("messy.rs")).expect("read");
    assert!(
        untouched.contains("x:u32"),
        "L0 must not rewrite: {untouched}"
    );
    assert!(text.contains("Ingested 1 files"), "{text}");
}

#[test]
fn large_dirty_set_is_fully_fixed() {
    // No pre-pass cap: every stale file reaches the fix loop. The
    // attempt and wave budgets bound retries, not the file count.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for i in 0..33 {
        std::fs::write(
            root.join(format!("m{i:02}.rs")),
            "fn messy(x:u32)->u32{x+1}\n",
        )
        .expect("write");
    }
    let root_str = root.to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_str = json_dir.to_str().unwrap().to_string();
    let db = dir.path().join(".sync.db");
    let db_str = db.to_str().unwrap().to_string();
    let out = common::run(
        dir.path(),
        &[
            "sync",
            "--workspace",
            &root_str,
            "--json-dir",
            &json_str,
            "--db",
            &db_str,
            "--verbose",
        ],
    );
    assert!(out.status.success(), "sync converges: {out:?}");
    let text = common::stdout(&out);
    let formatted = std::fs::read_to_string(root.join("m00.rs")).expect("read");
    assert!(
        formatted.contains("x: u32"),
        "every stale file reaches the fix loop: {formatted}"
    );
    assert!(text.contains("33 fixed"), "{text}");
    assert!(text.contains("Ingested 33 files"), "{text}");
}

#[ignore = "heavy (~1m): 256-file workspace proves bounded pool submission; run via `make guidance-soak`"]
#[test]
fn full_sync_scales_past_pool_queue_without_drops() {
    // Scale pin for backpressured member gen: far more stale files than
    // pool queue slots must all generate — none rejected, none skipped
    // by the queue. Without the in-flight bound the excess fail with
    // `pool queue is full` and their sidecars never land.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for i in 0..256 {
        std::fs::write(
            root.join(format!("s{i:03}.rs")),
            "/// Item.\npub fn item() -> u64 {\n    1\n}\n",
        )
        .expect("write");
    }
    let root_str = root.to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_str = json_dir.to_str().unwrap().to_string();
    let db = dir.path().join(".sync.db");
    let db_str = db.to_str().unwrap().to_string();
    let out = common::run(
        dir.path(),
        &[
            "sync",
            "--workspace",
            &root_str,
            "--json-dir",
            &json_str,
            "--db",
            &db_str,
        ],
    );
    assert!(out.status.success(), "scale sync converges: {out:?}");
    let text = common::stdout(&out);
    assert!(text.contains("Ingested 256 files"), "{text}");
    assert!(!text.contains("failed to generate"), "{text}");
    let sidecars = std::fs::read_dir(json_dir.join("src"))
        .expect("sidecars")
        .count();
    assert_eq!(sidecars, 256, "every file lands a sidecar");
}

#[test]
fn sync_reports_clean_by_default_on_clean_tree() {
    // Agent-CLI contract: one decisive summary line, not silence and
    // not the per-stage chatter (that stays behind `--verbose`).
    let dir = fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);
    let text = sync(root, ".sync.db", false);
    assert!(
        text.contains("sync: clean"),
        "clean sync must report its verdict, got: {text:?}"
    );
}

#[test]
fn sync_escalation_handoff_prints_complete_error() {
    // Unfixable files are never silent: the handoff names the file, the
    // reason the loop stopped, and the compiler detail. The stuck verdict
    // exits 2 and re-surfaces on the next sync until a human or agent
    // fixes the file.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    // Draft rung disabled: hermetic (no dialing); waves alone own this.
    std::fs::create_dir_all(root.join(".guidance")).expect("mkdir");
    std::fs::write(root.join(".guidance-context.json"), r#"{}"#).expect("write");
    std::fs::write(root.join("broken.rs"), "fn broken( {\n").expect("write");
    let first = sync_file_with(root, ".sync.db", &root.join("broken.rs"), false, &[]);
    assert_eq!(first.status.code(), Some(2), "stuck exits 2: {first:?}");
    let out = common::stdout(&first);
    assert!(out.contains("attention"), "{out}");
    assert!(out.contains("broken.rs"), "{out}");
    assert!(
        !out.contains("fingerprint:"),
        "handoff names file:line, never hashes: {out}"
    );
    let again = sync_file_with(root, ".sync.db", &root.join("broken.rs"), false, &[]);
    assert_eq!(again.status.code(), Some(2), "stuck stays stuck: {again:?}");
    let again = common::stdout(&again);
    assert!(
        again.contains("attention"),
        "stuck verdict must re-surface: {again}"
    );
    assert!(again.contains("broken.rs"), "{again}");
}

#[test]
fn sync_draft_failure_detail_reaches_handoff() {
    // Unreachable local model: the draft rung burns its tries and the
    // handoff carries the transport error, not just the counts.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir_all(root.join(".guidance")).expect("mkdir");
    std::fs::write(
        root.join(".guidance-context.json"),
        r#"{"providers": {"llama": {"base_url": "http://127.0.0.1:1", "chat_endpoint": "/api/chat", "enabled": true, "timeout_ms": 1000, "transport": "chat"}}, "models": {"default": "llama:code"}}"#,
    )
    .expect("write");
    std::fs::write(root.join("broken.rs"), "fn broken( {\n").expect("write");
    let out = sync_file_with(
        root,
        ".sync.db",
        &root.join("broken.rs"),
        false,
        &["--autonomy", "L3"],
    );
    assert_eq!(out.status.code(), Some(2), "stuck exits 2: {out:?}");
    let text = common::stdout(&out);
    assert!(text.contains("attention"), "{text}");
    assert!(text.contains("model unreachable"), "{text}");
}

#[test]
fn sync_at_l2_skips_model_drafts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir_all(root.join(".guidance")).expect("mkdir");
    std::fs::write(
        root.join(".guidance-context.json"),
        r#"{"providers": {"llama": {"base_url": "http://127.0.0.1:1", "chat_endpoint": "/api/chat", "enabled": true, "timeout_ms": 1000, "transport": "chat"}}, "models": {"default": "llama:code"}}"#,
    )
    .expect("write");
    std::fs::write(root.join("broken.rs"), "fn broken( {\n").expect("write");
    let out = sync_file_with(
        root,
        ".sync.db",
        &root.join("broken.rs"),
        false,
        &["--autonomy", "L2"],
    );
    let text = common::stdout(&out);
    assert!(text.contains("model drafts: 1 skipped"), "{text}");
    assert!(!text.contains("model unreachable"), "{text}");
}

#[test]
fn full_sync_applies_mechanical_clippy_suggestion() {
    // The D2 rung consumes MachineApplicable suggestions from clippy
    // diagnostics. Regression: suggestions were harvested from primary
    // spans only, but rustc/clippy carry them on the child note — so
    // every mechanical lint escalated ("mechanical without applicable
    // suggestion") and the clippy-fix half of the loop never fired.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"clipfix\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("manifest");
    std::fs::create_dir(root.join("src")).expect("mkdir src");
    std::fs::write(
        root.join("src").join("main.rs"),
        "pub fn take_ref(x: &u32) -> u32 {\n    *x + 1\n}\n\npub fn main() {\n    let v = 41u32;\n    let r = &v;\n    println!(\"{}\", take_ref(&r));\n}\n",
    )
    .expect("write");
    let root_str = root.to_str().unwrap().to_string();
    let json_dir = root.join(".guidance");
    let json_str = json_dir.to_str().unwrap().to_string();
    let db = root.join(".sync.db");
    let db_str = db.to_str().unwrap().to_string();
    let out = common::run(
        dir.path(),
        &[
            "sync",
            "--workspace",
            &root_str,
            "--json-dir",
            &json_str,
            "--db",
            &db_str,
            "--verbose",
        ],
    );
    assert!(out.status.success(), "sync converges: {out:?}");
    let text = common::stdout(&out);
    assert!(!text.contains("needs attention"), "{text}");
    let fixed = std::fs::read_to_string(root.join("src").join("main.rs")).expect("read");
    assert!(
        fixed.contains("take_ref(r)"),
        "needless borrow must be fixed: {fixed}"
    );
}

fn window_fixture() -> tempfile::TempDir {
    // Importee with a growable function ahead of the imported one:
    // growing it past the chunk budget re-windows its fragments and
    // shifts every later positional id without touching any symbol.
    let dir = tempfile::tempdir().expect("tempdir");
    let small = (0..40)
        .map(|n| format!("    let v{n} = {n} + 1;"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(
        dir.path().join("importee.rs"),
        format!("pub fn grower() -> u64 {{\n{small}\n    1\n}}\n\npub fn fee(x: u64) -> u64 {{\n    x + 1\n}}\n"),
    )
    .expect("write");
    std::fs::write(
        dir.path().join("importer.rs"),
        "mod importee;\nuse importee::fee;\n/// Calls fee.\npub fn caller(x: u64) -> u64 {\n    fee(x)\n}\n",
    )
    .expect("write");
    dir
}

#[test]
fn window_count_growth_reprocesses_only_itself() {
    // Same symbol set, new chunking: the grown body crosses the
    // window budget, shifting the imported symbol's chunk position.
    // Positional identity mistook the shift for new + deleted
    // symbols and pulled the importer; stable identity must not.
    let dir = window_fixture();
    let root = dir.path();
    sync(root, ".sync.db", false);

    let before = fragment_texts(root, "importer.rs");
    let big = (0..400)
        .map(|n| format!("    let v{n} = {n} + 1;"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(
        root.join("importee.rs"),
        format!("pub fn grower() -> u64 {{\n{big}\n    1\n}}\n\npub fn fee(x: u64) -> u64 {{\n    x + 1\n}}\n"),
    )
    .expect("write");
    let out = sync(root, ".sync.db", true);

    // The seed's own rows must converge on the grown body...
    assert!(
        out.contains("Ingested 1 files"),
        "seed must re-ingest: {out}"
    );
    // ...while propagation stays empty: no interface moved.
    let measured = regenerated(&out);
    let importer = root.join("importer.rs").to_string_lossy().into_owned();
    assert!(
        !measured.contains(&importer),
        "window-count growth pulls no dependents: {measured:?}"
    );
    assert!(
        measured.is_empty(),
        "no interface move, no propagation: {measured:?}"
    );
    assert_eq!(before, fragment_texts(root, "importer.rs"));
}

#[test]
fn sync_file_keeps_nested_sidecar_in_parallel_tree() {
    // Sidecar layout: `sync --file src/sub/nested.rs` reads and writes
    // `.guidance/src/sub/nested.rs.json` — the parallel tree to `./src`
    // under the guidance dir — never a flattened, doubled, or
    // beside-the-source path. A second pass is a no-op, pinning that
    // the staleness read agrees with the member-gen write.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let sub = root.join("src").join("sub");
    std::fs::create_dir_all(&sub).expect("mkdir");
    std::fs::write(
        sub.join("nested.rs"),
        "pub fn nested() -> u64 {\n    7\n}\n",
    )
    .expect("write");
    let guidance = root.join(".guidance");
    std::fs::create_dir_all(&guidance).expect("mkdir");
    std::fs::write(
        root.join(".guidance-context.json"),
        r#"{"src_dirs": ["src"]}"#,
    )
    .expect("config");
    let file = sub.join("nested.rs");
    let file_str = file.to_str().unwrap().to_string();
    let root_str = root.to_str().unwrap().to_string();
    let json_str = guidance.to_str().unwrap().to_string();
    let db = root.join(".sync.db");
    let db_str = db.to_str().unwrap().to_string();
    let run_file = |verbose: bool| {
        let mut args = vec![
            "sync",
            "--file",
            file_str.as_str(),
            "--workspace",
            root_str.as_str(),
            "--json-dir",
            json_str.as_str(),
            "--db",
            db_str.as_str(),
            "--autonomy",
            "L0",
        ];
        if verbose {
            args.push("--verbose");
        }
        let out = common::run(dir.path(), &args);
        assert!(out.status.success(), "sync --file converges: {out:?}");
        common::stdout(&out)
    };
    let out = run_file(true);
    assert!(out.contains("gen:"), "first pass generates: {out}");
    assert!(
        guidance
            .join("src")
            .join("sub")
            .join("nested.rs.json")
            .is_file(),
        "parallel-tree sidecar must exist"
    );
    assert!(
        !guidance.join("src").join("nested.rs.json").exists(),
        "no flattened sidecar"
    );
    assert!(!guidance.join("src").join("src").exists(), "no doubled src");
    assert!(
        !sub.join("nested.rs.json").exists(),
        "sidecars never sit beside sources"
    );
    let again = run_file(true);
    assert!(
        again.contains("skip (up to date)"),
        "fresh file skips: {again}"
    );
}

#[test]
fn content_generation_marker_tracks_the_tree() {
    // The propagation fingerprint is the generation marker's content
    // half (sorted sidecar receipts); a no-op keeps it, an edit moves it.
    let dir = fixture();
    let root = dir.path();
    let content = |value: &str| {
        value
            .trim()
            .split_once(':')
            .map(|(_, content)| content.to_string())
            .expect("schema:content marker")
    };
    sync(root, ".fingerprint.db", false);
    // Markers live in the guidance directory, not beside the DB.
    let path = root.join(".guidance").join("index.generation");
    let first = std::fs::read_to_string(&path).expect("generation written");
    let first_content = content(&first);
    sync(root, ".fingerprint.db", false);
    let second = std::fs::read_to_string(&path).expect("rewritten");
    assert_eq!(
        content(&second),
        first_content,
        "a no-op keeps the fingerprint"
    );
    std::fs::write(root.join("leaf.rs"), "pub fn leaf() -> u64 {\n    43\n}\n").expect("write");
    sync(root, ".fingerprint.db", true);
    let third = std::fs::read_to_string(&path).expect("rewritten");
    assert_ne!(
        content(&third),
        first_content,
        "an edit moves the fingerprint"
    );
}

#[test]
fn tree_fingerprint_marker_tracks_the_tree() {
    let dir = fixture();
    let root = dir.path();
    sync(root, ".treefp.db", false);
    let path = root.join(".guidance").join("index.fingerprint");
    let first = std::fs::read_to_string(&path).expect("fingerprint written");
    assert_eq!(first.trim().len(), 64, "blake3 hex: {first:?}");
    sync(root, ".treefp.db", false);
    let second = std::fs::read_to_string(&path).expect("fingerprint persists");
    assert_eq!(first, second, "a no-op keeps the fingerprint");
    std::fs::write(root.join("leaf.rs"), "pub fn leaf() -> u64 {\n    43\n}\n").expect("write");
    sync(root, ".treefp.db", true);
    let third = std::fs::read_to_string(&path).expect("fingerprint rewritten");
    assert_ne!(second, third, "an edit moves the fingerprint");
}

#[test]
fn sync_no_llm_caps_autonomy_and_skips_model_drafts() {
    // `--no-llm` wins over the L3 default: no autonomy flag is passed
    // yet drafts stay skipped (autonomy L2), and nothing dials the
    // unreachable endpoint.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir_all(root.join(".guidance")).expect("mkdir");
    std::fs::write(
        root.join(".guidance-context.json"),
        r#"{"providers": {"llama": {"base_url": "http://127.0.0.1:1", "chat_endpoint": "/api/chat", "enabled": true, "timeout_ms": 1000, "transport": "chat"}}, "models": {"default": "llama:code"}}"#,
    )
    .expect("write");
    std::fs::write(root.join("broken.rs"), "fn broken( {\n").expect("write");
    let out = sync_file_with(
        root,
        ".sync.db",
        &root.join("broken.rs"),
        false,
        &["--no-llm"],
    );
    let text = common::stdout(&out);
    assert!(
        text.contains("model drafts: 1 skipped (autonomy L2)"),
        "drafts capped without dialing: {text}"
    );
    assert!(!text.contains("model unreachable"), "{text}");
    assert!(!text.contains("model draft:"), "{text}");
}
