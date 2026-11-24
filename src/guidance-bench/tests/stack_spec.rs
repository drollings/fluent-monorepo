use super::*;

#[test]
fn parses_bundled_stacks() {
    for name in ["baseline-legacy", "grep-read", "default"] {
        let path = format!("../../bench/stacks/{name}.json");
        let text = std::fs::read_to_string(&path).expect("stack file reads");
        let spec = StackSpec::parse(&text).expect("stack parses");
        spec.validate().expect("stack validates");
        assert_eq!(spec.name, name);
    }
}

#[test]
fn rejects_missing_seam() {
    let mut spec = StackSpec::parse(
        &std::fs::read_to_string("../../bench/stacks/default.json").expect("reads"),
    )
    .expect("parses");
    spec.seams.remove("fusion");
    assert!(spec.validate().is_err());
}

#[test]
fn rejects_unknown_lane() {
    let mut spec = StackSpec::parse(
        &std::fs::read_to_string("../../bench/stacks/default.json").expect("reads"),
    )
    .expect("parses");
    spec.lanes = vec!["quantum".to_string()];
    assert!(spec.validate().is_err());
}
