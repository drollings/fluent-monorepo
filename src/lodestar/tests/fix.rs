//! Fix-loop separation tests: sync never edits workspace bytes,
//! sync/query sources never reference the fix module, waves fix
//! mechanical classes with journaled intents, toolchain absence
//! converges with a pointer, and rename adoption is content-keyed.
//! Hermetic: tempdirs, stub runners, no network, no model.

use super::fix::{
    FixConfig, JournalRecord, Reconcile, Runners, detect_renames, mechanical_lint, reconcile,
    resume, run_fix, verify_sweep,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn fixture(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (rel, body) in files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdirs");
        }
        std::fs::write(&path, body).expect("write");
    }
    dir
}

fn state(dir: &Path) -> PathBuf {
    dir.join("state")
}

fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).expect("read back")
}

fn runtime() -> Arc<dyn fluent_wvr::WvrRuntime> {
    fluent_concurrency::tokio_runtime()
}

fn caps() -> fluent_wvr::CapabilitySet {
    fluent_wvr::CapabilitySet::new()
}

fn config() -> FixConfig {
    FixConfig {
        extensions: vec!["rs".to_string()],
        max_waves: 3,
        dry_run: false,
    }
}

#[tokio::test]
async fn sync_leaves_badly_formatted_bytes_identical() {
    let body = "fn  main(  )  {\n    let x=1;   \n}\n";
    let dir = fixture(&[("main.rs", body)]);
    super::sync::run_sync(dir.path(), &state(dir.path()), runtime(), &caps())
        .await
        .expect("sync runs clean");
    assert_eq!(read(dir.path(), "main.rs"), body);
}

#[test]
fn sync_and_query_sources_never_reference_fix() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src = manifest.join("src");
    let mut offenders = Vec::new();
    let entries = std::fs::read_dir(&src).expect("read src");
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.ends_with(".rs") || name == "fix.rs" || name == "lib.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read module");
        if text.contains("::fix") || text.contains("mod fix") {
            offenders.push(name.to_string());
        }
    }
    assert!(offenders.is_empty(), "fix import leaks: {offenders:?}");
}

#[test]
fn toolchain_absent_converges_with_pointer() {
    let body = "fn main() {}\n";
    let dir = fixture(&[("main.rs", body)]);
    let runners = Runners::stub(
        Arc::new(|_, _| super::fix::FormatVerdict::Unavailable("no rustfmt".to_string())),
        Arc::new(|_| super::fix::LintVerdict::Clean),
        Arc::new(|_, _| super::fix::ClippyOutcome::clean()),
    );
    let report = run_fix(dir.path(), &state(dir.path()), &config(), &runners).expect("fix runs");
    assert!(report.fixed.is_empty());
    assert!(report.toolchain_missing);
    assert!(
        report
            .pointer
            .as_deref()
            .unwrap_or("")
            .contains("lodestar fix")
    );
    assert_eq!(read(dir.path(), "main.rs"), body);
}

#[test]
fn format_wave_fixes_and_journals_intent() {
    let dir = fixture(&[("main.rs", "fn main() {}\n")]);
    let fixed = "fn main() {\n}\n";
    let runners = Runners::stub(
        Arc::new(move |_, _| super::fix::FormatVerdict::Fixed(fixed.to_string())),
        Arc::new(|_| super::fix::LintVerdict::Clean),
        Arc::new(|_, _| super::fix::ClippyOutcome::clean()),
    );
    let report = run_fix(dir.path(), &state(dir.path()), &config(), &runners).expect("fix runs");
    assert_eq!(report.fixed, vec!["main.rs".to_string()]);
    assert_eq!(read(dir.path(), "main.rs"), fixed);
    let journal = super::fix::read_journal(&state(dir.path()));
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].file, "main.rs");
    assert_eq!(journal[0].kind, "format");
    assert!(!journal[0].pre_hash.is_empty());
    assert_ne!(journal[0].pre_hash, journal[0].post_hash);
}

#[test]
fn second_run_converges_with_zero_edits() {
    let dir = fixture(&[("main.rs", "fn main() {}\n")]);
    let runners = Runners::mechanical();
    let first = run_fix(dir.path(), &state(dir.path()), &config(), &runners).expect("first");
    let second = run_fix(dir.path(), &state(dir.path()), &config(), &runners).expect("second");
    assert!(first.converged);
    assert!(second.fixed.is_empty());
    assert!(second.converged);
}

#[test]
fn clean_file_stays_untouched_without_journal_rows() {
    let body = "fn main() {}\n";
    let dir = fixture(&[("main.rs", body)]);
    let runners = Runners::clean();
    let report = run_fix(dir.path(), &state(dir.path()), &config(), &runners).expect("fix runs");
    assert!(report.fixed.is_empty());
    assert_eq!(report.clean, 1);
    assert_eq!(read(dir.path(), "main.rs"), body);
    assert!(super::fix::read_journal(&state(dir.path())).is_empty());
}

#[test]
fn mechanical_lint_strips_trailing_whitespace() {
    assert_eq!(
        mechanical_lint("fn main() {}   \n"),
        Some("fn main() {}\n".to_string())
    );
    assert_eq!(mechanical_lint("fn main() {}\n"), None);
    assert_eq!(
        mechanical_lint("a  \n\nb\t\n"),
        Some("a\n\nb\n".to_string())
    );
}

#[test]
fn lint_wave_fixes_trailing_whitespace_live() {
    let dir = fixture(&[("main.rs", "fn main() {}   \n")]);
    let runners = Runners::mechanical();
    let report = run_fix(dir.path(), &state(dir.path()), &config(), &runners).expect("fix runs");
    assert_eq!(report.fixed, vec!["main.rs".to_string()]);
    assert_eq!(read(dir.path(), "main.rs"), "fn main() {}\n");
}

#[test]
fn clippy_diagnostic_escalates_without_editing() {
    let body = "fn main() {}\n";
    let dir = fixture(&[("main.rs", body)]);
    let runners = Runners::stub(
        Arc::new(|_, _| super::fix::FormatVerdict::Clean),
        Arc::new(|_| super::fix::LintVerdict::Clean),
        Arc::new(|_, _| super::fix::ClippyOutcome {
            skipped: None,
            diagnostics: vec![(
                "main.rs".to_string(),
                "main.rs: suspicious construct".to_string(),
            )],
        }),
    );
    let report = run_fix(dir.path(), &state(dir.path()), &config(), &runners).expect("fix runs");
    assert!(report.fixed.is_empty());
    assert_eq!(report.escalated.len(), 1);
    assert_eq!(report.escalated[0].0, "main.rs");
    assert_eq!(read(dir.path(), "main.rs"), body);
}

#[test]
fn reconcile_distinguishes_applied_requeue_and_human_edit() {
    let record = JournalRecord {
        id: "abc".to_string(),
        file: "main.rs".to_string(),
        pre_hash: "pre".to_string(),
        post_hash: "post".to_string(),
        kind: "format".to_string(),
        detail: String::new(),
    };
    assert_eq!(reconcile(&record, "post"), Reconcile::Applied);
    assert_eq!(reconcile(&record, "pre"), Reconcile::Requeue);
    assert_eq!(reconcile(&record, "other"), Reconcile::HumanEdit);
}

#[test]
fn resume_skips_applied_and_requeues_interrupted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = state(dir.path());
    std::fs::create_dir_all(&state_dir).expect("mkdirs");
    let pre = common_core::hash::blake3_hex(b"pre");
    let post = common_core::hash::blake3_hex(b"post-bytes");
    let applied = JournalRecord {
        id: "applied".to_string(),
        file: "a.rs".to_string(),
        pre_hash: pre.clone(),
        post_hash: post,
        kind: "format".to_string(),
        detail: String::new(),
    };
    let pending = JournalRecord {
        id: "pending".to_string(),
        file: "b.rs".to_string(),
        pre_hash: pre,
        post_hash: "post".to_string(),
        kind: "format".to_string(),
        detail: String::new(),
    };
    super::fix::write_intent(&state_dir, &applied).expect("intent");
    super::fix::write_intent(&state_dir, &pending).expect("intent");
    std::fs::write(dir.path().join("a.rs"), "post-bytes").expect("write");
    std::fs::write(dir.path().join("b.rs"), "pre").expect("write");
    let resumed = resume(dir.path(), &state_dir);
    assert_eq!(resumed.applied, 1);
    assert_eq!(resumed.requeued, vec!["b.rs".to_string()]);
    assert!(resumed.human.is_empty());
}

#[test]
fn detect_renames_pairs_by_interface_hash_across_paths() {
    let before = vec![
        (
            "old.rs".to_string(),
            "handle".to_string(),
            "iface-1".to_string(),
        ),
        (
            "keep.rs".to_string(),
            "run".to_string(),
            "iface-2".to_string(),
        ),
    ];
    let after = vec![
        (
            "new.rs".to_string(),
            "handle".to_string(),
            "iface-1".to_string(),
        ),
        (
            "keep.rs".to_string(),
            "run".to_string(),
            "iface-2".to_string(),
        ),
    ];
    let renames = detect_renames(&before, &after);
    assert_eq!(renames.len(), 1);
    assert_eq!(renames[0].from, "old.rs");
    assert_eq!(renames[0].to, "new.rs");
    assert_eq!(renames[0].name, "handle");
}

#[test]
fn stuck_flags_persist_until_a_run_fixes_the_file() {
    let body = "fn main() {}\n";
    let dir = fixture(&[("main.rs", body)]);
    let escalating = Runners::stub(
        Arc::new(|_, _| super::fix::FormatVerdict::Clean),
        Arc::new(|_| super::fix::LintVerdict::Clean),
        Arc::new(|_, _| super::fix::ClippyOutcome {
            skipped: None,
            diagnostics: vec![("main.rs".to_string(), "main.rs: needs human".to_string())],
        }),
    );
    let first = run_fix(dir.path(), &state(dir.path()), &config(), &escalating).expect("run");
    assert_eq!(first.escalated.len(), 1);
    let stuck = super::fix::read_stuck(&state(dir.path()));
    assert_eq!(stuck, vec!["main.rs".to_string()]);
    let cleaning = Runners::clean();
    let second = run_fix(dir.path(), &state(dir.path()), &config(), &cleaning).expect("run");
    assert!(second.escalated.is_empty());
    assert!(super::fix::read_stuck(&state(dir.path())).is_empty());
}

#[test]
fn check_mode_reports_without_writing_anything() {
    let dir = fixture(&[("main.rs", "fn main() {}   \n")]);
    let runners = Runners::mechanical();
    let probing = FixConfig {
        dry_run: true,
        ..config()
    };
    let report = run_fix(dir.path(), &state(dir.path()), &probing, &runners).expect("fix runs");
    assert_eq!(report.fixed, vec!["main.rs".to_string()]);
    assert_eq!(read(dir.path(), "main.rs"), "fn main() {}   \n");
    assert!(super::fix::read_journal(&state(dir.path())).is_empty());
}

#[tokio::test]
async fn verify_sweep_names_changed_bytes_without_failing() {
    let dir = fixture(&[("main.rs", "fn main() {}\n")]);
    super::sync::run_sync(dir.path(), &state(dir.path()), runtime(), &caps())
        .await
        .expect("sync runs clean");
    std::fs::write(dir.path().join("main.rs"), "fn main() { 1 }\n").expect("drift");
    let stale = verify_sweep(dir.path(), &state(dir.path()));
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].path, "main.rs");
}
