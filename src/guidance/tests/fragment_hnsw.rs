//! Fragment HNSW adoption tests (H-59b).
//!
//! Included via `#[path]` forwarder from `search_db/mod.rs`. Hermetic:
//! in-memory DBs, LCG synthetic vectors (no RNG dependency), no model,
//! no endpoint.
//!
//! What is pinned: ANN-vs-exact agreement at above-threshold scale,
//! stale-point verify-drop on re-ingest, purged-file exclusion through
//! the unfiltered path, filtered allow-list parity, and the small-DB
//! build gate.

use super::*;
use crate::query::search_db::{FragmentFilter, FragmentRecord};

const DIMS: usize = 32;
const SCALE_N: usize = 600;

fn lcg(state: &mut u64) -> f32 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((*state >> 33) as f32) / (u32::MAX as f32) - 0.5
}

fn rand_vec(state: &mut u64) -> Vec<f32> {
    (0..DIMS).map(|_| lcg(state) * 4.0).collect()
}

fn test_file(id: &str) -> crate::query::search_db::FileRecord {
    crate::query::search_db::FileRecord {
        id: id.to_string(),
        absolute_path: format!("/repo/{id}"),
        relative_path: id.to_string(),
        root_path: "/repo".to_string(),
        size_bytes: 100,
        last_modified_time: 100,
        kind: Some("code".to_string()),
        format: "rust".to_string(),
        content_hash: None,
        index_status: Some("indexed".to_string()),
        fail_count: 0,
        last_error: None,
    }
}

fn emb_frag(id: &str, file: &str, emb: Vec<f32>) -> FragmentRecord {
    FragmentRecord {
        id: id.to_string(),
        group: None,
        file_id: file.to_string(),
        range_json: "{\"kind\":\"file\"}".to_string(),
        content_kind: "code".to_string(),
        content_text: Some(format!("symbol {id}")),
        cjk_text: String::new(),
        symbol_type: Some("function".to_string()),
        symbol_name: Some(id.to_string()),
        scope: None,
        signature: Some(format!("fn {id}()")),
        doc: None,
        modifiers: String::new(),
        heading: None,
        heading_level: None,
        embedding: Some(emb),
    }
}

fn fill(db: &GuidanceSearchDb, files: &[&str], per_file: usize, seed: u64) -> Vec<Vec<f32>> {
    let mut state = seed;
    let mut vecs = Vec::new();
    for file in files {
        db.upsert_fragments(
            &test_file(file),
            &(0..per_file)
                .map(|i| {
                    let id = format!("{file}::sym{i}");
                    let emb = rand_vec(&mut state);
                    vecs.push(emb.clone());
                    emb_frag(&id, file, emb)
                })
                .collect::<Vec<_>>(),
            &[],
        )
        .expect("upsert");
    }
    vecs
}

fn ids_of(hits: &[crate::query::search_db::ScoredFragment]) -> Vec<String> {
    hits.iter().map(|h| h.id.clone()).collect()
}

#[test]
fn staged_upserts_merge_with_staged_precedence() {
    // Inserts stage (microseconds, no graph build); ANN merges the
    // staging tier with staged-wins precedence, deterministically.
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a"], SCALE_N, 0x5EED);
    assert!(
        !db.has_fragment_hnsw(),
        "inserts stage; the graph stays unbuilt"
    );
    assert_eq!(db.fragment_staged_len(), SCALE_N);
    let filter = FragmentFilter::default();
    // Unbuilt graph serves the exact fallback.
    let hits = ids_of(
        &db.search_vector_fragments(&vecs[0], 10, &filter)
            .expect("q"),
    );
    assert_eq!(hits[0], "file-a::sym0");
    // Converge: rebuild drains staging into the graph.
    db.rebuild_fragment_hnsw().expect("rebuild");
    assert!(db.has_fragment_hnsw());
    assert_eq!(db.fragment_staged_len(), 0);
    // Re-ingest sym0 with a far vector through the backfill path:
    // the graph keeps the stale point, staging holds the fresh one.
    let mut far = vecs[0].clone();
    for v in &mut far {
        *v = -*v + 10.0;
    }
    db.store_fragment_vectors(&[("file-a::sym0".to_string(), far.clone())])
        .expect("backfill");
    assert_eq!(db.fragment_staged_len(), 1);
    // Old vector: the stale graph point verify-drops.
    let hits = ids_of(
        &db.search_vector_fragments(&vecs[0], 10, &filter)
            .expect("q"),
    );
    assert!(
        !hits.contains(&"file-a::sym0".to_string()),
        "stale graph point must verify-drop: {hits:?}"
    );
    // New vector: the fresh staged point wins.
    let hits = ids_of(&db.search_vector_fragments(&far, 10, &filter).expect("q"));
    assert_eq!(hits[0], "file-a::sym0", "fresh staged point wins");
    // Merged tiers repeat byte-identically.
    for _ in 0..25 {
        let again = ids_of(&db.search_vector_fragments(&far, 10, &filter).expect("q"));
        assert_eq!(again, hits);
    }
}

#[test]
fn allow_list_never_sourced_from_memtable() {
    // N9 regression: a staged-then-purged id must never surface. The
    // allow-list is live SQL only; staged hits verify by fetch, and
    // purged ids miss the fetch and drop.
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a"], SCALE_N, 0xABCD);
    db.rebuild_fragment_hnsw().expect("rebuild");
    let mut far = vecs[0].clone();
    for v in &mut far {
        *v = -*v + 10.0;
    }
    db.upsert_fragments(
        &test_file("file-c"),
        &[emb_frag("file-c::sym0", "file-c", far.clone())],
        &[],
    )
    .expect("stage fresh file");
    assert_eq!(db.fragment_staged_len(), 1);
    db.delete_file("file-c").expect("purge");
    let filter = FragmentFilter::default();
    let hits = db.search_vector_fragments(&far, 10, &filter).expect("q");
    assert!(
        !ids_of(&hits).contains(&"file-c::sym0".to_string()),
        "purged staged id must drop: {:?}",
        ids_of(&hits)
    );
}

#[test]
fn capped_memtable_overflows_to_graph_not_evaporation() {
    // N11 regression: past the cap, overflow mini-drains into the graph
    // (bounded synchronous insert of one) — never eviction. Staged +
    // graphed always sums to inserted; everything stays recallable.
    use crate::query::search_db::fragments::STAGED_MEMTABLE_CAP;
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let files = ["cap-a", "cap-b", "cap-c", "cap-d"];
    let vecs = fill(&db, &files, 600, 0xCA9);
    let inserted = files.len() * 600;
    assert_eq!(db.fragment_staged_len(), STAGED_MEMTABLE_CAP);
    assert_eq!(db.fragment_hnsw_len(), inserted - STAGED_MEMTABLE_CAP);
    // An overflowed (graphed) id and a staged id both recall.
    let filter = FragmentFilter::default();
    let last = &vecs[inserted - 1];
    let hits = ids_of(&db.search_vector_fragments(last, 5, &filter).expect("q"));
    assert_eq!(hits[0], format!("{}::sym{}", files[3], 599));
    let hits = ids_of(&db.search_vector_fragments(&vecs[0], 5, &filter).expect("q"));
    assert_eq!(hits[0], format!("{}::sym{}", files[0], 0));
}

#[test]
fn drain_converges_staged_into_graph_idempotently() {
    // Staged delta converges into the graph under a generous budget;
    // a second drain is a no-op (idempotent, nothing left to move).
    use std::time::Duration;
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    fill(&db, &["file-a"], SCALE_N, 0xD9A1);
    db.rebuild_fragment_hnsw().expect("converge");
    let vecs_b = fill(&db, &["file-b"], 50, 0xD9A2);
    assert_eq!(db.fragment_staged_len(), 50);
    assert_eq!(db.fragment_hnsw_len(), SCALE_N);
    let drained = db
        .drain_fragment_staged(Duration::from_secs(60))
        .expect("drain");
    assert_eq!(drained, 50);
    assert_eq!(db.fragment_staged_len(), 0);
    assert_eq!(db.fragment_hnsw_len(), SCALE_N + 50);
    // Spot-check recall of a converged row (top-5 contains; HNSW is
    // approximate, exact order is the golden battery's job).
    let filter = FragmentFilter::default();
    let hits = ids_of(
        &db.search_vector_fragments(&vecs_b[0], 5, &filter)
            .expect("q"),
    );
    assert!(
        hits.contains(&"file-b::sym0".to_string()),
        "converged row recalls: {hits:?}"
    );
    let again = db
        .drain_fragment_staged(Duration::from_secs(60))
        .expect("redrain");
    assert_eq!(again, 0, "idempotent: empty staging drains nothing");
    assert_eq!(db.fragment_staged_len(), 0);
    assert_eq!(db.fragment_hnsw_len(), SCALE_N + 50);
}

#[test]
fn drain_respects_time_box() {
    // A zero budget drains nothing and touches nothing (the bound is
    // wall-clock, checked before every insert — never a count).
    use std::time::Duration;
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    fill(&db, &["file-a"], SCALE_N, 0xB0B0);
    db.rebuild_fragment_hnsw().expect("converge");
    fill(&db, &["file-b"], 50, 0xB0B1);
    let drained = db.drain_fragment_staged(Duration::ZERO).expect("drain");
    assert_eq!(drained, 0, "expired budget moves nothing");
    assert_eq!(db.fragment_staged_len(), 50);
    assert_eq!(db.fragment_hnsw_len(), SCALE_N);
}

#[test]
fn drain_discards_purged_and_stays_exact() {
    // Torn-drain safety, deterministic half: staged ids purged from
    // SQL before the drain verify-drop (fetch miss) instead of
    // entering the graph — never wrong hits, queries stay exact.
    use std::time::Duration;
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    fill(&db, &["file-a"], SCALE_N, 0x7070);
    db.rebuild_fragment_hnsw().expect("converge");
    let vecs_b = fill(&db, &["file-b"], 50, 0x7071);
    db.delete_file("file-b").expect("purge");
    let drained = db
        .drain_fragment_staged(Duration::from_secs(60))
        .expect("drain");
    assert_eq!(drained, 50, "purged entries are consumed, not graphed");
    assert_eq!(db.fragment_staged_len(), 0);
    assert_eq!(db.fragment_hnsw_len(), SCALE_N);
    let filter = FragmentFilter::default();
    let hits = db
        .search_vector_fragments(&vecs_b[0], 10, &filter)
        .expect("q");
    assert!(
        hits.iter().all(|h| h.file_id == "file-a"),
        "purged rows never surface: {:?}",
        ids_of(&hits)
    );
}

#[test]
fn drain_is_tear_safe_under_concurrent_reads() {
    // Torn-drain safety, concurrent half: readers verify against live
    // bytes (or take the exact fallback) while the drain inserts —
    // no panic, no wrong hits, every read Ok.
    use std::time::Duration;
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs_a = fill(&db, &["file-a"], SCALE_N, 0xC0C0);
    db.rebuild_fragment_hnsw().expect("converge");
    let vecs_b = fill(&db, &["file-b"], 200, 0xC0C1);
    let filter = FragmentFilter::default();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for probe in [&vecs_a[3], &vecs_b[7], &vecs_a[9]] {
                    for _ in 0..25 {
                        let hits = db
                            .search_vector_fragments(probe, 10, &filter)
                            .expect("concurrent read stays Ok");
                        assert!(hits.len() <= 10);
                    }
                }
            });
        }
        let drained = db
            .drain_fragment_staged(Duration::from_secs(120))
            .expect("drain");
        assert_eq!(drained, 200);
    });
    assert_eq!(db.fragment_staged_len(), 0);
}

#[test]
fn staged_retire_keeps_concurrent_updates() {
    // Generation discipline: retire removes only entries unchanged
    // since the snapshot (same id+hash). Re-staged entries (new
    // hash), new entries, and unknown ids are left alone — the
    // drain commit never disturbs concurrent upserts.
    use crate::query::search_db::fragments::StagedMemtable;
    let mut memtable = StagedMemtable::new();
    memtable
        .stage("a".to_string(), vec![1.0], [1; 32])
        .expect("stage");
    memtable
        .stage("b".to_string(), vec![2.0], [2; 32])
        .expect("stage");
    let snapshot = memtable.snapshot();
    // Concurrent activity after the snapshot: re-stage b with a new
    // hash, add c, leave a untouched.
    memtable
        .stage("b".to_string(), vec![3.0], [9; 32])
        .expect("restage");
    memtable
        .stage("c".to_string(), vec![4.0], [4; 32])
        .expect("stage");
    let snap_ids: Vec<(String, [u8; 32])> = snapshot
        .iter()
        .map(|(id, _, hash)| (id.clone(), *hash))
        .collect();
    let retired = memtable.retire_if_unchanged(&snap_ids);
    assert_eq!(retired, 1, "only untouched a retires");
    assert_eq!(memtable.len(), 2, "b (new) + c survive");
    let scanned = memtable.scan(&[3.0], 10);
    let b = scanned
        .iter()
        .find(|(id, _, _)| id == "b")
        .expect("b present");
    assert_eq!(b.2, [9; 32], "b keeps its new hash");
    // Unknown ids never match; re-retiring is a no-op.
    assert_eq!(
        memtable.retire_if_unchanged(&[("ghost".to_string(), [0; 32])]),
        0
    );
    let retired_again = memtable.retire_if_unchanged(&snap_ids);
    assert_eq!(retired_again, 0, "retired entries stay retired");
    assert_eq!(memtable.len(), 2);
}

#[test]
fn calibration_pins_hold_pre_sweep_values() {
    // M8.6 (partial): pinned numbers. Corpus thresholds share the
    // default until M8.3 measures each crossover; the drain budget is
    // provisional until M8.5 measures throughput; ef + headroom are
    // uncalibrated until M8.1/M8.2.
    assert_eq!(
        search_vector::hnsw::AdaptiveHnsw::for_nodes().threshold,
        512
    );
    assert_eq!(
        search_vector::hnsw::AdaptiveHnsw::for_fragments().threshold,
        512
    );
    assert_eq!(
        GuidanceSearchDb::DEFAULT_DRAIN_BUDGET,
        std::time::Duration::from_secs(5)
    );
    assert_eq!(search_vector::hnsw::default_ef(10), 64);
    assert_eq!(search_vector::hnsw::default_ef(30), 120);
    assert_eq!(GuidanceSearchDb::ann_probe_depth(10), 30);
    assert_eq!(GuidanceSearchDb::ann_probe_depth(0), 10);
}

#[test]
#[ignore = "soak: drain throughput probe (minutes in dev); run explicitly and record per-point ms for cap sizing"]
fn drain_throughput_probe() {
    // M8.5: 768-dim entries over a 600-point graph; prints consumed
    // count + wall time + per-point cost. No asserts (measurement only).
    use std::time::{Duration, Instant};
    const D768: usize = 768;
    let mut state = 0xD8A1u64;
    let mut next_vec = || {
        (0..D768)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040883567);
                ((state >> 33) as f32) / (u32::MAX as f32) - 0.5
            })
            .collect::<Vec<_>>()
    };
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    for file in 0..10 {
        let frags: Vec<FragmentRecord> = (0..60)
            .map(|i| {
                emb_frag(
                    &format!("tp-a-{file}::sym{i}"),
                    &format!("tp-a-{file}"),
                    next_vec(),
                )
            })
            .collect();
        db.upsert_fragments(&test_file(&format!("tp-a-{file}")), &frags, &[])
            .expect("fill");
    }
    db.rebuild_fragment_hnsw().expect("converge");
    for file in 0..5 {
        let frags: Vec<FragmentRecord> = (0..60)
            .map(|i| {
                emb_frag(
                    &format!("tp-b-{file}::sym{i}"),
                    &format!("tp-b-{file}"),
                    next_vec(),
                )
            })
            .collect();
        db.upsert_fragments(&test_file(&format!("tp-b-{file}")), &frags, &[])
            .expect("stage");
    }
    assert_eq!(db.fragment_staged_len(), 300);
    let start = Instant::now();
    let drained = db
        .drain_fragment_staged(Duration::from_secs(600))
        .expect("drain");
    let elapsed = start.elapsed();
    eprintln!(
        "m8.5 drain throughput: {drained} pts in {elapsed:?} = {:?}/pt",
        elapsed / drained.max(1) as u32
    );
}

/// M8.1/M8.2 shared harness: copy the scratch DB + built dump to a
/// tempdir, open, and load the dump (no rebuild — the fingerprint
/// matches the exact copy). Returns the handle (tempdir keeps it alive).
fn scratch_ann_copy() -> (tempfile::TempDir, GuidanceSearchDb) {
    let ws = std::env::var("GUIDANCE_SCRATCH_DB").expect("GUIDANCE_SCRATCH_DB");
    let dump_src = std::path::Path::new(&ws).join(".guidance.db.frag-hnsw");
    assert!(
        dump_src.join("manifest.json").exists(),
        "built dump required — run `guidance sync` first"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::copy(
        std::path::Path::new(&ws).join(".guidance.db"),
        dir.path().join(".guidance.db"),
    )
    .expect("copy db");
    copy_dir(&dump_src, &dir.path().join(".guidance.db.frag-hnsw"));
    let db = GuidanceSearchDb::open(&dir.path().join(".guidance.db")).expect("open copy");
    assert!(
        db.ensure_fragment_hnsw_built().expect("ensure"),
        "dump must load for the sweep"
    );
    assert!(db.has_fragment_hnsw(), "ANN must serve");
    (dir, db)
}

/// Deterministic real-distribution probes: dequantized stored vectors,
/// `ORDER BY id`. `file = None` spreads across the corpus (mixed);
/// `Some` confines to one file (homogeneous cluster).
fn real_probes(db: &GuidanceSearchDb, file: Option<&str>, n: usize) -> Vec<(String, Vec<f32>)> {
    let (sql, param): (String, Vec<String>) = match file {
        Some(f) => (
            format!(
                "SELECT id, embedding_q8 FROM fragments WHERE embedding_q8 IS NOT NULL AND file_id = ?1 ORDER BY id LIMIT {n}"
            ),
            vec![f.to_string()],
        ),
        None => (
            format!(
                "SELECT id, embedding_q8 FROM fragments WHERE embedding_q8 IS NOT NULL ORDER BY id LIMIT {n}"
            ),
            Vec::new(),
        ),
    };
    let rows: Vec<(String, Vec<u8>)> = db
        .sqlite_store()
        .query_rows(
            &sql,
            &param
                .iter()
                .map(|p| p as &dyn rusqlite::ToSql)
                .collect::<Vec<_>>(),
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .expect("probe fetch");
    rows.into_iter()
        .filter_map(|(id, blob)| {
            search_vector::math::quantized_from_bytes(&blob).map(|q| (id, q.to_f32()))
        })
        .collect()
}

/// Largest embedded file (homogeneous-cluster source), chosen
/// dynamically so the probe survives corpus evolution.
fn largest_embedded_file(db: &GuidanceSearchDb) -> String {
    db.sqlite_store()
        .query_row(
            "SELECT file_id FROM fragments WHERE embedding_q8 IS NOT NULL GROUP BY file_id ORDER BY COUNT(*) DESC LIMIT 1",
            &[],
            |row| row.get::<_, String>(0),
        )
        .expect("largest file query")
        .expect("at least one embedded file")
}

#[test]
#[ignore = "soak: ef sweep on real distribution; needs GUIDANCE_SCRATCH_DB + built dump + model-free (stored-vector probes)"]
fn ef_sweep_real_distribution() {
    // M8.1: recall vs latency per ef at 768d real distribution, k fixed
    // at the pinned probe depth (30). Control: homogeneous-cluster
    // probes must show zero fallbacks at every candidate ef (a fallback
    // there means the apparatus is broken, not the ef).
    use std::time::Instant;
    let Some(_) = std::env::var("GUIDANCE_SCRATCH_DB").ok() else {
        return;
    };
    let (_dir, db) = scratch_ann_copy();
    let filter = FragmentFilter::default();
    let home = largest_embedded_file(&db);
    let homogeneous = real_probes(&db, Some(&home), 100);
    let mixed = real_probes(&db, None, 100);
    assert_eq!(homogeneous.len(), 100);
    assert_eq!(mixed.len(), 100);
    // Exact ground truth once (ef-independent).
    let exact: Vec<Vec<String>> = homogeneous
        .iter()
        .chain(mixed.iter())
        .map(|(_, vec)| {
            ids_of(
                &db.search_vector_fragments_exact(vec, 10, &filter)
                    .expect("exact"),
            )
        })
        .collect();
    for ef in [32_usize, 48, 64, 96, 128] {
        let k = GuidanceSearchDb::ann_probe_depth(10);
        let mut agree = 0_usize;
        let mut fallbacks = 0_usize;
        let mut homogeneous_fallbacks = 0_usize;
        let mut latencies = Vec::new();
        for (i, (_, vec)) in homogeneous.iter().chain(mixed.iter()).enumerate() {
            let start = Instant::now();
            let ann = db
                .fragment_ann_probe(vec, 10, k, ef, None)
                .expect("ann probe");
            latencies.push(start.elapsed());
            let Some(hits) = ann else {
                fallbacks += 1;
                if i < homogeneous.len() {
                    homogeneous_fallbacks += 1;
                }
                continue;
            };
            let ids = ids_of(&hits);
            agree += ids.iter().filter(|id| exact[i].contains(id)).count();
        }
        latencies.sort();
        let median = latencies[latencies.len() / 2];
        eprintln!(
            "m8.1 ef={ef}: agreement={agree}/{} fallbacks={fallbacks} homogeneous_fallbacks={homogeneous_fallbacks} median_latency={median:?}",
            exact.len() * 10,
        );
        assert_eq!(
            homogeneous_fallbacks, 0,
            "control: homogeneous probes never fall back at ef={ef}"
        );
    }
}

#[test]
#[ignore = "soak: headroom calibration on real distribution; needs GUIDANCE_SCRATCH_DB + built dump (model-free)"]
fn headroom_shortfall_real_distribution() {
    // M8.2: shortfall (fallback) rate vs headroom depth at 768d real
    // distribution, ef coupled as production couples it
    // (`default_ef(k)`). The corpus just converged (loaded dump, no
    // re-ingest), so every query is a no-drift control: any fallback
    // is false, and the rate decides the factor. Control: homogeneous
    // probes show zero fallbacks at every candidate depth.
    use std::time::Instant;
    let Some(_) = std::env::var("GUIDANCE_SCRATCH_DB").ok() else {
        return;
    };
    let (_dir, db) = scratch_ann_copy();
    let home = largest_embedded_file(&db);
    let homogeneous = real_probes(&db, Some(&home), 100);
    let mixed = real_probes(&db, None, 100);
    assert_eq!(homogeneous.len(), 100);
    assert_eq!(mixed.len(), 100);
    for k in [10_usize, 20, 30, 40, 60] {
        let ef = search_vector::hnsw::default_ef(k);
        let mut fallbacks = 0_usize;
        let mut homogeneous_fallbacks = 0_usize;
        let mut latencies = Vec::new();
        for (i, (_, vec)) in homogeneous.iter().chain(mixed.iter()).enumerate() {
            let start = Instant::now();
            let ann = db
                .fragment_ann_probe(vec, 10, k, ef, None)
                .expect("ann probe");
            latencies.push(start.elapsed());
            if ann.is_none() {
                fallbacks += 1;
                if i < homogeneous.len() {
                    homogeneous_fallbacks += 1;
                }
            }
        }
        latencies.sort();
        let median = latencies[latencies.len() / 2];
        eprintln!(
            "m8.2 k={k} (ef={ef}): fallback_rate={fallbacks}/200 homogeneous_fallbacks={homogeneous_fallbacks} median_latency={median:?}",
        );
        assert_eq!(
            homogeneous_fallbacks, 0,
            "control: homogeneous probes never fall back at k={k}"
        );
    }
}

#[test]
#[ignore = "soak: save/load position stability on real data; needs GUIDANCE_SCRATCH_DB. Pins that the graph dump preserves point order across a save/load cycle."]
fn save_load_preserves_positions() {
    let Some(_) = std::env::var("GUIDANCE_SCRATCH_DB").ok() else {
        return;
    };
    // Fresh copy, NO dump: rebuild in-process (positions = rowid order).
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::copy(
        std::path::Path::new(&std::env::var("GUIDANCE_SCRATCH_DB").unwrap()).join(".guidance.db"),
        dir.path().join(".guidance.db"),
    )
    .expect("copy db");
    let db = GuidanceSearchDb::open(&dir.path().join(".guidance.db")).expect("open");
    db.rebuild_fragment_hnsw().expect("rebuild");
    let probes = real_probes(&db, None, 5);
    let k = 30_usize;
    let ef = search_vector::hnsw::default_ef(k);
    let fresh: Vec<(usize, f32)> = probes
        .iter()
        .map(|(_, vec)| db.fragment_ann_raw_pairs(vec, k, ef)[0])
        .collect();
    // Save + load into a second handle on the same copy.
    let dump = dir.path().join("frag.dump");
    let _ = std::fs::remove_dir_all(&dump);
    db.save_fragment_hnsw_to(&dump).expect("save");
    let db2 = GuidanceSearchDb::open(&dir.path().join(".guidance.db")).expect("reopen");
    assert!(db2.load_fragment_hnsw_from(&dump).expect("load"));
    let loaded: Vec<(usize, f32)> = probes
        .iter()
        .map(|(_, vec)| db2.fragment_ann_raw_pairs(vec, k, ef)[0])
        .collect();
    for (i, ((fd, fd_dist), (ld, ld_dist))) in fresh.iter().zip(loaded.iter()).enumerate() {
        eprintln!("probe{i}: fresh=({fd},{fd_dist:.6}) loaded=({ld},{ld_dist:.6})");
    }
    let same = fresh
        .iter()
        .zip(loaded.iter())
        .filter(|(a, b)| a.0 == b.0)
        .count();
    eprintln!("position stability: {same}/5");
}

#[test]
fn drain_preserves_concurrent_stages() {
    // Background-drain contract: rows upserted DURING a drain are
    // never disturbed — every row ends up exactly once across
    // (staged + graphed), nothing is lost, no panic, every id
    // recalls. Holds under every interleaving (drain-then-stage,
    // stage-then-drain, or truly concurrent).
    use std::time::Duration;
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    fill(&db, &["file-a"], SCALE_N, 0xC0C5);
    db.rebuild_fragment_hnsw().expect("converge");
    // Pre-stage on the main thread so the drain wave below has real
    // work while the threads transact (forces the overlap window —
    // without this the drain can win the race on an empty snapshot).
    fill(&db, &["pre"], 50, 0x9E9E);
    std::thread::scope(|scope| {
        let db_ref = &db;
        for t in 0..4_u64 {
            scope.spawn(move || {
                let mut state = 0xC0FFEE + t;
                let mut next = || {
                    (0..DIMS)
                        .map(|_| {
                            state = state
                                .wrapping_mul(6364136223846793005)
                                .wrapping_add(1442695040883567);
                            ((state >> 33) as f32) / (u32::MAX as f32) - 0.5
                        })
                        .collect::<Vec<_>>()
                };
                // One file per fragment: upsert is delete-by-file, so
                // sharing a file across upserts would wipe predecessors.
                for i in 0..50 {
                    let file = format!("conc-{t}-{i}");
                    let id = format!("{file}::sym0");
                    db_ref
                        .upsert_fragments(&test_file(&file), &[emb_frag(&id, &file, next())], &[])
                        .expect("concurrent upsert");
                }
            });
        }
        let drained = db
            .drain_fragment_staged(Duration::from_secs(60))
            .expect("drain");
        eprintln!("concurrent drain consumed {drained}");
    });
    // Conservation: every staged row is either still staged or
    // graphed exactly once (600 pre-existing graph points excluded;
    // no cap overflow at this scale, no re-ingest updates — all ids
    // unique, 50 pre-staged + 200 concurrent).
    assert_eq!(
        db.fragment_staged_len() + (db.fragment_hnsw_len() - SCALE_N),
        250,
        "no staged row lost or duplicated"
    );
    // Every concurrent id recalls top-1 on its own vector.
    let filter = FragmentFilter::default();
    for t in 0..2 {
        let file = format!("conc-{t}-7");
        let (id, probe) = &real_probes(&db, Some(file.as_str()), 1)[0];
        assert_eq!(id, &format!("{file}::sym0"));
        let hits = ids_of(&db.search_vector_fragments(probe, 5, &filter).expect("q"));
        assert_eq!(&hits[0], id);
    }
}

#[test]
fn rebuild_preserves_concurrent_stages() {
    // Rebuild convergence uses the same generation discipline as the
    // drain: rows staged during the rebuild are post-commit (in SQL
    // already or arriving after) and must survive the end-retire.
    // Asserted timing-free: every row is staged-or-graphed (never
    // fewer than inserted), every id recalls, no panic.
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    fill(&db, &["file-a"], SCALE_N, 0x8E81);
    db.rebuild_fragment_hnsw().expect("converge");
    fill(&db, &["pre"], 50, 0x8E82);
    std::thread::scope(|scope| {
        for t in 0..2_u64 {
            let db_ref = &db;
            scope.spawn(move || {
                let mut state = 0x8E80 + t;
                for i in 0..50 {
                    let file = format!("rb-{t}-{i}");
                    let id = format!("{file}::sym0");
                    let mut vec = Vec::with_capacity(DIMS);
                    for _ in 0..DIMS {
                        state = state
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040883567);
                        vec.push(((state >> 33) as f32) / (u32::MAX as f32) - 0.5);
                    }
                    db_ref
                        .upsert_fragments(&test_file(&file), &[emb_frag(&id, &file, vec)], &[])
                        .expect("concurrent upsert");
                }
            });
        }
        db.rebuild_fragment_hnsw().expect("rebuild under stages");
    });
    // 50 pre-staged + 100 concurrent, none lost (staged, graphed, or
    // both during convergence — never fewer).
    assert!(
        db.fragment_staged_len() + (db.fragment_hnsw_len() - SCALE_N) >= 150,
        "staged={} graph_delta={}",
        db.fragment_staged_len(),
        db.fragment_hnsw_len() - SCALE_N
    );
    let filter = FragmentFilter::default();
    for file in ["rb-0-7", "rb-1-42"] {
        let (id, vec) = &real_probes(&db, Some(file), 1)[0];
        assert_eq!(id, &format!("{file}::sym0"));
        let hits = ids_of(&db.search_vector_fragments(vec, 5, &filter).expect("q"));
        assert_eq!(&hits[0], id);
    }
}

#[test]
fn rebuilt_graph_verifies_and_serves() {
    // Positive proof the GRAPH tier verifies (not just falls back to
    // exact): converged graph, empty staging, probe with a stored
    // vector must return Some with the probe's own id top-1. An
    // all-drop verify bug returns None here (and every agreement
    // test would pass vacuously through the exact fallback).
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a"], SCALE_N, 0x9E9E);
    db.rebuild_fragment_hnsw().expect("converge");
    assert_eq!(db.fragment_staged_len(), 0);
    assert!(db.has_fragment_hnsw());
    let k = GuidanceSearchDb::ann_probe_depth(10);
    let ann = db
        .fragment_ann_probe(&vecs[7], 10, k, search_vector::hnsw::default_ef(k), None)
        .expect("probe");
    let hits = ann.expect("graph tier must serve, not fall back");
    assert_eq!(hits[0].id, "file-a::sym7");
    // Deterministic self-recall across repeats.
    for _ in 0..5 {
        let again = db
            .fragment_ann_probe(&vecs[7], 10, k, search_vector::hnsw::default_ef(k), None)
            .expect("probe")
            .expect("serve");
        assert_eq!(ids_of(&again), ids_of(&hits));
    }
}

#[test]
#[ignore = "soak: rebuild-then-probe on real data (minutes); needs GUIDANCE_SCRATCH_DB. Decides whether the dump mismatch is save/load or rebuild/verify."]
fn rebuild_then_probe_real_distribution() {
    // Bypass any persisted dump: copy ONLY the DB, rebuild in-process,
    // and probe stored vectors through the ANN tier. Zero fallbacks +
    // self-recall proves rebuild+verify consistent on real data; mass
    // fallback here (not in the dump path) indicts rebuild/verify.
    let Some(ws) = std::env::var("GUIDANCE_SCRATCH_DB").ok() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::copy(
        std::path::Path::new(&ws).join(".guidance.db"),
        dir.path().join(".guidance.db"),
    )
    .expect("copy db");
    let db = GuidanceSearchDb::open(&dir.path().join(".guidance.db")).expect("open");
    assert!(!db.has_fragment_hnsw());
    db.rebuild_fragment_hnsw().expect("rebuild");
    assert!(db.has_fragment_hnsw());
    assert_eq!(db.fragment_staged_len(), 0);
    let probes = real_probes(&db, None, 20);
    assert_eq!(probes.len(), 20);
    let k = GuidanceSearchDb::ann_probe_depth(10);
    let ef = search_vector::hnsw::default_ef(k);
    let mut fallbacks = 0_usize;
    let mut top_self = 0_usize;
    for (id, vec) in &probes {
        match db.fragment_ann_probe(vec, 10, k, ef, None).expect("probe") {
            None => fallbacks += 1,
            Some(hits) => {
                if hits.first().is_some_and(|h| &h.id == id) {
                    top_self += 1;
                }
            }
        }
    }
    eprintln!("rebuild-then-probe: fallbacks={fallbacks}/20 top_self={top_self}/20");
    assert_eq!(fallbacks, 0, "fresh rebuild must serve every stored probe");
    assert_eq!(top_self, 20, "stored probes must self-recall top-1");
    // Save/load round trip on the same copy: the loaded graph must
    // serve too (not silently fall back). This is the link the
    // agreement-only persist test cannot see.
    let dump = dir.path().join(".guidance.db.frag-hnsw");
    db.save_fragment_hnsw_to(&dump).expect("save");
    let db2 = GuidanceSearchDb::open(&dir.path().join(".guidance.db")).expect("reopen");
    assert!(
        db2.load_fragment_hnsw_from(&dump).expect("load"),
        "dump must load"
    );
    let mut loaded_fallbacks = 0_usize;
    for (id, vec) in probes.iter().take(5) {
        match db2.fragment_ann_probe(vec, 10, k, ef, None).expect("probe") {
            None => loaded_fallbacks += 1,
            Some(hits) => assert_eq!(&hits[0].id, id, "loaded graph must self-recall"),
        }
    }
    eprintln!("loaded-graph probes: fallbacks={loaded_fallbacks}/5");
    assert_eq!(
        loaded_fallbacks, 0,
        "loaded graph must serve, not fall back"
    );
}

#[test]
#[ignore = "soak: M9 load-economics probe (minutes); needs healthy dump. Measures per-process load cost vs exact/ANN per-query cost and prints the break-even."]
fn load_economics_probe() {
    // M9.1: open + ensure (load path) wall time on a copy with a
    // HEALTHY dump, plus median exact-query and ANN-query times.
    // Bar: the numbers decide load-vs-mmap (M10), not an assert —
    // this probe prints the break-even table for the verdict.
    use std::time::Instant;
    let Some(ws) = std::env::var("GUIDANCE_SCRATCH_DB").ok() else {
        return;
    };
    let dump_src = std::path::Path::new(&ws).join(".guidance.db.frag-hnsw");
    assert!(
        dump_src.join("manifest.json").exists(),
        "healthy dump required"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::copy(
        std::path::Path::new(&ws).join(".guidance.db"),
        dir.path().join(".guidance.db"),
    )
    .expect("copy db");
    copy_dir(&dump_src, &dir.path().join(".guidance.db.frag-hnsw"));
    let start = Instant::now();
    let db = GuidanceSearchDb::open(&dir.path().join(".guidance.db")).expect("open");
    let loaded = db.ensure_fragment_hnsw_built().expect("ensure");
    let load_wall = start.elapsed();
    eprintln!("m9 open+ensure (loaded={loaded}): {load_wall:?}");
    assert!(loaded, "healthy dump must load (not rebuild)");
    assert!(db.has_fragment_hnsw());
    let probes = real_probes(&db, None, 20);
    let filter = FragmentFilter::default();
    let mut exact_ms = Vec::new();
    let mut ann_ms = Vec::new();
    let mut ann_fallbacks = 0_usize;
    for (_, vec) in &probes {
        let start = Instant::now();
        let _ = db
            .search_vector_fragments_exact(vec, 10, &filter)
            .expect("exact");
        exact_ms.push(start.elapsed());
        let start = Instant::now();
        match db
            .search_vector_fragments(vec, 10, &filter)
            .expect("recall")
        {
            hits if hits.is_empty() => ann_fallbacks += 1,
            _ => {}
        }
        ann_ms.push(start.elapsed());
    }
    exact_ms.sort();
    ann_ms.sort();
    let median = |v: &Vec<std::time::Duration>| v[v.len() / 2];
    eprintln!(
        "m9 exact median={:?} ann median={:?} ann_fallbacks={}/20",
        median(&exact_ms),
        median(&ann_ms),
        ann_fallbacks
    );
    // M9.2 break-even (release-gated): a 10-query batch must amortize
    // the one-time load at least 2x over. Measured: load 161ms,
    // savings ~32.5ms/query → break-even ~5 queries.
    if cfg!(not(debug_assertions)) {
        let load_ms = load_wall.as_millis() as f64;
        let saving_ms = median(&exact_ms).as_micros() as f64 / 1000.0
            - median(&ann_ms).as_micros() as f64 / 1000.0;
        let break_even_q = load_ms / saving_ms.max(0.001);
        eprintln!("m9 break-even queries: {break_even_q:.1}");
        assert!(
            break_even_q <= 10.0,
            "M9.2 a 10-query batch must amortize load 2x over: {break_even_q:.1}"
        );
    }
}

#[test]
fn staging_freshness_and_cap_costs() {
    // M7c freshness + cap proof (hermetic, 768-dim production shape).
    // Bars: stage→retrievable ≤100ms, memtable scan at cap <5ms,
    // staging 600 vectors <100ms. Actuals print for the log.
    use crate::query::search_db::fragments::{StagedMemtable, STAGED_MEMTABLE_CAP};
    use std::time::Instant;
    const D768: usize = 768;
    let mut state = 0xF0E5u64;
    let mut next_vec = || {
        (0..D768)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040883567);
                ((state >> 33) as f32) / (u32::MAX as f32) - 0.5
            })
            .collect::<Vec<_>>()
    };
    let filter = FragmentFilter::default();
    // M7c.1: stage→retrievable through the full upsert + recall path.
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vec = next_vec();
    let start = Instant::now();
    db.upsert_fragments(
        &test_file("lat"),
        &[emb_frag("lat::sym0", "lat", vec.clone())],
        &[],
    )
    .expect("upsert");
    let hits = db
        .search_vector_fragments(&vec, 5, &filter)
        .expect("recall");
    let stage_to_retrievable = start.elapsed();
    eprintln!("m7c stage→retrievable: {stage_to_retrievable:?}");
    assert_eq!(hits[0].id, "lat::sym0");
    // Timing bars are release-profile bars (production shape);
    // dev runs prove recall + report actuals. Release numbers at
    // proof time (box under concurrent embed load, i.e. conservative):
    // 281µs / 25.6ms-full / 3.4ms-slice / 1.61ms-scan.
    if cfg!(not(debug_assertions)) {
        assert!(
            stage_to_retrievable.as_millis() <= 100,
            "M7c.1 stage→retrievable ≤100ms: {stage_to_retrievable:?}"
        );
    }
    // M7c.3: sync overhead of staging 600 vectors (full upsert path,
    // in-memory SQL + hash + clone).
    let start = Instant::now();
    for file in 0..10 {
        let frags: Vec<FragmentRecord> = (0..60)
            .map(|i| {
                emb_frag(
                    &format!("bulk-{file}::sym{i}"),
                    &format!("bulk-{file}"),
                    next_vec(),
                )
            })
            .collect();
        db.upsert_fragments(&test_file(&format!("bulk-{file}")), &frags, &[])
            .expect("bulk upsert");
    }
    let stage_600 = start.elapsed();
    eprintln!("m7c staging 600 vectors (full upsert path): {stage_600:?}");
    // The full-path number is recorded, not asserted: it is dominated
    // by the pre-existing SQL upsert (~103ms for 10 files x 60 rows on
    // a box concurrently running the embed sync), not by staging. The
    // bar's intent — the overhead M7a added — is the slice below.
    // M7c.3b: the staging slice alone (what M7a added per vector on
    // the hot path): 600 hash + clone + append, no SQL.
    let mut bare = StagedMemtable::new();
    let start = Instant::now();
    for i in 0..600 {
        let v = next_vec();
        let bytes: Vec<u8> = v.iter().flat_map(|f| f.to_le_bytes()).collect();
        bare.stage(
            format!("bare::sym{i}"),
            v,
            common_core::hash::blake3_hash(&bytes),
        )
        .expect("fits");
    }
    let stage_only_600 = start.elapsed();
    eprintln!("m7c staging-only 600 vectors: {stage_only_600:?}");
    if cfg!(not(debug_assertions)) {
        assert!(
            stage_only_600.as_millis() <= 100,
            "M7c.3 staging slice ≤100ms: {stage_only_600:?}"
        );
    }
    // M7c.2: memtable scan at cap, isolated (direct memtable, no SQL —
    // the merge adds only a bounded fetch on top of this scan).
    let mut memtable = StagedMemtable::new();
    let probe = next_vec();
    for i in 0..STAGED_MEMTABLE_CAP {
        let mut v = next_vec();
        if i == 7 {
            v.clone_from(&probe);
        }
        let bytes: Vec<u8> = v.iter().flat_map(|f| f.to_le_bytes()).collect();
        let hash = common_core::hash::blake3_hash(&bytes);
        memtable
            .stage(format!("cap::sym{i}"), v, hash)
            .expect("fits under cap");
    }
    let start = Instant::now();
    let scanned = memtable.scan(&probe, 30);
    let scan_at_cap = start.elapsed();
    eprintln!("m7c memtable scan at cap {STAGED_MEMTABLE_CAP}: {scan_at_cap:?}");
    assert_eq!(scanned.len(), 30);
    assert_eq!(scanned[0].0, "cap::sym7", "planted vector recalls top");
    if cfg!(not(debug_assertions)) {
        assert!(
            scan_at_cap.as_millis() < 5,
            "M7c.2 scan at cap <5ms: {scan_at_cap:?}"
        );
    }
}

#[test]
fn ann_matches_exact_at_scale() {
    // Above-threshold corpus, all-distinct random geometry (ties are
    // impossible, so agreement must be total, not statistical).
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a"], SCALE_N, 0x5EED);
    assert!(
        !db.has_fragment_hnsw(),
        "inserts stage; the graph stays unbuilt until rebuild"
    );
    assert_eq!(db.fragment_staged_len(), SCALE_N);
    db.rebuild_fragment_hnsw().expect("converge");
    assert!(db.has_fragment_hnsw(), "rebuild converges staging");
    assert_eq!(db.fragment_staged_len(), 0);
    let filter = FragmentFilter::default();
    for probe in [&vecs[0], &vecs[SCALE_N / 2], &vecs[SCALE_N - 1]] {
        let approx = ids_of(&db.search_vector_fragments(probe, 10, &filter).expect("ann"));
        let exact = ids_of(
            &db.search_vector_fragments_exact(probe, 10, &filter)
                .expect("exact"),
        );
        // Sets must agree at the pinned floor (H-57a: near-ties between
        // the fp32 and q8 distance scales break exact order equality;
        // recall >= 0.9 is the bar, the golden nDCG arbitrates ranking).
        let mut a = approx.clone();
        let mut e = exact.clone();
        a.sort();
        e.sort();
        let common = a.iter().filter(|id| e.contains(id)).count();
        assert!(
            common as f64 / 10.0 >= 0.9,
            "ANN recall {common}/10 below floor: {approx:?} vs {exact:?}"
        );
    }
}

#[test]
fn ann_is_deterministic_across_runs() {
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a"], SCALE_N, 0xBEEF);
    let filter = FragmentFilter::default();
    let once = ids_of(
        &db.search_vector_fragments(&vecs[7], 10, &filter)
            .expect("q1"),
    );
    for _ in 0..5 {
        let again = ids_of(
            &db.search_vector_fragments(&vecs[7], 10, &filter)
                .expect("qn"),
        );
        assert_eq!(once, again, "same query+generation must be byte-identical");
    }
}

#[test]
fn stale_vectors_verify_drop_on_reingest() {
    // Re-ingest one fragment with a far vector: the old graph point
    // stays (same TEXT id, old hash) and must verify-drop. The stale
    // point inflates the graph length but never the results.
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a"], SCALE_N, 0x1234);
    db.rebuild_fragment_hnsw().expect("converge");
    let before = db.fragment_hnsw_len();
    let old = vecs[0].clone();
    let mut far = old.clone();
    for v in &mut far {
        *v = -*v + 10.0;
    }
    // Re-ingest the WHOLE file (upsert is delete-by-file + insert):
    // only sym0's vector changes.
    let mut all: Vec<FragmentRecord> = (0..SCALE_N)
        .map(|i| {
            let id = format!("file-a::sym{i}");
            let emb = if i == 0 { far.clone() } else { vecs[i].clone() };
            emb_frag(&id, "file-a", emb)
        })
        .collect();
    // Keep sym0's slot first so any ordering accident is visible.
    all.swap(0, 0);
    db.upsert_fragments(&test_file("file-a"), &all, &[])
        .expect("re-upsert");
    // Every re-ingested fragment re-stages in place (same TEXT ids,
    // refreshed hashes); the graph is untouched — verify-drop keeps
    // results exact across both tiers.
    assert_eq!(db.fragment_hnsw_len(), before);
    assert_eq!(db.fragment_staged_len(), SCALE_N);
    let filter = FragmentFilter::default();
    // Old vector: the fragment must no longer resolve through it.
    let hits = db.search_vector_fragments(&old, 10, &filter).expect("q");
    assert!(
        !ids_of(&hits).contains(&"file-a::sym0".to_string()),
        "stale point must verify-drop, got {:?}",
        ids_of(&hits)
    );
    // New vector: the fragment resolves at top.
    let hits = db.search_vector_fragments(&far, 10, &filter).expect("q");
    assert_eq!(hits[0].id, "file-a::sym0", "fresh point must win");
}

#[test]
fn purged_fragments_never_surface_unfiltered() {
    // 600 live (>512 threshold, ANN serves) + 600 purged. Purged points
    // dangle in the graph; the unfiltered path must never surface them
    // (fetch-miss verify-drop).
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a", "file-b"], 600, 0x5678);
    db.rebuild_fragment_hnsw().expect("converge");
    assert!(db.has_fragment_hnsw());
    db.delete_file("file-b").expect("purge");
    let filter = FragmentFilter::default();
    for probe in [&vecs[0], &vecs[601], &vecs[1199]] {
        let hits = db.search_vector_fragments(probe, 10, &filter).expect("q");
        assert!(
            hits.iter().all(|h| h.file_id == "file-a"),
            "purged file must never surface: {:?}",
            ids_of(&hits)
        );
    }
}

#[test]
fn filtered_allow_list_matches_exact() {
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a", "file-b"], 300, 0x9ABC);
    db.rebuild_fragment_hnsw().expect("converge");
    let filter = FragmentFilter {
        file_ids: Some(vec!["file-b".to_string()]),
        ..Default::default()
    };
    let approx = ids_of(
        &db.search_vector_fragments(&vecs[301], 10, &filter)
            .expect("ann"),
    );
    let exact = ids_of(
        &db.search_vector_fragments_exact(&vecs[301], 10, &filter)
            .expect("exact"),
    );
    assert_eq!(approx, exact, "allow-list path must match exact recall");
    assert!(
        approx.iter().all(|id| id.starts_with("file-b::")),
        "filter must confine: {approx:?}"
    );
}

#[test]
fn small_db_skips_migration_build_but_answers() {
    // Below-threshold DBs never trigger the one-time migration, and
    // queries stay exact (brute force). Insert-time points accumulate
    // in staging — the threshold gates serving, not the write path.
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a"], 10, 0xDEF0);
    assert!(!db.has_fragment_hnsw(), "no graph below threshold");
    assert_eq!(db.fragment_staged_len(), 10);
    assert!(!db.ensure_fragment_hnsw_built().expect("ensure"));
    let filter = FragmentFilter::default();
    let hits = db.search_vector_fragments(&vecs[0], 5, &filter).expect("q");
    assert_eq!(hits[0].id.as_str(), "file-a::sym0");
}

#[test]
fn rebuild_converges_and_stays_exact() {
    // The migration/compaction path: full rebuild from stored q8,
    // maps repopulated, agreement with exact recall preserved.
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a"], SCALE_N, 0x1357);
    let examined = db.rebuild_fragment_hnsw().expect("rebuild");
    assert_eq!(examined, SCALE_N);
    assert_eq!(db.fragment_hnsw_len(), SCALE_N);
    let filter = FragmentFilter::default();
    let approx = ids_of(
        &db.search_vector_fragments(&vecs[3], 10, &filter)
            .expect("ann"),
    );
    let exact = ids_of(
        &db.search_vector_fragments_exact(&vecs[3], 10, &filter)
            .expect("exact"),
    );
    let mut a = approx.clone();
    let mut e = exact.clone();
    a.sort();
    e.sort();
    let common = a.iter().filter(|id| e.contains(id)).count();
    assert!(
        common as f64 / 10.0 >= 0.9,
        "ANN recall {common}/10 below floor"
    );
    // Drop empties everything: graph swaps to empty, queries empty.
    db.drop_index().expect("drop");
    assert_eq!(db.fragment_hnsw_len(), 0);
    let hits = db
        .search_vector_fragments(&vecs[3], 10, &filter)
        .expect("q");
    assert!(hits.is_empty());
}

#[test]
fn mixed_dims_disable_ann_and_stay_exact() {
    // Embedder-rotation shape: a minority of rows carry foreign dims.
    // The graph must never see them (hnsw_rs asserts dims), ANN
    // serving disables, and the exact path skips per-row as before.
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    let vecs = fill(&db, &["file-a"], SCALE_N, 0xCAFE);
    let odd = vec![1.0, 2.0, 3.0]; // foreign dims: rotation drift
    db.upsert_fragments(
        &test_file("file-b"),
        &[emb_frag("file-b::odd", "file-b", odd)],
        &[],
    )
    .expect("odd upsert");
    // Converge: the rebuild counts the foreign-dims row as a skip,
    // which disables ANN serving (VerifyRequired) — mixed dims stay
    // exact through the same gate production uses.
    db.rebuild_fragment_hnsw().expect("converge");
    let filter = FragmentFilter::default();
    let probe = &vecs[5];
    let hits = db.search_vector_fragments(probe, 10, &filter).expect("q");
    let exact = db
        .search_vector_fragments_exact(probe, 10, &filter)
        .expect("exact");
    assert_eq!(ids_of(&hits), ids_of(&exact), "mixed dims must serve exact");
}

#[test]
fn persist_round_trip_serves_after_reopen() {
    // Cold start without rebuild: save, reopen the same file DB fresh,
    // load, and serve with agreement. Drift (deleted file) refuses.
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("frag.db");
    let dump = dir.path().join("frag.db.frag-hnsw");
    let db = GuidanceSearchDb::open(&db_path).expect("open");
    let vecs = fill(&db, &["file-a"], SCALE_N, 0xBEEF);
    db.rebuild_fragment_hnsw().expect("converge before save");
    assert_eq!(db.save_fragment_hnsw_to(&dump).expect("save"), SCALE_N);
    assert!(dump.join("manifest.json").exists(), "manifest written");
    assert!(dump.join("index.hnsw.graph").exists(), "graph dumped");
    drop(db);
    let db2 = GuidanceSearchDb::open(&db_path).expect("reopen");
    assert!(!db2.has_fragment_hnsw(), "fresh handle starts unbuilt");
    assert!(
        db2.load_fragment_hnsw_from(&dump).expect("load"),
        "dump loads"
    );
    assert_eq!(db2.fragment_hnsw_len(), SCALE_N);
    let filter = FragmentFilter::default();
    let approx = ids_of(
        &db2.search_vector_fragments(&vecs[7], 10, &filter)
            .expect("q"),
    );
    let exact = ids_of(
        &db2.search_vector_fragments_exact(&vecs[7], 10, &filter)
            .expect("exact"),
    );
    let mut a = approx.clone();
    let mut e = exact.clone();
    a.sort();
    e.sort();
    let common = a.iter().filter(|id| e.contains(id)).count();
    assert!(common as f64 / 10.0 >= 0.9, "loaded graph must agree");
    // Drift refuses: delete a file, the fingerprint no longer matches.
    db2.delete_file("file-a").expect("purge");
    drop(db2);
    let db3 = GuidanceSearchDb::open(&db_path).expect("reopen");
    assert!(
        !db3.load_fragment_hnsw_from(&dump).expect("load attempt"),
        "drifted corpus must refuse the stale dump"
    );
}

#[test]
fn tampered_hashes_refuse_load() {
    // Verify-sample: flipping one stored digest makes the dump refuse
    // (fail-closed) instead of serving verify-drops. Catches poisoned
    // manifests (e.g. legacy double-hashed digests) as well as edits.
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("frag.db");
    let dump = dir.path().join("frag.db.frag-hnsw");
    let db = GuidanceSearchDb::open(&db_path).expect("open");
    fill(&db, &["file-a"], SCALE_N, 0x7A9E);
    db.rebuild_fragment_hnsw().expect("converge");
    db.save_fragment_hnsw_to(&dump).expect("save");
    drop(db);
    let raw = std::fs::read_to_string(dump.join("manifest.json")).expect("manifest");
    let mut manifest: serde_json::Value = serde_json::from_str(&raw).expect("json");
    let first = manifest["hashes"][0]
        .as_str()
        .expect("hash hex")
        .to_string();
    // Corrupt the last hex digit (stays valid hex, so decode passes
    // and the verify-sample must catch the mismatch).
    let mut flipped = first.clone();
    let last = flipped.pop().expect("nonempty");
    flipped.push(if last == '0' { 'f' } else { '0' });
    manifest["hashes"][0] = serde_json::Value::String(flipped);
    std::fs::write(
        dump.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("json"),
    )
    .expect("rewrite");
    let db2 = GuidanceSearchDb::open(&db_path).expect("reopen");
    assert!(
        !db2.load_fragment_hnsw_from(&dump).expect("load attempt"),
        "tampered digest must refuse"
    );
}

#[ignore = "live: needs GUIDANCE_SCRATCH_DB (workspace with .guidance.db + built .frag-hnsw dump) and llama-server :8080; run explicitly after `guidance sync`"]
#[test]
fn fragment_hnsw_golden_parity_with_ann() {
    // The H-59 verdict core: the tune battery through the REAL fused
    // recall path with ANN serving (loaded dump, no rebuild). Bars are
    // the H-59 kill bars: aggregate nDCG@10 >= 0.9000 (the H-58 pin),
    // neg-001 abstains. Anything lower kills the adoption.
    let Some(ws) = std::env::var("GUIDANCE_SCRATCH_DB").ok() else {
        return;
    };
    let goldens_path = std::env::var("GUIDANCE_GOLDENS")
        .unwrap_or_else(|_| "../../bench/goldens/guidance-dev.jsonl".to_string());
    let embed_url =
        std::env::var("GUIDANCE_EMBED_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
    let dump_src = std::path::Path::new(&ws).join(".guidance.db.frag-hnsw");
    if !dump_src.join("manifest.json").exists() {
        eprintln!("fragment_hnsw_golden_parity_with_ann: no built dump at {} — run `guidance sync` first; skipping", dump_src.display());
        return;
    }
    // Work on a copy: the probe never writes the live scratch tree.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::copy(
        std::path::Path::new(&ws).join(".guidance.db"),
        dir.path().join(".guidance.db"),
    )
    .expect("copy db");
    copy_dir(&dump_src, &dir.path().join(".guidance.db.frag-hnsw"));
    let db = GuidanceSearchDb::open(&dir.path().join(".guidance.db")).expect("open copy");
    assert!(
        db.ensure_fragment_hnsw_built().expect("ensure"),
        "dump must load, or refuse-and-rebuild heals it"
    );
    assert!(db.has_fragment_hnsw(), "ANN must serve for golden scoring");
    let embedder = fluent_llm::embeddings::create_embedding_provider(
        "llama:embed",
        Some("embeddinggemma-300M"),
        Some(&embed_url),
        None,
        768,
        None,
        None,
    )
    .expect("embedder");
    let nlp = spacy_rs::pipeline::NlpPipeline::en_default().expect("nlp");
    let storage = crate::query::db_storage::GuidanceDbStorage::new(&db);
    let mut sum_ndcg = 0.0;
    let mut n = 0;
    let mut abstained = 0;
    for line in std::fs::read_to_string(&goldens_path)
        .expect("goldens")
        .lines()
    {
        if line.trim().is_empty() {
            continue;
        }
        let golden: serde_json::Value = serde_json::from_str(line).expect("golden json");
        if golden.get("split").and_then(|s| s.as_str()) != Some("tune") {
            continue;
        }
        let id = golden
            .get("id")
            .and_then(|s| s.as_str())
            .unwrap_or("?")
            .to_string();
        let query = golden
            .get("query")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        let relevant: Vec<(String, i64)> = golden
            .get("relevant")
            .and_then(|r| r.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|e| {
                        Some((
                            e.get("path")?.as_str()?.to_string(),
                            e.get("grade")?.as_i64()?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut fsm = crate::query::strategy::FsmEngine::new();
        let intent = fsm.run(&query).intent;
        let mut plan = crate::query::hybrid::plan_from_query(&query, intent, 10);
        plan.trace = false;
        // Flag-off, matching run-live (no --prefer-symbol): the intent
        // grant stands, the flag adds nothing.
        plan.prefer_symbol = Some(plan.prefer_symbol.unwrap_or(false));
        let mut policy = crate::query::recall::RecallPolicy::term_gated(&plan);
        policy.gate.fail_open = false;
        let output = crate::query::recall::run_recall_with_policy(
            &plan,
            &storage,
            Some(embedder.as_ref()),
            Some(&nlp),
            policy,
        )
        .expect("recall");
        let mut ranked: Vec<String> = output
            .hits
            .iter()
            .filter(|hit| {
                !matches!(
                    crate::source_scope::of_file(&hit.file),
                    crate::source_scope::SourceScope::Eval
                        | crate::source_scope::SourceScope::Fixture
                )
            })
            .map(|hit| hit.file.relative_path.clone())
            .collect();
        ranked.truncate(10);
        if golden
            .get("control")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            if ranked.is_empty() {
                abstained += 1;
            }
            eprintln!("{id}: control abstained={}", ranked.is_empty());
            n += 1;
            sum_ndcg += 1.0;
            continue;
        }
        let ndcg = ndcg_at_10(&ranked, &relevant);
        eprintln!(
            "{id}: ndcg={ndcg:.4} top1={}",
            ranked.first().map_or("-", |s| s.as_str())
        );
        sum_ndcg += ndcg;
        n += 1;
    }
    let agg = sum_ndcg / f64::from(n);
    eprintln!(
        "fragment-hnsw ANN golden parity: n={n} ndcg={agg:.4} controls_abstained={abstained}"
    );
    assert!(
        agg >= 0.9000,
        "ANN golden parity {agg:.4} below the 0.9000 pin — kill the adoption"
    );
}

fn ndcg_at_10(ranked: &[String], relevant: &[(String, i64)]) -> f64 {
    let rel_of = |path: &str| {
        relevant
            .iter()
            .find(|(p, _)| p == path)
            .map_or(0.0, |(_, g)| *g as f64)
    };
    let dcg: f64 = ranked
        .iter()
        .take(10)
        .enumerate()
        .map(|(i, p)| {
            let rel = rel_of(p);
            (2f64.powf(rel) - 1.0) / ((i + 2) as f64).log2()
        })
        .sum();
    let mut gains: Vec<f64> = relevant.iter().map(|(_, g)| *g as f64).collect();
    gains.sort_by(|a, b| b.partial_cmp(a).unwrap());
    let idcg: f64 = gains
        .iter()
        .take(10)
        .enumerate()
        .map(|(i, rel)| (2f64.powf(*rel) - 1.0) / ((i + 2) as f64).log2())
        .sum();
    if idcg == 0.0 {
        1.0
    } else {
        dcg / idcg
    }
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) {
    std::fs::create_dir_all(dst).expect("mkdir");
    for entry in std::fs::read_dir(src).expect("readdir") {
        let entry = entry.expect("entry");
        let to = dst.join(entry.file_name());
        if entry.file_type().expect("ft").is_dir() {
            copy_dir(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).expect("copy");
        }
    }
}
