//! File-cap calibration sweep: per-class nDCG@10 for K in
//! {off,1,2,3} over the dev battery on a built index, plus a control
//! invariance check (every K reproduces the cap-off abstention map).
//! Reports only; the K decision lands in `bench/DECISIONS.md`.

use crate::query::db_storage::GuidanceDbStorage;
use crate::query::hybrid::plan_from_query;
use crate::query::planner::QueryPlanner;
use crate::query::recall::{RecallPolicy, SearchMode, run_recall_with_policy};
use crate::query::search_db::GuidanceSearchDb;

fn ranked_paths(storage: &GuidanceDbStorage, query: &str, file_cap: Option<usize>) -> Vec<String> {
    let planned = QueryPlanner::plan(query, false);
    let plan = plan_from_query(query, &planned, 10);
    let mut policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    policy.file_cap = file_cap;
    let output = run_recall_with_policy(&plan, storage, None, None, policy).expect("recall");
    let mut ranked = Vec::new();
    for hit in &output.hits {
        let path = hit.file.relative_path.clone();
        if path.contains("doc/guidance/eval") || path.contains("src/guidance/corpora") {
            continue;
        }
        if !ranked.contains(&path) {
            ranked.push(path);
        }
    }
    ranked
}

#[ignore = "calibration: needs GUIDANCE_CALIBRATION_DB (built index) + goldens; run explicitly, never in smoke"]
#[test]
fn file_cap_sweep_reports_per_class_ndcg() {
    let Some(db_path) = std::env::var("GUIDANCE_CALIBRATION_DB").ok() else {
        eprintln!("file_cap_sweep: GUIDANCE_CALIBRATION_DB unset — skipping");
        return;
    };
    let goldens_path = std::env::var("GUIDANCE_GOLDENS")
        .unwrap_or_else(|_| "../../bench/goldens/guidance-dev.jsonl".to_string());
    let goldens = guidance_bench::GoldenQuery::load_jsonl(std::path::Path::new(&goldens_path))
        .expect("load goldens");
    let queries = guidance_bench::filter_goldens(&goldens, "tune", "diag");
    let db = GuidanceSearchDb::open(std::path::Path::new(&db_path)).expect("open index");
    let storage = GuidanceDbStorage::new(&db);
    // Baseline abstention per control (cap off): the cap runs after
    // fusion, so it can neither create hits from emptiness nor empty
    // a non-empty set — every K must reproduce this map exactly.
    let mut baseline_abstained: std::collections::BTreeMap<String, bool> =
        std::collections::BTreeMap::new();
    for file_cap in [None, Some(1), Some(2), Some(3)] {
        let mut per_class: std::collections::BTreeMap<String, (f64, usize)> =
            std::collections::BTreeMap::new();
        let mut controls_abstained = 0usize;
        let mut controls_total = 0usize;
        for golden in &queries {
            let ranked = ranked_paths(&storage, &golden.query, file_cap);
            if golden.control {
                controls_total += 1;
                let abstained = ranked.is_empty();
                if file_cap.is_none() {
                    baseline_abstained.insert(golden.id.clone(), abstained);
                } else {
                    assert_eq!(
                        Some(&abstained),
                        baseline_abstained.get(&golden.id),
                        "control {} changed abstention under cap {:?}: {:?}",
                        golden.id,
                        file_cap,
                        ranked
                    );
                }
                if abstained {
                    controls_abstained += 1;
                }
                continue;
            }
            let relevant: Vec<(String, u32)> = golden
                .relevant
                .iter()
                .map(|doc| (doc.path.clone(), doc.grade))
                .collect();
            let metrics = guidance_bench::rank_metrics(&ranked, &relevant);
            let entry = per_class.entry(golden.class.clone()).or_insert((0.0, 0));
            entry.0 += metrics.ndcg_at_10;
            entry.1 += 1;
        }
        eprintln!("cap {file_cap:?}: controls {controls_abstained}/{controls_total} abstained");
        for (class, (sum, n)) in &per_class {
            eprintln!(
                "cap {file_cap:?}: {class:<12} n={n:<4} ndcg={:.4}",
                sum / *n as f64
            );
        }
    }
}
