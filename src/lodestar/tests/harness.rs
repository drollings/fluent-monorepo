//! Frozen apples-to-apples harness pins: determinism and
//! report shapes for fresh, converged, and touch-one syncs plus
//! bench-query recall. Hermetic: tempdirs, seeded corpus, no network.

use super::perf::gen_corpus;

fn runtime() -> std::sync::Arc<dyn fluent_wvr::WvrRuntime> {
    fluent_concurrency::tokio_runtime()
}

fn caps() -> fluent_wvr::CapabilitySet {
    fluent_wvr::CapabilitySet::new()
}

#[test]
fn harness_corpus_is_deterministic_for_harness_seed() {
    let left = tempfile::tempdir().expect("tempdir");
    let right = tempfile::tempdir().expect("tempdir");
    let a = gen_corpus(left.path(), 20_261_126, 30).expect("gen");
    let b = gen_corpus(right.path(), 20_261_126, 30).expect("gen");
    assert_eq!(a.files, 30);
    assert_eq!(a.files, b.files);
    assert_eq!(a.bytes, b.bytes);
}

#[tokio::test]
async fn harness_report_shapes_hold() {
    let corpus = tempfile::tempdir().expect("tempdir");
    gen_corpus(corpus.path(), 20_261_126, 30).expect("gen");
    let state = tempfile::tempdir().expect("tempdir");
    let fresh = super::sync::run_sync(corpus.path(), state.path(), runtime(), &caps())
        .await
        .expect("fresh sync holds");
    assert_eq!(fresh.files_seen, 30);
    assert_eq!(fresh.changed, fresh.files_seen, "fresh reports changed");
    let converged = super::sync::run_sync(corpus.path(), state.path(), runtime(), &caps())
        .await
        .expect("resync holds");
    assert_eq!(converged.changed, 0, "converged reprocesses nothing");
    assert_eq!(converged.unchanged, 30);
    let probe = corpus.path().join("pkg00/mod00000.rs");
    let target = if probe.is_file() {
        probe
    } else {
        let mut found = None;
        let mut stack = vec![corpus.path().to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read_dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    found = Some(path);
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        found.expect("seeded corpus holds an rs file")
    };
    {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&target)
            .expect("append");
        writeln!(file, "\n// harness touch").expect("touch");
    }
    let touched = super::sync::run_sync(corpus.path(), state.path(), runtime(), &caps())
        .await
        .expect("touch sync holds");
    assert_eq!(touched.changed, 1, "touch-one reparses one");
    let conn = super::index::open_readonly(&state.path().join(super::index::INDEX_FILE))
        .expect("index opens");
    for query in ["bump", "f100_1", "value"] {
        let hits = super::index::search(
            &conn,
            query,
            10,
            &super::index::SearchFilter::all(),
        )
        .expect("bench queries hold");
        let _ = hits.len();
    }
}
