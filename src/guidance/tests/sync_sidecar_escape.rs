//! Sidecar path confinement: a source outside the engine's source
//! root must never resolve to a sidecar path (the old `unwrap_or`
//! fallback let an absolute `relative` survive, and `Path::join`
//! discards the guidance dir for absolute segments — writing beside
//! the source instead of inside the mirror).
//!
//! Included via `#[path]` forwarder in `sync_engine.rs`.

use super::*;
use fluent_wvr_testutil::tempdir;

#[test]
fn escaping_source_yields_no_sidecar_path() {
    // Absolute source outside the source root: no mirror path exists.
    assert_eq!(
        guidance_json_path(
            Path::new("/etc/passwd"),
            Path::new("/ws/src"),
            Path::new("/ws/.guidance-context"),
        ),
        None,
    );
    // Parent-escape via `..` resolves outside too.
    assert_eq!(
        guidance_json_path(
            Path::new("/ws/other/evil.rs"),
            Path::new("/ws/src"),
            Path::new("/ws/.guidance-context"),
        ),
        None,
    );
}

#[test]
fn rooted_source_maps_inside_the_mirror() {
    // Normal case unchanged: mirror nesting, never beside-source.
    assert_eq!(
        guidance_json_path(
            Path::new("/ws/src/nested/inner.rs"),
            Path::new("/ws/src"),
            Path::new("/ws/.guidance-context"),
        ),
        Some(PathBuf::from(
            "/ws/.guidance-context/src/nested/inner.rs.json"
        )),
    );
}

#[test]
fn gen_refuses_escaping_source_without_writing() {
    let dir = tempdir();
    let source_dir = dir.path().join("src");
    std::fs::create_dir(&source_dir).expect("create src");
    let outside = dir.path().join("outside.rs");
    std::fs::write(&outside, "pub fn outside() {}\n").expect("write");
    let guidance_dir = dir.path().join(".guidance-context");
    let mut engine = SyncEngine::new(guidance_dir, source_dir);
    let error = engine
        .generate(&outside)
        .expect_err("out-of-root gen must fail closed");
    assert!(
        error.to_string().contains("outside source root"),
        "names the confinement: {error}"
    );
    assert!(
        !PathBuf::from(format!("{}.json", outside.display())).exists(),
        "no beside-source sidecar may be written"
    );
}

#[test]
fn gen_if_stale_skips_escaping_source_quietly() {
    let dir = tempdir();
    let source_dir = dir.path().join("src");
    std::fs::create_dir(&source_dir).expect("create src");
    let outside = dir.path().join("outside.rs");
    std::fs::write(&outside, "pub fn outside() {}\n").expect("write");
    let guidance_dir = dir.path().join(".guidance-context");
    let mut engine = SyncEngine::new(guidance_dir, source_dir);
    assert!(
        !engine.gen_if_stale(&outside).expect("skip, not error"),
        "nothing to generate outside the mirror"
    );
    assert!(
        !PathBuf::from(format!("{}.json", outside.display())).exists(),
        "no beside-source sidecar may be written"
    );
}

#[test]
fn out_of_root_existing_flags_only_live_escapes() {
    use crate::query::search_db::fragments::FileRecord;
    use crate::sync_engine::out_of_root_files;
    let dir = tempdir();
    let inside = dir.path().join("ws").join("a.rs");
    std::fs::create_dir_all(inside.parent().unwrap()).expect("mkdir");
    std::fs::write(&inside, "pub fn a() {}\n").expect("write");
    let outside = dir.path().join("elsewhere.rs");
    std::fs::write(&outside, "pub fn e() {}\n").expect("write");
    let missing = dir.path().join("ws").join("gone.rs");
    let row = |abs: &std::path::Path| FileRecord {
        id: "x".to_string(),
        absolute_path: abs.to_string_lossy().into_owned(),
        relative_path: "r".to_string(),
        root_path: ".".to_string(),
        size_bytes: 0,
        last_modified_time: 0,
        kind: None,
        format: "rust".to_string(),
        content_hash: None,
        index_status: None,
        fail_count: 0,
        last_error: None,
    };
    let roots = vec![dir.path().join("ws")];
    let hits = out_of_root_files(
        &[row(&inside), row(&outside), row(&missing)],
        &roots,
        dir.path(),
    );
    // Only the live out-of-root file flags; in-root passes and
    // missing rows stay purge business, never a refusal.
    assert_eq!(hits, vec![outside]);
}

#[test]
fn out_of_root_resolves_relative_rows_against_workspace() {
    use crate::query::search_db::fragments::FileRecord;
    use crate::sync_engine::out_of_root_files;
    let dir = tempdir();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("mkdir");
    let row = FileRecord {
        id: "x".to_string(),
        absolute_path: "./src/a.rs".to_string(),
        relative_path: "src/a.rs".to_string(),
        root_path: ".".to_string(),
        size_bytes: 0,
        last_modified_time: 0,
        kind: None,
        format: "rust".to_string(),
        content_hash: None,
        index_status: None,
        fail_count: 0,
        last_error: None,
    };
    // Same relative row, two workspaces: membership follows the
    // workspace, never the process CWD. The escaped copy must exist
    // on disk: missing rows are purge business, never a refusal.
    let empty_ws = dir.path().join("empty");
    std::fs::create_dir_all(empty_ws.join("src")).expect("mkdir");
    std::fs::write(empty_ws.join("src").join("a.rs"), "pub fn a() {}\n").expect("write");
    assert!(
        out_of_root_files(std::slice::from_ref(&row), std::slice::from_ref(&ws), &ws).is_empty()
    );
    assert_eq!(
        out_of_root_files(&[row], std::slice::from_ref(&ws), &empty_ws),
        vec![empty_ws.join("./src/a.rs")]
    );
}
