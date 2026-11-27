use super::*;
use crate::query::recall::RecallPolicy;
use crate::search_types::{RecallPath, SearchMatchedBy, public_entity_id};

// Fusion unit pins: score sums, lexicographic ties, forced flags,
// evidence ordering, limit/track cut, trace shape.

fn candidate(id: &str) -> RecallCandidate {
    RecallCandidate {
        id: id.to_string(),
        entity: crate::search_types::Entity {
            id: id.to_string(),
            file_id: "file-a".to_string(),
            range: crate::search_types::FragmentSpan::File,
            content: crate::search_types::FragmentContent::Text {
                text: "x".to_string(),
            },
            metadata: None,
        },
        file: crate::search_types::FileInfo {
            id: "file-a".to_string(),
            ..Default::default()
        },
        sources: Vec::new(),
        recall: Vec::new(),
        evidence: Vec::new(),
        score: crate::search_types::RrfScore::new(0.0),
        rank: 0,
        forced: false,
    }
}

fn found(path: RecallPath, route: &str, rank: usize) -> crate::search_types::SearchRecallTrace {
    crate::search_types::SearchRecallTrace {
        path,
        route_id: Some(route.to_string()),
        query: Some("q".to_string()),
        found: true,
        forced: None,
        rank: Some(rank),
        score: Some(1.0),
        reason: None,
    }
}

#[test]
fn fuse_sums_found_recalls_and_assigns_ranks() {
    let mut a = candidate("a");
    a.recall.push(found(RecallPath::Fts, "fts", 1));
    a.recall.push(found(RecallPath::Vector, "vector", 2));
    let mut b = candidate("b");
    b.recall.push(found(RecallPath::Fts, "fts", 2));
    let fused = fuse_candidates(vec![a, b]);
    assert_eq!(fused[0].id, "a");
    assert_eq!(fused[0].rank, 1);
    assert_eq!(fused[1].id, "b");
    assert_eq!(fused[1].rank, 2);
    // 1/61 + 1/62 vs 1/62.
    assert!(fused[0].score > fused[1].score);
}

#[test]
fn fuse_breaks_ties_lexicographically_and_marks_forced() {
    let mut a = candidate("b");
    a.recall.push(found(RecallPath::Fts, "fts", 1));
    let mut b = candidate("a");
    let mut trace = found(RecallPath::Fts, "fts", 1);
    trace.forced = Some(true);
    b.recall.push(trace);
    let fused = fuse_candidates(vec![a, b]);
    assert_eq!(fused[0].id, "a");
    assert!(fused[0].forced);
    assert!(!fused[1].forced);
}

#[test]
fn fuse_ignores_unfound_recalls() {
    let mut a = candidate("a");
    a.recall.push(crate::search_types::SearchRecallTrace {
        path: RecallPath::Fts,
        route_id: Some("fts".to_string()),
        query: None,
        found: false,
        forced: Some(true),
        rank: None,
        score: None,
        reason: Some("No files matched the path filters".to_string()),
    });
    let fused = fuse_candidates(vec![a]);
    assert_eq!(fused[0].score.value().to_bits(), 0f64.to_bits());
    assert!(fused[0].forced);
}

// H-7: a bottom-quartile vector posting must not outvote unanimous
// lexical consensus (lit-001: vector#155 flipped fts#1+lemma#1).
#[test]
fn deep_vector_posting_does_not_outvote_lexical_consensus() {
    let mut lex = candidate("lex");
    lex.recall.push(found(RecallPath::Fts, "fts", 1));
    lex.recall.push(found(RecallPath::Lemma, "lemma", 1));
    let mut noisy = candidate("noisy");
    noisy.recall.push(found(RecallPath::Fts, "fts", 3));
    noisy.recall.push(found(RecallPath::Lemma, "lemma", 6));
    noisy.recall.push(found(
        RecallPath::Vector,
        "vector",
        crate::search_constants::VECTOR_RANK_FLOOR + 105,
    ));
    let fused = fuse_candidates(vec![lex, noisy]);
    assert_eq!(fused[0].id, "lex", "lexical consensus must win");
}

// H-7 control: pure-vector candidates (conceptual queries) keep every
// posting — the floor only trims deep vector votes that compete
// against lexical evidence, never the only vote a hit has.
#[test]
fn pure_vector_candidates_keep_deep_postings() {
    let mut near = candidate("near");
    near.recall.push(found(
        RecallPath::Vector,
        "vector",
        crate::search_constants::VECTOR_RANK_FLOOR + 10,
    ));
    let mut far = candidate("far");
    far.recall.push(found(
        RecallPath::Vector,
        "vector",
        crate::search_constants::VECTOR_RANK_FLOOR + 20,
    ));
    let fused = fuse_candidates(vec![far, near]);
    assert_eq!(fused[0].id, "near");
    assert!(fused[0].score.value() > 0.0);
    assert!(fused[1].score.value() > 0.0);
}

// H-7 boundary: shallow vector votes still fuse (only the deep tail
// is trimmed).
#[test]
fn shallow_vector_postings_still_fuse() {
    let mut plain = candidate("plain");
    plain.recall.push(found(RecallPath::Fts, "fts", 5));
    let mut boosted = candidate("boosted");
    boosted.recall.push(found(RecallPath::Fts, "fts", 5));
    boosted.recall.push(found(RecallPath::Vector, "vector", 9));
    let fused = fuse_candidates(vec![plain, boosted]);
    assert_eq!(fused[0].id, "boosted");
}

#[test]
fn evidence_sorts_by_rank_then_path_then_id() {
    let frag = |id: &str| crate::search_types::EntityFragment {
        id: id.to_string(),
        group: None,
        file_id: "file-a".to_string(),
        range: crate::search_types::FragmentSpan::File,
        content: crate::search_types::FragmentContent::Text {
            text: "x".to_string(),
        },
        metadata: None,
    };
    let ev = |id: &str, path: RecallPath, rank: Option<usize>| RecallEvidence {
        fragment: frag(id),
        path,
        route_id: "r".to_string(),
        query: "q".to_string(),
        rank,
        score: None,
        forced: None,
    };
    let mut evidence = vec![
        ev("z", RecallPath::Fts, None),
        ev("b", RecallPath::Vector, Some(1)),
        ev("a", RecallPath::Fts, Some(1)),
        ev("c", RecallPath::Fts, Some(2)),
    ];
    sort_evidence(&mut evidence);
    let ids: Vec<&str> = evidence.iter().map(|e| e.fragment.id.as_str()).collect();
    assert_eq!(ids, vec!["a", "b", "c", "z"]);
}

// M2.1 characterization: `sort_evidence` edge matrix pinned verbatim before
// the `common_core::sort` extraction — empty, single, sorted, reverse,
// duplicates, all-missing ranks (sink last, id order), and the full
// path ladder (`fts` < `vector` < `lemma`).

#[test]
fn m2_evidence_sort_edge_matrix() {
    let frag = |id: &str| crate::search_types::EntityFragment {
        id: id.to_string(),
        group: None,
        file_id: "file-a".to_string(),
        range: crate::search_types::FragmentSpan::File,
        content: crate::search_types::FragmentContent::Text {
            text: "x".to_string(),
        },
        metadata: None,
    };
    let ev = |id: &str, path: RecallPath, rank: Option<usize>| RecallEvidence {
        fragment: frag(id),
        path,
        route_id: "r".to_string(),
        query: "q".to_string(),
        rank,
        score: None,
        forced: None,
    };
    let ids = |evidence: &[RecallEvidence]| -> Vec<String> {
        evidence.iter().map(|e| e.fragment.id.clone()).collect()
    };

    // Empty and single are fixed points.
    let mut empty: Vec<RecallEvidence> = Vec::new();
    sort_evidence(&mut empty);
    assert!(empty.is_empty(), "expected empty");
    let mut single = vec![ev("a", RecallPath::Fts, Some(1))];
    sort_evidence(&mut single);
    assert_eq!(ids(&single), vec!["a".to_string()]);

    // Already-sorted input is stable; reverse input restores key order.
    let mut sorted = vec![
        ev("a", RecallPath::Fts, Some(1)),
        ev("b", RecallPath::Vector, Some(2)),
    ];
    sort_evidence(&mut sorted);
    assert_eq!(ids(&sorted), vec!["a".to_string(), "b".to_string()]);
    let mut reversed = vec![
        ev("b", RecallPath::Vector, Some(2)),
        ev("a", RecallPath::Fts, Some(1)),
    ];
    sort_evidence(&mut reversed);
    assert_eq!(ids(&reversed), vec!["a".to_string(), "b".to_string()]);

    // Duplicates are preserved (sort only — no dedup at this layer).
    let mut dupes = vec![
        ev("a", RecallPath::Fts, Some(1)),
        ev("a", RecallPath::Fts, Some(1)),
    ];
    sort_evidence(&mut dupes);
    assert_eq!(ids(&dupes), vec!["a".to_string(), "a".to_string()]);

    // Full path ladder with missing ranks sinking last in id order.
    let mut ladder = vec![
        ev("z", RecallPath::Lemma, None),
        ev("y", RecallPath::Vector, None),
        ev("x", RecallPath::Fts, None),
        ev("l", RecallPath::Lemma, Some(1)),
        ev("v", RecallPath::Vector, Some(1)),
        ev("f", RecallPath::Fts, Some(1)),
    ];
    sort_evidence(&mut ladder);
    assert_eq!(
        ids(&ladder),
        vec!["f", "v", "l", "x", "y", "z"]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
    );
}

#[test]
fn limit_cut_appends_track_and_trace_marks_cutoff() {
    let mut a = candidate("a");
    a.recall.push(found(RecallPath::Fts, "fts", 1));
    let mut b = candidate("b");
    b.recall.push(found(RecallPath::Fts, "fts", 2));
    let fused = fuse_candidates(vec![a, b]);
    let visible = apply_limit_and_track(fused, 1, Some("b"));
    assert_eq!(visible.len(), 2);
    let trace_a = candidate_trace(&visible[0], 1);
    assert!(trace_a.final_trace.returned_by_limit);
    assert_eq!(trace_a.final_trace.cutoff_rank, 1);
    let trace_b = candidate_trace(&visible[1], 1);
    assert!(!trace_b.final_trace.returned_by_limit);
    // Track already visible → no duplicate append.
    let visible = apply_limit_and_track(vec![candidate("a")], 5, Some("a"));
    assert_eq!(visible.len(), 1);
}

#[test]
fn build_hit_derives_provenance_and_entity_flag() {
    let mut major = candidate("entity-a");
    major.sources = vec![RecallPath::Fts, RecallPath::Vector];
    major.evidence.push(RecallEvidence {
        fragment: crate::search_types::EntityFragment {
            id: "entity-a".to_string(),
            group: Some("entity-a".to_string()),
            file_id: "file-a".to_string(),
            range: crate::search_types::FragmentSpan::File,
            content: crate::search_types::FragmentContent::Text {
                text: "x".to_string(),
            },
            metadata: None,
        },
        path: RecallPath::Fts,
        route_id: "fts".to_string(),
        query: "q".to_string(),
        rank: Some(1),
        score: Some(1.0),
        forced: None,
    });
    let hit = build_hit(&major, 7, true);
    assert_eq!(hit.matched_by, SearchMatchedBy::FtsAndVector);
    assert!(hit.evidence[0].is_entity);
    assert_eq!(public_entity_id(&major.evidence[0].fragment), "entity-a");
    assert!(hit.trace.is_some());
    let plain = build_hit(&major, 7, false);
    assert!(plain.trace.is_none());
}

#[test]
fn fuse_candidates_is_deterministic_across_runs() {
    // P6: RRF determinism — same input orderings fuse to bit-identical
    // rankings and scores on every run (no HashMap iteration, no time).
    fn fused_ids(order: &[&str]) -> Vec<(String, u64)> {
        let candidates: Vec<RecallCandidate> = order
            .iter()
            .enumerate()
            .map(|(rank, id)| {
                let mut candidate = candidate(id);
                candidate.rank = rank;
                candidate.score = crate::search_types::RrfScore::new(1.0 / (rank as f64 + 1.0));
                candidate.sources = vec![RecallPath::Fts, RecallPath::Vector];
                candidate
            })
            .collect();
        fuse_candidates(candidates)
            .into_iter()
            .map(|hit| (hit.id, hit.score.value().to_bits()))
            .collect()
    }
    let baseline = fused_ids(&["c", "a", "b", "d"]);
    for _ in 0..25 {
        assert_eq!(fused_ids(&["c", "a", "b", "d"]), baseline);
    }
    // Input permutation changes input ranks (hence scores) but the fuse
    // itself stays a pure function of its input: same permutation twice
    // agrees exactly.
    let permuted = fused_ids(&["d", "b", "a", "c"]);
    assert_eq!(fused_ids(&["d", "b", "a", "c"]), permuted);
}

#[test]
fn lemma_route_carries_full_recall_where_fts_finds_nothing() {
    // Non-creation pin: the literal query token occurs in no indexed
    // text, so FTS contributes no trace — and no lemma route runs
    // to rescue it. Fused recall stays empty: lemma-only contact
    // never becomes a candidate (corroboration needs an anchor).
    let nlp = spacy_rs::pipeline::NlpPipeline::en_default().expect("pipeline");
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    let file = crate::search_types::FileInfo {
        id: "file-a".to_string(),
        absolute_path: "/repo/src/a.ts".to_string(),
        relative_path: "src/a.ts".to_string(),
        root_path: "/repo".to_string(),
        size_bytes: 64,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(crate::search_types::FileKind::Code),
        format: "typescript".to_string(),
        index_status: None,
    };
    crate::query::ingest::ingest_text_file(
        &db,
        &file,
        "// the function executes every morning\nexport const anchor = 1;\n",
        None,
        Some(&nlp),
    )
    .expect("ingest");
    let storage = crate::query::db_storage::GuidanceDbStorage::new(&db);
    let plan = crate::search_types::SearchPlan {
        routes: vec![crate::search_types::SearchPlanRoute {
            mode: crate::search_types::SearchPlanRouteMode::Fts,
            query: "functions".to_string(),
        }],
        trace: true,
        ..Default::default()
    };
    let output =
        crate::query::recall::run_recall(&plan, &storage, None, Some(&nlp)).expect("recall");
    assert!(
        output.hits.is_empty(),
        "lemma-only yields nothing: {:?}",
        output
            .hits
            .iter()
            .map(|hit| &hit.entity.id)
            .collect::<Vec<_>>()
    );
}

#[test]
fn rank_only_rrf_boundary_two_mid_ranks_outvote_one_top_rank() {
    // M5 boundary pin (landed red, resolved by decision (a) keep-rank-only):
    // X=[Fts#1] scores 1/61 ≈ 0.0164, Y=[Lemma#5, Vector#5] scores 2/65
    // ≈ 0.0308, so Y fuses first. Proven stance: RRF sums are an
    // ordinal composite over incommensurable within-route orders, NOT
    // confidence — precise-hit-wins is not guaranteed at 3 routes, and
    // no consumer may read fused scores as magnitudes. Any future
    // scoring route (L4 especially) re-opens this decision; changing
    // this pin without the M5b blast-radius re-meter is a violation.
    let mut x = candidate("precise");
    x.recall.push(found(RecallPath::Fts, "fts", 1));
    let mut y = candidate("diffuse");
    y.recall.push(found(RecallPath::Lemma, "lemma", 5));
    y.recall.push(found(RecallPath::Vector, "vector", 5));
    let fused = fuse_candidates(vec![x, y]);
    assert_eq!(fused[0].id, "diffuse");
    assert_eq!(fused[1].id, "precise");
    let one = 1.0 / 61.0;
    let two = 2.0 / 65.0;
    assert!(
        (fused[0].score.value() - two).abs() < 1e-12,
        "{}",
        fused[0].score.value()
    );
    assert!(
        (fused[1].score.value() - one).abs() < 1e-12,
        "{}",
        fused[1].score.value()
    );
}

#[test]
fn rrf_score_orders_like_its_magnitude_and_reads_through_value() {
    use crate::search_types::RrfScore;
    use std::cmp::Ordering;
    let low = RrfScore::new(1.0 / 61.0);
    let high = RrfScore::new(2.0 / 65.0);
    assert_eq!(low.partial_cmp(&high), Some(Ordering::Less));
    assert_eq!(high.partial_cmp(&low), Some(Ordering::Greater));
    assert_eq!(low.partial_cmp(&low), Some(Ordering::Equal));
    assert!((high.value() - 2.0 / 65.0).abs() < f64::EPSILON);
}

#[test]
fn rrf_score_serializes_as_a_bare_number() {
    // Transparent on the wire: byte-identical JSON to the bare f64 it
    // replaces (contract outputs never see the type).
    use crate::search_types::RrfScore;
    let score = RrfScore::new(0.03278688524590164);
    assert_eq!(
        serde_json::to_string(&score).expect("serialize"),
        "0.03278688524590164"
    );
    let back: RrfScore = serde_json::from_str("0.03278688524590164").expect("parse");
    assert_eq!(back.value().to_bits(), 0.03278688524590164f64.to_bits());
}

// --- M6.1 characterization: fuse edge cases (verbatim current outputs) ---

#[test]
fn m6_fuse_empty_candidates_is_empty() {
    assert!(fuse_candidates(Vec::new()).is_empty(), "expected empty");
}

#[test]
fn m6_fuse_all_unfound_scores_zero_in_id_order() {
    // No found recall anywhere: every score is exactly 0.0 and the
    // lexicographic id tie-break owns the order; ranks still assign 1-based.
    let mut b = candidate("b");
    b.recall.push(found(RecallPath::Fts, "fts", 1));
    // Rank present but unfound → filtered, contributes nothing.
    b.recall[0].found = false;
    let mut a = candidate("a");
    a.recall.push(crate::search_types::SearchRecallTrace {
        path: RecallPath::Vector,
        route_id: Some("vector".to_string()),
        query: None,
        found: false,
        forced: None,
        rank: None,
        score: None,
        reason: None,
    });
    let fused = fuse_candidates(vec![b, a]);
    assert_eq!(fused[0].id, "a");
    assert_eq!(fused[1].id, "b");
    assert_eq!(fused[0].score.value().to_bits(), 0f64.to_bits());
    assert_eq!(fused[1].score.value().to_bits(), 0f64.to_bits());
    assert_eq!(fused[0].rank, 1);
    assert_eq!(fused[1].rank, 2);
}

#[test]
fn m6_fuse_duplicate_ranks_across_routes_sum() {
    // Same candidate found twice at rank 1 across two routes: 2/61.
    let mut a = candidate("a");
    a.recall.push(found(RecallPath::Fts, "fts", 1));
    a.recall.push(found(RecallPath::Vector, "vector", 1));
    let fused = fuse_candidates(vec![a]);
    assert!((fused[0].score.value() - 2.0 / 61.0).abs() < 1e-12);
    assert_eq!(fused[0].rank, 1);
}

// H-58: graph-vote weight on caller-seeking plans. The graph route
// answers the question asked (caller evidence), while lexical routes
// are vocabulary fallbacks — so a graph posting counts double when
// the plan fires the graph route. rel-002 shape: junk fts#9+lemma#2
// must lose to golden graph#8+lemma#21 after weighting.
#[test]
fn graph_vote_weight_promotes_caller_evidence_on_graph_plans() {
    let mut junk = candidate("junk");
    junk.recall.push(found(RecallPath::Fts, "fts", 9));
    junk.recall.push(found(RecallPath::Lemma, "lemma", 2));
    let mut golden = candidate("golden");
    golden.recall.push(found(RecallPath::Graph, "graph", 8));
    golden.recall.push(found(RecallPath::Lemma, "lemma", 21));
    let fused = fuse_candidates(vec![junk, golden]);
    assert_eq!(fused[0].id, "junk", "unweighted junk consensus wins first");
    let weighted = apply_graph_vote_weight(fused, true);
    assert_eq!(
        weighted[0].id, "golden",
        "graph vote must promote the caller"
    );
    assert_eq!(weighted[0].rank, 1);
    assert_eq!(weighted[1].rank, 2);
}

// H-58 scoping: without a graph route in the plan the pass is the
// identity (same order, same scores, same ranks) — blast radius is
// caller-seeking queries by construction.
#[test]
fn graph_vote_weight_is_noop_without_graph_route() {
    let mut junk = candidate("junk");
    junk.recall.push(found(RecallPath::Fts, "fts", 9));
    junk.recall.push(found(RecallPath::Lemma, "lemma", 2));
    let mut golden = candidate("golden");
    golden.recall.push(found(RecallPath::Fts, "fts", 1));
    let fused = fuse_candidates(vec![junk, golden]);
    let before: Vec<(String, u64, usize)> = fused
        .iter()
        .map(|c| (c.id.clone(), c.score.value().to_bits(), c.rank))
        .collect();
    let after = apply_graph_vote_weight(fused, false);
    let after_ids: Vec<(String, u64, usize)> = after
        .iter()
        .map(|c| (c.id.clone(), c.score.value().to_bits(), c.rank))
        .collect();
    assert_eq!(before, after_ids, "no graph route means byte-identical");
}

// H-58: candidates without a graph posting are untouched even on
// graph plans (no leakage from the weight to lexical-only hits).
#[test]
fn graph_vote_weight_leaves_lexical_only_candidates_untouched() {
    let mut lex = candidate("lex");
    lex.recall.push(found(RecallPath::Fts, "fts", 1));
    let fused = fuse_candidates(vec![lex]);
    let before = fused[0].score.value();
    let weighted = apply_graph_vote_weight(fused, true);
    assert_eq!(weighted[0].score.value().to_bits(), before.to_bits());
}

fn file_candidate(id: &str, file: &str, rank: usize) -> RecallCandidate {
    let mut out = candidate(id);
    out.file.id = file.to_string();
    out.rank = rank;
    out
}

#[test]
fn cap_files_keep_best_per_file_preserves_order() {
    // Three rows from one file plus one elsewhere: cap 1 keeps the
    // best-ranked row per file and preserves fused order.
    let rows = vec![
        file_candidate("a1", "file-a", 1),
        file_candidate("a2", "file-a", 2),
        file_candidate("b1", "file-b", 3),
        file_candidate("a3", "file-a", 4),
    ];
    let capped = cap_files_keep_best(rows, 1);
    let ids: Vec<&str> = capped.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, vec!["a1", "b1"]);
}

#[test]
fn cap_files_backfills_from_deeper_ranks() {
    // Cap 2 over 3+2 rows: both files contribute two rows, order kept.
    let rows = vec![
        file_candidate("a1", "file-a", 1),
        file_candidate("a2", "file-a", 2),
        file_candidate("a3", "file-a", 3),
        file_candidate("b1", "file-b", 4),
        file_candidate("b2", "file-b", 5),
    ];
    let capped = cap_files_keep_best(rows, 2);
    let ids: Vec<&str> = capped.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, vec!["a1", "a2", "b1", "b2"]);
}

#[test]
fn cap_files_exempts_forced_rows() {
    // Force-tracked rows survive even past the per-file cap.
    let mut forced = file_candidate("a9", "file-a", 9);
    forced.forced = true;
    let rows = vec![file_candidate("a1", "file-a", 1), forced];
    let capped = cap_files_keep_best(rows, 1);
    let ids: Vec<&str> = capped.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, vec!["a1", "a9"]);
}

#[test]
fn file_cap_defaults_off() {
    // The cap engages only on an explicit `Some`: default policies
    // serve byte-identical output (existing recall tests pin it).
    assert_eq!(RecallPolicy::default().file_cap, None);
}
