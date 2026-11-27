//! ANN tie-break calibration: for identifier/literal battery
//! queries that serve exact-name ties, does the higher ANN score
//! pick the golden-relevant file? Reports tie count, agreement
//! rate, and the score-delta distribution the reorder gate would
//! need. Reports only; the enable decision lands in
//! `bench/DECISIONS.md`, never here.

use crate::query::db_storage::GuidanceDbStorage;
use crate::query::hybrid::plan_from_query;
use crate::query::planner::QueryPlanner;
use crate::query::recall::{
    RecallPolicy, SearchMode, run_recall_with_policy, score_tie_break, tie_group,
};
use crate::query::search_db::GuidanceSearchDb;

#[ignore = "calibration: needs GUIDANCE_CALIBRATION_DB (built index) + live embed backend; run explicitly, never in smoke"]
#[test]
fn tie_break_calibration_reports_ann_agreement() {
    let Some(db_path) = std::env::var("GUIDANCE_CALIBRATION_DB").ok() else {
        eprintln!("tie_break_calibration: GUIDANCE_CALIBRATION_DB unset — skipping");
        return;
    };
    let goldens_path = std::env::var("GUIDANCE_GOLDENS")
        .unwrap_or_else(|_| "../../bench/goldens/guidance-dev.jsonl".to_string());
    let goldens = guidance_bench::GoldenQuery::load_jsonl(std::path::Path::new(&goldens_path))
        .expect("load goldens");
    let queries: Vec<_> = guidance_bench::filter_goldens(&goldens, "tune", "diag")
        .into_iter()
        .filter(|q| q.class == "identifier" || q.class == "literal")
        .collect();
    let db = GuidanceSearchDb::open(std::path::Path::new(&db_path)).expect("open index");
    let storage = GuidanceDbStorage::new(&db);
    let embed_url =
        std::env::var("GUIDANCE_EMBED_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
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
    let mut ties = 0usize;
    let mut agreed = 0usize;
    let mut deltas: Vec<f64> = Vec::new();
    for golden in &queries {
        let planned = QueryPlanner::plan(&golden.query, false);
        let plan = plan_from_query(&golden.query, &planned, 10);
        let policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
        let output = run_recall_with_policy(&plan, &storage, Some(embedder.as_ref()), None, policy)
            .expect("recall");
        let query_text_of_plan = plan
            .routes
            .first()
            .map(|route| route.query.clone())
            .unwrap_or_default();
        let Some((query_text, ids)) = tie_group(&query_text_of_plan, &output.hits) else {
            continue;
        };
        ties += 1;
        let filter = crate::search_types::StorageFilter::default();
        let scores = score_tie_break(embedder.as_ref(), &storage, &filter, &query_text, &ids);
        if scores.len() < 2 {
            eprintln!(
                "{}: tie of {} with {} scores (partial coverage)",
                golden.id,
                ids.len(),
                scores.len()
            );
            continue;
        }
        let top = scores
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("nonempty");
        let second = scores
            .iter()
            .filter(|(id, _)| id != &top.0)
            .map(|(_, score)| *score)
            .fold(f64::NEG_INFINITY, f64::max);
        deltas.push(top.1 - second);
        // Golden file paths vs the ANN-top entity's file.
        let top_file = output
            .hits
            .iter()
            .find(|hit| hit.entity.id == top.0)
            .map(|hit| hit.file.relative_path.clone())
            .unwrap_or_default();
        let relevant: Vec<&str> = golden
            .relevant
            .iter()
            .map(|doc| doc.path.as_str())
            .collect();
        let hit = relevant.contains(&top_file.as_str());
        if hit {
            agreed += 1;
        }
        eprintln!(
            "{}: tie={} ann_top={} golden_hit={} delta={:.4}",
            golden.id,
            ids.len(),
            top_file,
            hit,
            top.1 - second
        );
    }
    deltas.sort_by(f64::total_cmp);
    let median = deltas.get(deltas.len() / 2).copied().unwrap_or(0.0);
    eprintln!("ties={ties} agreement={agreed}/{ties} median_delta={median:.4}");
}
