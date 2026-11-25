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
