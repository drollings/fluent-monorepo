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
