use crate::query::fusion::apply_scope_prior_scaled;

// Scaled scope prior: multiplicative 5% keeps the prior a tiebreak-scale
// nudge — it can reorder near-ties but never outvotes a second independent
// route the way the legacy flat +0.05 did (3x a #1 RRF hit at K=60).

fn candidate_at(id: &str, rank: usize) -> crate::query::fusion::RecallCandidate {
    let mut c = crate::query::fusion::RecallCandidate {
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
            relative_path: "src/guidance/src/x.rs".to_string(),
            ..Default::default()
        },
        sources: Vec::new(),
        recall: Vec::new(),
        evidence: Vec::new(),
        score: crate::search_types::RrfScore::new(0.0),
        rank: 0,
        forced: false,
    };
    c.recall.push(crate::search_types::SearchRecallTrace {
        path: crate::search_types::RecallPath::Fts,
        route_id: Some("fts".to_string()),
        query: Some("q".to_string()),
        found: true,
        forced: None,
        rank: Some(rank),
        score: Some(1.0),
        reason: None,
    });
    c.score = crate::search_types::RrfScore::new(
        crate::query::rrf::score_postings(
            vec![(id.to_string(), rank)],
            crate::search_constants::RRF_K,
        )
        .get(id)
        .copied()
        .unwrap_or(0.0),
    );
    c
}

#[test]
fn scaled_prior_preserves_double_route_over_single() {
    // `a`: single #1 hit, in-scope. `b`: #1 + #2 across two routes, out of scope.
    let mut a = candidate_at("a", 1);
    a.file.relative_path = "src/guidance/src/a.rs".to_string();
    let mut b = candidate_at("b", 1);
    b.file.relative_path = "src/other/b.rs".to_string();
    b.recall.push(crate::search_types::SearchRecallTrace {
        path: crate::search_types::RecallPath::Vector,
        route_id: Some("vector".to_string()),
        query: Some("q".to_string()),
        found: true,
        forced: None,
        rank: Some(2),
        score: Some(0.9),
        reason: None,
    });
    b.score = crate::search_types::RrfScore::new(
        crate::query::rrf::score_postings(
            vec![("b".to_string(), 1), ("b".to_string(), 2)],
            crate::search_constants::RRF_K,
        )
        .get("b")
        .copied()
        .unwrap_or(0.0),
    );
    let ranked = apply_scope_prior_scaled(vec![a, b], Some("guidance-core"));
    assert_eq!(ranked[0].id, "b", "two routes still outvote one + prior");
}

#[test]
fn scaled_prior_breaks_near_ties() {
    let mut a = candidate_at("a", 1);
    a.file.relative_path = "src/guidance/src/a.rs".to_string();
    let mut b = candidate_at("b", 1);
    b.file.relative_path = "src/other/b.rs".to_string();
    let ranked = apply_scope_prior_scaled(vec![a, b], Some("guidance-core"));
    assert_eq!(ranked[0].id, "a", "in-scope wins the tie");
}
