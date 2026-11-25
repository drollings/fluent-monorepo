//! Real-distribution HNSW probe for fragment adoption (H-59a).
//!
//! Included via `#[path]` forwarder from `search_db/mod.rs`. Hermetic
//! except for one env-gated input: `GUIDANCE_SCRATCH_DB` must point at
//! a scratch `.guidance.db` COPY (never the live file — the probe
//! opens read-only, but copies are cheap insurance). Absent env var =
//! test passes vacuously. `#[ignore]`: 28k-point builds take seconds;
//! run explicitly when adoption evidence is needed.
//!
//! What it prints (measurement only, asserts nothing about absolute
//! values): build wall time, per-query HNSW vs brute-force wall times,
//! recall@k of HNSW vs exact q8-brute ground truth on real 768-dim
//! corpus vectors (self + jittered probes). One hard assert stays:
//! every HNSW top-k id must resolve to a real fragment (no dangling
//! d_ids) — the mapping invariant adoption depends on.

use std::collections::HashSet;

use search_vector::hnsw::HnswIndex;
use search_vector::math::{knn_brute_force_q8, QuantizedEmbedding};

fn scratch_db() -> Option<String> {
    std::env::var("GUIDANCE_SCRATCH_DB").ok()
}

#[ignore = "needs GUIDANCE_SCRATCH_DB pointing at a scratch DB copy; run explicitly"]
#[test]
fn fragment_hnsw_real_distribution_probe() {
    let Some(path) = scratch_db() else {
        return;
    };
    let conn =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open scratch copy read-only");
    let mut stmt = conn
        .prepare(
            "SELECT id, embedding_q8 FROM fragments WHERE embedding_q8 IS NOT NULL ORDER BY rowid",
        )
        .expect("probe sql");
    let rows: Vec<(String, Vec<u8>)> = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })
        .expect("probe rows")
        .filter_map(Result::ok)
        .collect();
    assert!(!rows.is_empty(), "probe corpus must be non-empty");
    let q8: Vec<QuantizedEmbedding> = rows
        .iter()
        .filter_map(|(_, blob)| search_vector::math::quantized_from_bytes(blob))
        .collect();
    assert_eq!(q8.len(), rows.len(), "all probe blobs decode");
    let t0 = std::time::Instant::now();
    let index = HnswIndex::new();
    for (i, emb) in q8.iter().enumerate() {
        index.insert(i as i64, &emb.to_f32());
    }
    let build_dt = t0.elapsed();
    assert_eq!(index.len(), rows.len());

    let k = 10;
    let mut state = 0x5EEDu64;
    let mut lcg = || {
        state = state
            .wrapping_mul(6364136213846793005)
            .wrapping_add(1442695040888963407);
        ((state >> 33) as f32) / (u32::MAX as f32) - 0.5
    };
    // 25 self probes + 25 jittered (near-duplicate) probes.
    let mut agreement = 0.0;
    let mut hnsw_ns = 0u128;
    let mut brute_ns = 0u128;
    for i in 0..50 {
        let base = &q8[(i * 97) % q8.len()];
        let probe: QuantizedEmbedding = if i % 2 == 0 {
            base.clone()
        } else {
            let jittered: Vec<f32> = base.to_f32().iter().map(|v| v + lcg() * 0.01).collect();
            QuantizedEmbedding::from_f32(&jittered)
        };
        let t = std::time::Instant::now();
        let approx: Vec<usize> = index
            .search(&probe.to_f32(), k)
            .into_iter()
            .map(|(d, _)| d)
            .collect();
        hnsw_ns += t.elapsed().as_nanos();
        for d in &approx {
            assert!(*d < rows.len(), "no dangling d_ids");
        }
        let t = std::time::Instant::now();
        let truth: HashSet<usize> = knn_brute_force_q8(&probe, q8.iter().enumerate(), k)
            .into_iter()
            .map(|(j, _)| j)
            .collect();
        brute_ns += t.elapsed().as_nanos();
        agreement += approx.iter().filter(|d| truth.contains(d)).count() as f64 / k as f64;
    }
    eprintln!(
        "fragment-hnsw-probe n={} dims=768 build={:?} hnsw/query={:.1}us brute/query={:.1}us recall@{}={:.3}",
        rows.len(),
        build_dt,
        hnsw_ns as f64 / 50.0 / 1000.0,
        brute_ns as f64 / 50.0 / 1000.0,
        k,
        agreement / 50.0,
    );
}
