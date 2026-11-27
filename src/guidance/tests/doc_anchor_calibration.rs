//! Anchor-threshold calibration: doc-plane precision/recall for
//! strict off vs on over the doc-prose battery on a built index,
//! plus near-miss controls. Reports only; the enable decision
//! lands in `bench/DECISIONS.md`, never here.

use crate::query::search_db::GuidanceSearchDb;
use crate::read::planes::docs::{DocAnchorPolicy, retrieve_doc_sections_anchored};
use crate::read::vocabulary::subject_anchor;

fn known_crates() -> Vec<String> {
    // Crate names are the exact-match vocabulary; anything else
    // falls to the free-term shadow path under test.
    vec![
        "guidance".to_string(),
        "fluent-wvr".to_string(),
        "fluent-concurrency".to_string(),
        "dag".to_string(),
        "router".to_string(),
    ]
}

#[ignore = "calibration: needs GUIDANCE_CALIBRATION_DB (built index) + goldens; run explicitly, never in smoke"]
#[test]
fn anchor_threshold_sweep_reports_doc_plane_precision_recall() {
    let Some(db_path) = std::env::var("GUIDANCE_CALIBRATION_DB").ok() else {
        eprintln!("anchor_threshold_sweep: GUIDANCE_CALIBRATION_DB unset — skipping");
        return;
    };
    let goldens_path = std::env::var("GUIDANCE_GOLDENS")
        .unwrap_or_else(|_| "../../bench/goldens/guidance-dev.jsonl".to_string());
    let goldens = guidance_bench::GoldenQuery::load_jsonl(std::path::Path::new(&goldens_path))
        .expect("load goldens");
    let queries: Vec<_> = goldens
        .into_iter()
        .filter(|q| q.class == "doc-prose" && q.split == "tune")
        .collect();
    let db = GuidanceSearchDb::open(std::path::Path::new(&db_path)).expect("open index");
    // Workspace for live-section resolution: the index's own tree.
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    for strict in [false, true] {
        let policy = DocAnchorPolicy {
            strict_free_terms: strict,
        };
        let mut queries_hit = 0usize;
        let mut admitted_total = 0usize;
        let mut matching_total = 0usize;
        for golden in &queries {
            let anchor = subject_anchor(&golden.query, &known_crates());
            let (hits, excluded) = retrieve_doc_sections_anchored(
                &golden.query,
                Some(&workspace),
                &db,
                10,
                anchor.as_ref(),
                policy,
            );
            let wanted: Vec<&str> = golden
                .relevant
                .iter()
                .map(|doc| doc.path.as_str())
                .collect();
            let matching = hits
                .iter()
                .filter(|hit| wanted.contains(&hit.source_path.as_str()))
                .count();
            if matching > 0 {
                queries_hit += 1;
            }
            admitted_total += hits.len();
            matching_total += matching;
            eprintln!(
                "strict={strict} {} admitted={} matching={} excluded={} anchor_terms={:?}",
                golden.id,
                hits.len(),
                matching,
                excluded,
                anchor.as_ref().map(|a| &a.terms),
            );
        }
        let precision = matching_total as f64 / admitted_total.max(1) as f64;
        eprintln!(
            "strict={strict}: queries_hit={}/{} precision={:.3} ({}/{} sections)",
            queries_hit,
            queries.len(),
            precision,
            matching_total,
            admitted_total,
        );
    }
}
