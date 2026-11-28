//! Bulk-ingest timing: fresh sync over a deterministic 650-file corpus
//! plus the converged resync that the gating fast path must make
//! cheap. Few long samples by design; criterion owns the statistics,
//! the trailing summary line carries corpus and peak-RSS facts.

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use lodestar_core::perf::{gen_corpus, peak_rss_bytes};

/// Ten times the study-corpus scale, fixed for every M6+ comparison.
pub const BULK_FILES: usize = 650;
/// Corpus seed: identical bytes on every machine, every run.
pub const BULK_SEED: u64 = 20_261_126;

static PEAK_RSS: AtomicU64 = AtomicU64::new(0);
static PRINTED_STATS: AtomicBool = AtomicBool::new(false);

fn note_rss() {
    if let Some(rss) = peak_rss_bytes() {
        PEAK_RSS.fetch_max(rss, Ordering::Relaxed);
    }
}

fn bulk_fresh(c: &mut Criterion) {
    let mut group = c.benchmark_group("sync_bulk");
    group.sample_size(10);
    group.throughput(Throughput::Elements(BULK_FILES as u64));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    let rt = fluent_concurrency::tokio_runtime();
    let caps = fluent_wvr::CapabilitySet::new();
    group.bench_function("fresh", |b| {
        b.iter_with_setup(
            || {
                let corpus = tempfile::tempdir().expect("tempdir");
                let stats =
                    gen_corpus(black_box(corpus.path()), BULK_SEED, BULK_FILES).expect("gen");
                let state = tempfile::tempdir().expect("tempdir");
                if !PRINTED_STATS.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "lodestar-perf: bulk stats={{files: {}, bytes: {}}}",
                        stats.files, stats.bytes
                    );
                }
                (corpus, state, stats)
            },
            |(corpus, state, stats)| {
                let report = runtime
                    .block_on(lodestar_core::sync::run_sync(
                        black_box(corpus.path()),
                        black_box(state.path()),
                        rt.clone(),
                        black_box(&caps),
                    ))
                    .expect("bulk sync holds");
                assert_eq!(report.files_seen, BULK_FILES);
                assert_eq!(report.changed, BULK_FILES);
                black_box(stats);
                note_rss();
            },
        );
    });
    group.bench_function("resync_converged", |b| {
        let corpus = tempfile::tempdir().expect("tempdir");
        gen_corpus(corpus.path(), BULK_SEED, BULK_FILES).expect("gen");
        let state = tempfile::tempdir().expect("tempdir");
        let primed = runtime
            .block_on(lodestar_core::sync::run_sync(
                corpus.path(),
                state.path(),
                rt.clone(),
                &caps,
            ))
            .expect("prime holds");
        assert_eq!(primed.changed, BULK_FILES);
        b.iter(|| {
            let report = runtime
                .block_on(lodestar_core::sync::run_sync(
                    black_box(corpus.path()),
                    black_box(state.path()),
                    rt.clone(),
                    black_box(&caps),
                ))
                .expect("resync holds");
            assert_eq!(report.unchanged, BULK_FILES);
            assert_eq!(report.changed, 0);
            note_rss();
        });
    });
    group.finish();
    eprintln!(
        "lodestar-perf: bulk corpus={{files: {BULK_FILES}, seed: {BULK_SEED}}} peak_rss_bytes={}",
        PEAK_RSS.load(Ordering::Relaxed)
    );
}

const FTS_QUERIES: [&str; 3] = ["bump", "f100_1", "value"];

fn bulk_query(c: &mut Criterion) {
    let mut group = c.benchmark_group("sync_query");
    group.throughput(Throughput::Elements(FTS_QUERIES.len() as u64));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    let rt = fluent_concurrency::tokio_runtime();
    let caps = fluent_wvr::CapabilitySet::new();
    let corpus = tempfile::tempdir().expect("tempdir");
    gen_corpus(corpus.path(), BULK_SEED, BULK_FILES).expect("gen");
    let state = tempfile::tempdir().expect("tempdir");
    runtime
        .block_on(lodestar_core::sync::run_sync(
            corpus.path(),
            state.path(),
            rt.clone(),
            &caps,
        ))
        .expect("prime holds");
    let conn =
        lodestar_core::index::open_readonly(&state.path().join(lodestar_core::index::INDEX_FILE))
            .expect("index opens");
    group.bench_function("search", |b| {
        b.iter(|| {
            let mut total = 0;
            for query in FTS_QUERIES {
                let hits = lodestar_core::index::search(
                    black_box(&conn),
                    black_box(query),
                    10,
                    &lodestar_core::index::SearchFilter::all(),
                )
                .expect("search");
                total += hits.len();
            }
            black_box(total);
            note_rss();
        });
    });
    group.finish();
}

criterion_group!(benches, bulk_fresh, bulk_query);
criterion_main!(benches);
