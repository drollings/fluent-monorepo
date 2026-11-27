//! Unit tests for the `index` command shell. Included via `#[path]`
//! forwarder from `src/index_cmd.rs`, per repo convention.

use super::*;

#[test]
fn index_counts_one_rust_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("lib.rs"), "pub fn indexed_fn() {}\n").expect("write");
    // Hermetic project config: an absent file would fall through to
    // the developer's per-user config.
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("write config");
    let workspace = dir.path().to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_dir = json_dir.to_str().unwrap().to_string();
    let (generated, failed) = run_index(&workspace, &json_dir, None).expect("index");
    assert_eq!(generated + failed, 1, "one file in, one outcome out");
}

#[test]
fn index_scopes_to_a_single_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "pub fn a_fn() {}\n").expect("write");
    std::fs::write(dir.path().join("b.rs"), "pub fn b_fn() {}\n").expect("write");
    let workspace = dir.path().to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_dir = json_dir.to_str().unwrap().to_string();
    let target = dir.path().join("a.rs");
    let target = target.to_str().unwrap().to_string();
    let (generated, failed) = run_index(&workspace, &json_dir, Some(&target)).expect("index");
    assert_eq!(generated + failed, 1, "path scope indexes one file");
}

#[test]
fn index_maps_nested_file_against_configured_src_root() {
    // Sidecars mirror the `./src` tree under the guidance dir: indexing
    // `src/nested/inner.rs` writes `.guidance/src/nested/inner.rs.json`
    // (read and write through one mapping), never a doubled `src/src`
    // path and never beside the source.
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src").join("nested");
    std::fs::create_dir_all(&src).expect("mkdir");
    std::fs::write(src.join("inner.rs"), "pub fn inner() {}\n").expect("write");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(&guidance).expect("mkdir");
    std::fs::write(
        dir.path().join(".guidance-context.json"),
        r#"{"src_dirs": ["src"]}"#,
    )
    .expect("config");
    let workspace = dir.path().to_str().unwrap().to_string();
    let json_dir = guidance.to_str().unwrap().to_string();
    let target = src.join("inner.rs").to_str().unwrap().to_string();
    let (generated, failed) = run_index(&workspace, &json_dir, Some(&target)).expect("index");
    assert_eq!((generated, failed), (1, 0), "one file generated");
    assert!(
        guidance
            .join("src")
            .join("nested")
            .join("inner.rs.json")
            .is_file(),
        "parallel-tree sidecar must exist"
    );
    assert!(
        !guidance.join("src").join("src").exists(),
        "workspace-root mapping must not double src"
    );
    assert!(
        !src.join("inner.rs.json").exists(),
        "sidecars never sit beside sources"
    );
    // A second pass is a no-op: the staleness read agrees with the write.
    let (generated, failed) = run_index(&workspace, &json_dir, Some(&target)).expect("index");
    assert_eq!(
        (generated, failed),
        (0, 0),
        "fresh sidecar reprocesses nothing"
    );
}

#[test]
fn fragment_ingestion_populates_fts_and_skips_image_noise() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "pub fn ingested_anchor() {}\n").expect("write");
    // Raster images are default-ignored noise (Gate 0 §5: discover +
    // kind-tag at `detect_file_type`, skip with counts here).
    std::fs::write(dir.path().join("pic.png"), [0x89, 0x50, 0x4E, 0x47]).expect("write");
    let db_path = dir.path().join("frag.db");
    let stats = ingest_workspace_fragments(&db_path, dir.path(), &[dir.path().to_path_buf()])
        .expect("ingest");
    assert_eq!(stats.files, 1, "{stats:?}");
    assert_eq!(stats.failed, 0, "{stats:?}");
    assert!(stats.fragments >= 1, "{stats:?}");
    let db = guidance_core::query::search_db::GuidanceSearchDb::open(&db_path).expect("open");
    let hits = db
        .search_fts(
            "ingested_anchor",
            5,
            &guidance_core::query::search_db::FragmentFilter::default(),
        )
        .expect("fts");
    assert!(!hits.is_empty(), "ingested text must be FTS-visible");
}

#[test]
fn fragment_ingest_skips_unchanged_files_on_second_pass() {
    // Warm sync must not pay read + lemmatize + upsert per file again:
    // a second ingest over untouched files ingests nothing and says so.
    // (Sources live under `src/` with the db beside the roots: the db's
    // own `-shm`/`-wal` sidecars must never be selection candidates.)
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    std::fs::write(src.join("a.rs"), "pub fn steady_one() {}\n").expect("write");
    std::fs::write(src.join("b.rs"), "pub fn steady_two() {}\n").expect("write");
    let db_path = dir.path().join("frag.db");
    let roots = [src.clone()];
    let first = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    assert_eq!(first.files, 2, "{first:?}");
    let second = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    assert_eq!(second.files, 0, "{second:?}");
    assert_eq!(second.skipped_unchanged, 2, "{second:?}");
    assert_eq!(second.failed, 0, "{second:?}");
    // The index itself is intact — skipping is a read shortcut, not a wipe.
    let db = guidance_core::query::search_db::GuidanceSearchDb::open(&db_path).expect("open");
    let hits = db
        .search_fts(
            "steady_one",
            5,
            &guidance_core::query::search_db::FragmentFilter::default(),
        )
        .expect("fts");
    assert!(!hits.is_empty(), "skipped files must stay FTS-visible");
}

#[ignore = "heavy (~1.6s): two full workspace ingests; run via `make guidance-soak`"]
#[test]
fn fragment_ingest_reingests_modified_files() {
    // Must-NOT-fire control for the skip above: changed content (size
    // differs) re-ingests exactly that file; the untouched file skips.
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    std::fs::write(src.join("a.rs"), "pub fn edited() {}\n").expect("write");
    std::fs::write(src.join("b.rs"), "pub fn calm() {}\n").expect("write");
    let db_path = dir.path().join("frag.db");
    let roots = [src.clone()];
    ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    std::fs::write(src.join("a.rs"), "pub fn edited() {}\n// another line\n").expect("write");
    let second = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    assert_eq!(second.files, 1, "{second:?}");
    assert_eq!(second.skipped_unchanged, 1, "{second:?}");
}

#[ignore = "heavy (~2.7s): 1.1s mtime-tick sleep plus two full workspace ingests; run via `make guidance-soak`"]
#[test]
fn fragment_ingest_reingests_same_size_edits() {
    // Must-NOT-fire control for the mtime arm: same byte length but
    // newer mtime is still a change (mtime-only staleness is real —
    // size alone would keep a stale row forever).
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    std::fs::write(src.join("a.rs"), "pub fn v1aa() {}\n").expect("write");
    let db_path = dir.path().join("frag.db");
    let roots = [src.clone()];
    ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(src.join("a.rs"), "pub fn v2bb() {}\n").expect("write");
    let second = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    assert_eq!(second.files, 1, "{second:?}");
    assert_eq!(second.skipped_unchanged, 0, "{second:?}");
}

#[test]
fn fragment_ingest_filters_structural_punctuation_and_stop_words() {
    // Structural punctuation and syntax words never become lemma rows;
    // FTS still owns the raw lexical row.
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    // Data files emit no lemmas at all: keys stay FTS-only.
    std::fs::write(
        src.join("Cargo.toml"),
        "[package]\nname = \"guidance\"\n[dependencies]\n",
    )
    .expect("write toml");
    // Code without comments emits no lemmas either: bodies are FTS-only.
    std::fs::write(src.join("lib.rs"), "pub fn alpha_beta() {}\n").expect("write rs");
    let db_path = dir.path().join("frag.db");
    let roots = [src.clone()];
    ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    let db = guidance_core::query::search_db::GuidanceSearchDb::open(&db_path).expect("open");
    for noise in ["[", "]", "=", "\n", "pub", "fn"] {
        assert!(
            db.fragments_for_lemmas(&[noise.to_string()], 10)
                .expect("lookup")
                .is_empty(),
            "structural token leaked into lemmas: {noise:?}"
        );
    }
    for absent in ["package", "alpha", "beta"] {
        assert!(
            db.fragments_for_lemmas(&[absent.to_string()], 10)
                .expect("lookup")
                .is_empty(),
            "non-comment token must stay out of lemmas: {absent:?}"
        );
    }
    // Lexical recall is unaffected: bodies stay FTS-visible.
    assert!(
        !db.search_fts(
            "alpha_beta",
            5,
            &guidance_core::query::search_db::FragmentFilter::default()
        )
        .expect("fts")
        .is_empty(),
        "code bodies must stay FTS-visible"
    );
}

#[test]
fn live_ingest_lemmas_come_from_comments_not_bodies() {
    // Comment-scoped lemmas: comment words land in the lemma table while
    // body-only identifiers stay out (FTS still serves them).
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    std::fs::write(
        src.join("lib.rs"),
        "/// Adds one to the total.\npub fn alpha_beta() {}\n",
    )
    .expect("write rs");
    let db_path = dir.path().join("frag.db");
    let roots = [src.clone()];
    ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    let db = guidance_core::query::search_db::GuidanceSearchDb::open(&db_path).expect("open");
    for word in ["adds", "total"] {
        assert!(
            !db.fragments_for_lemmas(&[word.to_string()], 10)
                .expect("lookup")
                .is_empty(),
            "comment word missing from lemmas: {word:?}"
        );
    }
    for body in ["alpha", "beta"] {
        assert!(
            db.fragments_for_lemmas(&[body.to_string()], 10)
                .expect("lookup")
                .is_empty(),
            "body-only identifier leaked into lemmas: {body:?}"
        );
    }
}

#[test]
fn missing_workspace_is_a_named_error() {
    let error = run_index("/no/such/workspace", "/tmp/g", None).expect_err("must fail");
    assert!(error.contains("workspace not found"), "{error}");
}

#[test]
fn missing_path_is_a_named_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_dir = json_dir.to_str().unwrap().to_string();
    let error = run_index(&workspace, &json_dir, Some("/no/such/file.rs")).expect_err("must fail");
    assert!(error.contains("path not found"), "{error}");
}

fn propagation_db() -> GuidanceSearchDb {
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    // `files` rows seed the hydration's known-file set (paths resolve
    // against indexed files, never rows alone).
    for (id, path) in [
        ("a", "/repo/a.rs"),
        ("b", "/repo/b.rs"),
        ("c", "/repo/c.rs"),
    ] {
        db.replace_file(
            &guidance_core::query::search_db::FileRecord {
                id: id.to_string(),
                absolute_path: path.to_string(),
                relative_path: path.to_string(),
                root_path: "/repo".to_string(),
                size_bytes: 10,
                last_modified_time: 10,
                kind: Some("code".to_string()),
                format: "rust".to_string(),
                content_hash: None,
                index_status: Some("indexed".to_string()),
                fail_count: 0,
                last_error: None,
            },
            &[],
            &[],
        )
        .expect("file row");
    }
    // b declares `mod a` (resolves to /repo/a.rs at hydration).
    db.replace_file_graph("/repo/a.rs", &[], &[("alpha".to_string(), Vec::new())])
        .expect("rows");
    db.replace_file_graph(
        "/repo/b.rs",
        &["mod:a".to_string()],
        &[("beta".to_string(), vec!["alpha".to_string()])],
    )
    .expect("rows");
    db.replace_file_graph("/repo/c.rs", &[], &[("gamma".to_string(), Vec::new())])
        .expect("rows");
    db
}

fn roots() -> Vec<String> {
    vec!["/repo".to_string()]
}

#[test]
fn affected_expands_changed_through_dependents() {
    let db = propagation_db();
    let mut affected = affected_for_sync(&db, &["/repo/a.rs".to_string()], &[], &roots());
    affected.sort();
    assert_eq!(
        affected,
        vec!["/repo/a.rs".to_string(), "/repo/b.rs".to_string()]
    );
}

#[test]
fn affected_expands_deleted_seeds() {
    let db = propagation_db();
    let mut affected = affected_for_sync(&db, &[], &["/repo/a.rs".to_string()], &roots());
    affected.sort();
    assert_eq!(
        affected,
        vec!["/repo/a.rs".to_string(), "/repo/b.rs".to_string()]
    );
}

#[test]
fn affected_leaf_change_touches_only_itself() {
    let db = propagation_db();
    let affected = affected_for_sync(&db, &["/repo/c.rs".to_string()], &[], &roots());
    assert_eq!(affected, vec!["/repo/c.rs".to_string()]);
}

#[test]
fn affected_empty_seeds_is_empty() {
    let db = propagation_db();
    assert!(
        affected_for_sync(&db, &[], &[], &roots()).is_empty(),
        "expected empty"
    );
}

#[test]
fn ingest_reports_changed_and_purges_deleted() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "pub fn seed_fn() {}\n").expect("write");
    std::fs::write(dir.path().join("gone.rs"), "pub fn gone_fn() {}\n").expect("write");
    // Dotfile db: its -wal/-shm sidecars skip selection (the db must not
    // ingest itself when it lives inside the roots).
    let db_path = dir.path().join(".frag.db");
    let srcs = vec![dir.path().to_path_buf()];
    let first = ingest_workspace_fragments(&db_path, dir.path(), &srcs).expect("ingest");
    assert_eq!(first.changed.len(), 2);
    assert!(first.deleted.is_empty(), "expected empty");

    std::fs::remove_file(dir.path().join("gone.rs")).expect("delete");
    let second = ingest_workspace_fragments(&db_path, dir.path(), &srcs).expect("ingest");
    assert!(
        second.changed.is_empty(),
        "nothing changed: {:?}",
        second.changed
    );
    assert_eq!(second.deleted.len(), 1);
    assert!(second.deleted[0].ends_with("gone.rs"));

    // Purged rows are gone from every table (fragments + graph).
    let db = GuidanceSearchDb::open(&db_path).expect("open");
    let files: Vec<String> = db
        .list_files()
        .expect("files")
        .into_iter()
        .map(|f| f.absolute_path)
        .collect();
    assert!(!files.iter().any(|f| f.ends_with("gone.rs")), "{files:?}");
    assert!(
        !db.graph_symbol_rows()
            .expect("symbols")
            .iter()
            .any(|r| r.file.ends_with("gone.rs"))
    );
}

#[test]
fn live_ingest_writes_item_chunks_with_graph() {
    // The live path commits item chunks (never whole-file rows): fragment
    // ids differ from the file id, ranges are item spans, the module
    // fragment carries the top-of-file comment, and graph rows come from
    // the same pass. A second pass over untouched files ingests nothing.
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    std::fs::write(
        src.join("lib.rs"),
        "//! Crate helpers.\n/// Adds one.\npub fn alpha() -> i32 { 1 }\n/// Removes two.\npub fn beta() -> i32 { 2 }\n",
    )
    .expect("write rs");
    let db_path = dir.path().join("frag.db");
    let roots = [src.clone()];
    let first = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    assert_eq!(first.files, 1, "{first:?}");
    assert_eq!(first.failed, 0, "{first:?}");
    let db = GuidanceSearchDb::open(&db_path).expect("open");
    let file_id = db
        .list_files()
        .expect("files")
        .into_iter()
        .find(|file| file.relative_path.ends_with("lib.rs"))
        .expect("lib row")
        .id;
    let adds_hits = db
        .fragments_for_lemmas(&["adds".to_string()], 10)
        .expect("lookup");
    assert!(
        !adds_hits.is_empty(),
        "comment lemmas must land on item chunks"
    );
    assert!(
        !adds_hits.contains(&file_id),
        "item lemmas must not sit on the whole-file id: {adds_hits:?}"
    );
    assert!(
        db.fragments_for_lemmas(&["alpha".to_string()], 10)
            .expect("lookup")
            .is_empty(),
        "body identifiers stay out of lemmas"
    );
    let symbols = db.graph_symbol_rows().expect("symbols");
    assert!(
        symbols.iter().any(|row| row.name == "alpha"),
        "same-pass graph harvest must record items: {symbols:?}"
    );
    let second = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    assert_eq!(second.files, 0, "{second:?}");
    assert_eq!(second.skipped_unchanged, 1, "{second:?}");
}

#[test]
fn live_ingest_writes_no_embedding_status() {
    // The live path has no embedder: it commits unembedded item chunks
    // without recording embedding status. Status rows belong to the
    // batch pipeline alone.
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    std::fs::write(src.join("lib.rs"), "/// Adds one.\npub fn alpha() {}\n").expect("write rs");
    let db_path = dir.path().join("frag.db");
    let roots = [src.clone()];
    ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    let db = guidance_core::query::search_db::GuidanceSearchDb::open(&db_path).expect("open");
    let file_id = db
        .list_files()
        .expect("files")
        .into_iter()
        .find(|file| file.relative_path.ends_with("lib.rs"))
        .expect("lib row")
        .id;
    assert!(
        db.embedding_status_for_file(&file_id)
            .expect("status")
            .is_empty(),
        "live commits carry no embedding provenance"
    );
    assert!(
        !db.fragment_freshness(&file_id)
            .expect("fingerprint")
            .expect("row")
            .embedded,
        "live rows stay unembedded"
    );
}

#[test]
fn fragment_ingestion_scopes_to_a_single_file() {
    // The `sync --file` building block: a file root ingests only that
    // file, and the delete purge stays scoped — out-of-scope indexed
    // files are untouched, never "missing".
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    std::fs::write(src.join("a.rs"), "pub fn scoped_anchor() {}\n").expect("write");
    std::fs::write(src.join("b.rs"), "pub fn bystander_fn() {}\n").expect("write");
    let db_path = dir.path().join("frag.db");
    let roots = [src.clone()];
    let first = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("ingest");
    assert_eq!(first.files, 2, "{first:?}");
    std::fs::write(
        src.join("a.rs"),
        "pub fn scoped_anchor(x: u64) -> u64 {\n    x\n}\n",
    )
    .expect("write");
    let scoped =
        ingest_workspace_fragments(&db_path, dir.path(), &[src.join("a.rs")]).expect("scoped");
    assert_eq!(scoped.files, 1, "{scoped:?}");
    assert_eq!(scoped.failed, 0, "{scoped:?}");
    assert!(scoped.deleted.is_empty(), "{scoped:?}");
    assert!(
        scoped.changed.iter().any(|p| p.ends_with("a.rs")),
        "{scoped:?}"
    );
    // The bystander keeps its rows: scoping is a lens, not a wipe.
    let db = guidance_core::query::search_db::GuidanceSearchDb::open(&db_path).expect("open");
    for term in ["scoped_anchor", "bystander_fn"] {
        let hits = db
            .search_fts(
                term,
                5,
                &guidance_core::query::search_db::FragmentFilter::default(),
            )
            .expect("fts");
        assert!(!hits.is_empty(), "{term} must stay FTS-visible");
    }
}

#[test]
fn index_dot_path_means_workspace_not_cwd() {
    // Regression: the CLI default PATH (".") was forwarded as
    // `Some(".")`, so `index -w ELSEWHERE` (no PATH) resolved the
    // target against the process CWD and swept the wrong tree.
    // `None` and `Some(".")` must behave identically: the workspace.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("only.rs"), "pub fn only_fn() {}\n").expect("write");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("write config");
    let workspace = dir.path().to_str().unwrap().to_string();
    for (i, path) in [None, Some(".")].into_iter().enumerate() {
        // Fresh guidance dir per spelling: the second run must
        // re-generate, proving scope equivalence (not skip-identical).
        let json_dir = dir.path().join(format!(".guidance-{i}"));
        let json_dir = json_dir.to_str().unwrap().to_string();
        let (generated, failed) = run_index(&workspace, &json_dir, path).expect("index");
        assert_eq!(
            generated + failed,
            1,
            "path {path:?} must index exactly the one workspace file, not the CWD tree"
        );
    }
    // The sidecar mirrors under the guidance dir, never beside CWD sources.
    assert!(
        !std::path::Path::new("only.rs.json").exists(),
        "no sidecar may escape into the process CWD"
    );
}

#[test]
fn index_unconfigured_src_layout_mirrors_without_doubling() {
    // Conventional `src/` layout without a configured `src_dirs`:
    // `src/a.rs` must land in `.guidance/src/a.rs.json`, never in a
    // doubled `.guidance/src/src/a.rs.json` (the workspace-root
    // fallback used to nest `src/` twice).
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir");
    std::fs::write(src.join("a.rs"), "pub fn a_fn() {}\n").expect("write");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("write config");
    let workspace = dir.path().to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_dir = json_dir.to_str().unwrap().to_string();
    let (generated, failed) = run_index(&workspace, &json_dir, None).expect("index");
    assert_eq!(generated + failed, 1, "one file in, one outcome out");
    assert!(
        dir.path()
            .join(".guidance")
            .join("src")
            .join("a.rs.json")
            .is_file(),
        "sidecar mirrors the source root without doubling"
    );
    assert!(
        !dir.path()
            .join(".guidance")
            .join("src")
            .join("src")
            .exists(),
        "no doubled src/src carrying the same content"
    );
}

#[test]
fn index_relative_subpath_stays_inside_workspace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).expect("mkdir");
    std::fs::write(sub.join("inner.rs"), "pub fn inner_fn() {}\n").expect("write");
    std::fs::write(dir.path().join("top.rs"), "pub fn top_fn() {}\n").expect("write");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("write config");
    let workspace = dir.path().to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_dir = json_dir.to_str().unwrap().to_string();
    let (generated, failed) = run_index(&workspace, &json_dir, Some("sub")).expect("index");
    assert_eq!(generated + failed, 1, "relative sub scope indexes one file");
    assert!(
        !dir.path().join("sub.rs.json").exists(),
        "no sidecar beside the scope"
    );
}

#[test]
fn fragment_ingestion_indexes_markdown_docs() {
    // H-45 spike: Doc-scope markdown must reach fragments + FTS
    // (doc cards don't serve search recall; H-10 mechanism).
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("guide.md"),
        "# Hard gates\n\nOnly exact hits pass the bar.\n",
    )
    .expect("write");
    let db_path = dir.path().join("frag.db");
    let stats = ingest_workspace_fragments(&db_path, dir.path(), &[dir.path().to_path_buf()])
        .expect("ingest");
    assert_eq!(stats.files, 1, "{stats:?}");
    assert_eq!(stats.skipped_docs, 0, "{stats:?}");
    let db = guidance_core::query::search_db::GuidanceSearchDb::open(&db_path).expect("open");
    let hits = db
        .search_fts(
            "gates",
            5,
            &guidance_core::query::search_db::FragmentFilter::default(),
        )
        .expect("fts");
    assert!(!hits.is_empty(), "doc text must be FTS-visible");
}

#[test]
fn index_only_converges_incrementally_per_file() {
    // The index-only path re-ingests exactly the fingerprint-changed
    // files; a converged tree is a stat-only no-op. Same gate the
    // full sync rides — one implementation, two callers. Sources live
    // under `src/` with the db beside the roots (the db's own file
    // must never be a selection candidate).
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    std::fs::write(src.join("a.rs"), "pub fn a_fn() {}\n").expect("write");
    std::fs::write(src.join("b.rs"), "pub fn b_fn() {}\n").expect("write");
    let db_path = dir.path().join("idx.db");
    let roots = vec![src.clone()];
    let first = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("first ingest");
    assert_eq!(first.files, 2, "{first:?}");
    assert_eq!(first.skipped_unchanged, 0, "{first:?}");
    let second = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("second ingest");
    assert_eq!(second.files, 0, "converged tree re-ingests nothing");
    assert_eq!(second.skipped_unchanged, 2, "{second:?}");
    // Touch one file: only it re-ingests (size+mtime gate).
    std::fs::write(src.join("a.rs"), "pub fn a_fn() {}\n// touch\n").expect("touch");
    let third = ingest_workspace_fragments(&db_path, dir.path(), &roots).expect("third ingest");
    assert_eq!(third.files, 1, "{third:?}");
    assert_eq!(third.skipped_unchanged, 1, "{third:?}");
    assert_eq!(third.changed.len(), 1, "{third:?}");
}

#[test]
fn index_only_marks_generation_after_ingest() {
    // The index-only entry point stamps the generation marker over
    // the freshly ingested index, so reads never observe a
    // half-committed pair.
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).expect("mkdir src");
    std::fs::write(src.join("a.rs"), "pub fn a_fn() {}\n").expect("write");
    std::fs::write(
        dir.path().join(".guidance-context.json"),
        r#"{"src_dirs": ["src"]}"#,
    )
    .expect("config");
    let db_path = dir.path().join("idx.db");
    let db_path = db_path.to_str().unwrap().to_string();
    let json_dir = dir.path().join(".guidance");
    let json_dir = json_dir.to_str().unwrap().to_string();
    let workspace = dir.path().to_str().unwrap().to_string();
    cmd_sync_index_only(&workspace, &json_dir, &db_path, false).expect("index-only");
    let json_src = std::path::Path::new(&json_dir).join("src");
    let generation = guidance_core::index_generation::generation_of(&json_src);
    assert!(!generation.is_empty(), "marker computed");
    let index_dir = guidance_core::index_generation::resolve_index_dir(
        &std::path::PathBuf::from(&json_dir),
        dir.path(),
    );
    let stored = guidance_core::index_generation::read_generation(&index_dir).unwrap_or_default();
    assert_eq!(stored, generation, "marker committed");
    // Second run stays converged: same marker, no work.
    cmd_sync_index_only(&workspace, &json_dir, &db_path, false).expect("index-only again");
    let stored2 = guidance_core::index_generation::read_generation(&index_dir).unwrap_or_default();
    assert_eq!(stored2, generation, "converged marker is stable");
}

#[test]
fn parallel_prepare_matches_serial_prepare() {
    // Varied fixtures (code with docs, markdown, prose) parsed one
    // parser at a time must equal the parallel driver exactly:
    // same fragments, same harvest, same blocks, same order.
    let files = [
        (
            "a.rs",
            "/// Adds one.\npub fn alpha(x: u32) -> u32 {\n    x + 1\n}\n",
            "rust",
            guidance_core::search_types::FileKind::Code,
        ),
        (
            "b.md",
            "# Guide\n\nSome prose about beta.\n",
            "markdown",
            guidance_core::search_types::FileKind::Text,
        ),
        (
            "c.txt",
            "Just plain text here.\n",
            "text",
            guidance_core::search_types::FileKind::Text,
        ),
    ];
    let jobs: Vec<ParseJob> = files
        .iter()
        .map(|(name, text, format, kind)| {
            let source = guidance_core::extractor::ExtractSource {
                file_id: name.to_string(),
                text: text.to_string(),
                format: format.to_string(),
                kind: *kind,
            };
            ParseJob {
                file_id: name.to_string(),
                relative_path: name.to_string(),
                source,
                chunk_options: guidance_core::extractor::ChunkOptions::resolve(None, None)
                    .expect("options"),
            }
        })
        .collect();
    let mut parser = guidance_core::ast_parser::AstParser::new();
    let mut serial = Vec::new();
    for job in &jobs {
        let (mut fragments, harvest, blocks) = guidance_core::index_pipeline::prepare_fragments(
            &mut parser,
            &job.source,
            job.chunk_options,
        )
        .expect("serial prepare");
        if let Some(module) = guidance_core::extractor::code::module_fragment_for(
            &job.file_id,
            &job.relative_path,
            &blocks,
        ) {
            fragments.push(module);
        }
        serial.push((fragments, format!("{harvest:?}"), format!("{blocks:?}")));
    }
    let parallel = parse_files_parallel(jobs);
    assert_eq!(parallel.len(), serial.len(), "one result per job");
    for (got, want) in parallel.iter().zip(serial.iter()) {
        let got = got.as_ref().expect("parallel job ok");
        assert_eq!(got.fragments, want.0, "fragments match");
        assert_eq!(format!("{:?}", got.harvest), want.1, "harvest matches");
        assert_eq!(format!("{:?}", got.blocks), want.2, "blocks match");
    }
}
