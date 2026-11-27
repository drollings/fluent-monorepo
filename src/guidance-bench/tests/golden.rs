use super::*;

#[test]
fn parses_seed_goldens() {
    let text = include_str!("../../../bench/goldens/guidance-dev.jsonl");
    let mut count = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let q = GoldenQuery::parse_line(line).expect("golden line parses");
        assert!(!q.id.is_empty());
        assert!(!q.query.is_empty());
        count += 1;
    }
    assert!(count >= 6, "seed set has {count} queries");
}

#[test]
fn rejects_malformed_golden() {
    assert!(GoldenQuery::parse_line(r#"{"id":"x"}"#).is_err());
}

#[test]
fn tier_defaults_to_diag_when_absent() {
    // Backward compatible: existing golden rows carry no tier and
    // read as tunable. Only an explicit `"tier": "confirm"` seals.
    let q = GoldenQuery::parse_line(
        r#"{"id":"ident-001","query":"where is x defined","class":"identifier","kb":"m","kb_kind":"code","split":"tune"}"#,
    )
    .expect("parses");
    assert_eq!(q.tier, "diag");
    let sealed = GoldenQuery::parse_line(
        r#"{"id":"ident-009","query":"where is y defined","class":"identifier","kb":"m","kb_kind":"code","split":"tune","tier":"confirm"}"#,
    )
    .expect("parses");
    assert_eq!(sealed.tier, "confirm");
}

#[test]
fn golden_hygiene_queries_absent_from_shipped_code() {
    // ALT-10(a): golden query text must never leak into shipped
    // index/retrieval code. Scoped: tests/ inputs excluded (they
    // drive the queries by design); single-token non-control
    // queries excluded (they name real symbols); literal-class
    // queries excluded (error strings live in code by definition
    // — H-36 lit-002 proved the exemption). Multi-word
    // non-literal queries and controls must be absent everywhere.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../bench/goldens/guidance-dev.jsonl");
    let goldens = GoldenQuery::load_jsonl(&path).expect("goldens load");
    let queries: Vec<&str> = goldens
        .iter()
        .filter(|q| (q.query.contains(' ') && q.class != "literal") || q.control)
        .map(|q| q.query.as_str())
        .collect();
    assert!(!queries.is_empty(), "lint covers at least one query");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
    let mut hits = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("src walk") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "tests") {
                    continue;
                }
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let content = std::fs::read_to_string(&path).expect("read rs");
                for query in &queries {
                    if content.contains(query) {
                        hits.push(format!("{} contains {query:?}", path.display()));
                    }
                }
            }
        }
    }
    assert!(
        hits.is_empty(),
        "golden-text leak into shipped code:\n{}",
        hits.join("\n")
    );
}

fn tune_goldens() -> Vec<GoldenQuery> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../bench/goldens/guidance-dev.jsonl");
    GoldenQuery::load_jsonl(&path).expect("tune goldens load")
}

fn confirm_goldens() -> Vec<GoldenQuery> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../bench/goldens/guidance-confirm.jsonl");
    GoldenQuery::load_jsonl(&path).expect("confirm goldens load")
}

/// Battery scale floor: per-class minimums over the tune set, so no
/// single query flips a class verdict. The MDE design target
/// (≈0.05 at 80% power) assumes this order of magnitude.
#[test]
fn tune_battery_meets_per_class_minimums() {
    use std::collections::HashMap;
    let goldens = tune_goldens();
    let mut per_class: HashMap<&str, usize> = HashMap::new();
    for q in &goldens {
        *per_class.entry(q.class.as_str()).or_default() += 1;
    }
    for (class, minimum) in [
        ("identifier", 40),
        ("literal", 20),
        ("relational", 20),
        ("concept", 20),
        ("doc-prose", 10),
    ] {
        let count = per_class.get(class).copied().unwrap_or(0);
        assert!(
            count >= minimum,
            "class {class} has {count}, need {minimum}"
        );
    }
    let controls = goldens.iter().filter(|q| q.control).count();
    assert!(
        controls >= 10,
        "need >=10 must-abstain controls, have {controls}"
    );
    assert!(
        goldens.len() >= 150,
        "tune battery has {}, need >=150",
        goldens.len()
    );
}

/// Split discipline: the tune file carries tune rows only; the
/// confirm file carries sealed heldout rows only; id sets and query
/// texts are disjoint across the split.
#[test]
fn split_integrity_holds_across_tune_and_confirm() {
    let tune = tune_goldens();
    let confirm = confirm_goldens();
    assert!(!confirm.is_empty(), "confirm split must exist");
    assert!(
        confirm.len() >= 30,
        "confirm has {}, need >=30",
        confirm.len()
    );
    for q in &tune {
        assert_eq!(
            q.split, "tune",
            "tune file carries only tune rows: {}",
            q.id
        );
    }
    for q in &confirm {
        assert_eq!(q.split, "heldout", "confirm rows are heldout: {}", q.id);
        assert_eq!(q.tier, "confirm", "confirm rows are sealed: {}", q.id);
    }
    let tune_ids: std::collections::HashSet<&str> = tune.iter().map(|q| q.id.as_str()).collect();
    let tune_queries: std::collections::HashSet<&str> =
        tune.iter().map(|q| q.query.as_str()).collect();
    for q in &confirm {
        assert!(
            !tune_ids.contains(q.id.as_str()),
            "id shared across split: {}",
            q.id
        );
        assert!(
            !tune_queries.contains(q.query.as_str()),
            "query text shared across split: {}",
            q.id
        );
    }
}

/// Paraphrase probes reference tune goldens only, never collide with
/// golden ids, and cover enough sources to read spread.
#[test]
fn paraphrase_file_references_tune_goldens_only() {
    use crate::paraphrase::ParaphraseCase;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../bench/goldens/guidance-paraphrase.jsonl");
    let text = std::fs::read_to_string(&path).expect("paraphrase file loads");
    let cases: Vec<ParaphraseCase> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(ParaphraseCase::parse_line)
        .collect::<Result<_, _>>()
        .expect("paraphrase lines parse");
    let tune = tune_goldens();
    let tune_ids: std::collections::HashSet<&str> = tune.iter().map(|q| q.id.as_str()).collect();
    let mut per_source: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for case in &cases {
        assert!(
            tune_ids.contains(case.source_id.as_str()),
            "paraphrase {} references non-tune golden {}",
            case.id,
            case.source_id
        );
        assert!(
            !tune_ids.contains(case.id.as_str()),
            "paraphrase id collides with a golden id: {}",
            case.id
        );
        *per_source.entry(case.source_id.as_str()).or_default() += 1;
    }
    assert!(
        per_source.len() >= 30,
        "need >=30 paraphrased sources, have {}",
        per_source.len()
    );
    let with_pairs = per_source.values().filter(|&&n| n >= 2).count();
    assert!(
        with_pairs >= 30,
        "need >=30 sources with >=2 rewords, have {with_pairs}"
    );
}

/// Controls must abstain: every control row carries an empty
/// relevant set, so the abstention rate is computable.
#[test]
fn control_rows_carry_no_relevant_paths() {
    for q in tune_goldens().iter().chain(confirm_goldens().iter()) {
        assert!(
            !q.control || q.relevant.is_empty(),
            "control {} must abstain (empty relevant)",
            q.id
        );
    }
}

/// Generated rows must reference files that exist today; the
/// instrument never pins dead references. (Pre-existing seed row
/// doc-001 names a moved file — flagged for human audit in the
/// G1 DECISIONS entry, left byte-identical here.)
#[test]
fn generated_relevant_paths_exist() {
    use std::path::PathBuf;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (name, path) in [
        ("tune", "../../bench/goldens/guidance-dev.jsonl"),
        ("confirm", "../../bench/goldens/guidance-confirm.jsonl"),
    ] {
        let text = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path))
            .unwrap_or_else(|_| panic!("{name} goldens load"));
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let v: serde_json::Value = serde_json::from_str(line).expect("golden parses");
            let generated = v
                .get("provenance")
                .and_then(|p| p.as_str())
                .is_some_and(|p| p.starts_with("generated:"));
            if !generated {
                continue;
            }
            let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("?");
            for doc in v
                .get("relevant")
                .and_then(|r| r.as_array())
                .cloned()
                .unwrap_or_default()
            {
                let p = doc.get("path").and_then(|p| p.as_str()).unwrap_or("");
                assert!(
                    root.join(p).is_file(),
                    "generated golden {id} cites missing file {p}"
                );
            }
        }
    }
}

/// Schema conformance mirror: every row's closed vocabularies match
/// bench/schemas/golden.schema.json (extended with the sealed tier).
#[test]
fn golden_rows_match_the_schema_vocabularies() {
    const CLASSES: &[&str] = &[
        "doc-comment",
        "commit",
        "identifier",
        "literal",
        "concept",
        "relational",
        "negative",
        "doc-prose",
        "doc-to-code",
        "agent-style",
        "usage",
        "federated",
    ];
    for q in tune_goldens().iter().chain(confirm_goldens().iter()) {
        assert!(
            CLASSES.contains(&q.class.as_str()),
            "unknown class {} in {}",
            q.class,
            q.id
        );
        assert!(
            ["code", "doc-store", "federated"].contains(&q.kb_kind.as_str()),
            "unknown kb_kind {} in {}",
            q.kb_kind,
            q.id
        );
        assert!(
            ["tune", "heldout"].contains(&q.split.as_str()),
            "unknown split in {}",
            q.id
        );
        assert!(
            ["diag", "confirm"].contains(&q.tier.as_str()),
            "unknown tier in {}",
            q.id
        );
        for doc in &q.relevant {
            assert!([1, 2].contains(&doc.grade), "grade must be 1|2 in {}", q.id);
            assert!(!doc.path.is_empty(), "relevant path empty in {}", q.id);
        }
    }
}

/// Identifier goldens resolve by construction: the queried symbol
/// textually occurs in the grade-2 defining file.
#[test]
fn generated_identifier_goldens_name_their_defining_symbol() {
    use std::path::PathBuf;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for q in tune_goldens().iter().chain(confirm_goldens().iter()) {
        if q.class != "identifier" || !q.query.starts_with("where is ") {
            continue;
        }
        let symbol = q.query["where is ".len()..]
            .strip_suffix(" defined")
            .unwrap_or("");
        assert!(
            !symbol.is_empty(),
            "identifier query names a symbol: {}",
            q.id
        );
        let defining = q
            .relevant
            .iter()
            .find(|d| d.grade == 2)
            .expect("grade-2 file");
        let text = std::fs::read_to_string(root.join(&defining.path))
            .unwrap_or_else(|_| panic!("defining file reads: {}", defining.path));
        assert!(
            text.contains(symbol),
            "golden {} names {symbol} absent from {}",
            q.id,
            defining.path
        );
    }
}
