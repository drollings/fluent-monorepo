use super::*;

fn dump(pairs: &[(&str, i64)]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (k, v) in pairs {
        map.insert(k.to_string(), serde_json::json!(*v));
    }
    serde_json::Value::Object(map)
}

#[test]
fn identical_dumps_are_equivalent() {
    let report = check_dump_equivalence(&dump(&[("a", 1)]), &dump(&[("a", 1)]));
    assert!(report.equivalent);
    assert!(report.divergences.is_empty());
}

#[test]
fn drifted_content_is_flagged() {
    let report = check_dump_equivalence(&dump(&[("a", 1)]), &dump(&[("a", 2)]));
    assert!(!report.equivalent);
}

#[test]
fn identical_probes_pass_with_epsilon() {
    let mk = || {
        vec![ProbeRanking {
            query_id: "q".to_string(),
            route: "fts".to_string(),
            ranked_ids: vec!["a".to_string()],
            scores: vec![0.0164],
        }]
    };
    let mut noisy = mk();
    noisy[0].scores[0] += 1e-6;
    let report = check_probe_equivalence(&mk(), &noisy);
    assert!(report.equivalent);
}

#[test]
fn rank_reorder_fails() {
    let a = vec![ProbeRanking {
        query_id: "q".to_string(),
        route: "fts".to_string(),
        ranked_ids: vec!["a".to_string(), "b".to_string()],
        scores: vec![0.5, 0.4],
    }];
    let b = vec![ProbeRanking {
        query_id: "q".to_string(),
        route: "fts".to_string(),
        ranked_ids: vec!["b".to_string(), "a".to_string()],
        scores: vec![0.4, 0.5],
    }];
    assert!(!check_probe_equivalence(&a, &b).equivalent);
}
