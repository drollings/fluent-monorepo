use super::*;

fn row(label: &str, body: &str, provenance: &str) -> ContrastRow {
    ContrastRow::new(label, body, provenance)
}

#[test]
fn contrast_pairs_by_rank_with_provenance_on_every_row() {
    let left = vec![
        row("parity_add", "fn parity_add", "[rust] parity.rs"),
        row("bump", "fn bump", "[rust] parity.rs"),
    ];
    let right = vec![row("parityAdd", "int parityAdd", "[cpp] parity.cpp")];
    let text = render_contrast("port parity", "rust", &left, "cpp", &right, 0);
    assert!(text.contains("## Contrast: port parity"));
    assert!(text.contains("left: rust | right: cpp"));
    assert!(text.contains("A [[rust] parity.rs]: parity_add"));
    assert!(text.contains("B [[cpp] parity.cpp]: parityAdd"));
    // Rank pairing, stated: second pair has A but abstains B.
    assert!(text.contains("A [[rust] parity.rs]: bump"));
    assert!(text.contains("B: no counterpart served"));
    // Bodies render at the requested tier.
    assert!(text.contains("fn parity_add"));
    assert!(text.contains("int parityAdd"));
}

#[test]
fn contrast_empty_sides_abstain_never_silence() {
    let text = render_contrast("empty", "rust", &[], "cpp", &[], 0);
    assert!(!text.contains("A ["));
    assert!(!text.contains("B ["));
    assert!(text.contains("A: no counterpart served"));
    assert!(text.contains("B: no counterpart served"));
}

#[test]
fn contrast_selects_tiers_through_the_shared_rule() {
    // Tier selection is the canonical LOD rule, not a second copy:
    // requested tier wins, else coarsest cached, else the label.
    let tiered = ContrastRow {
        label: "name".to_string(),
        tiers: vec!["full text".to_string(), "short".to_string()],
        provenance: "p".to_string(),
    };
    let text = render_contrast("t", "l", std::slice::from_ref(&tiered), "r", &[], 1);
    assert!(text.contains("short"));
    assert!(!text.contains("full text"));
    let bare = ContrastRow {
        label: "lonely".to_string(),
        tiers: Vec::new(),
        provenance: "p".to_string(),
    };
    let text = render_contrast("t", "l", std::slice::from_ref(&bare), "r", &[], 0);
    assert!(text.contains("lonely"));
}

#[test]
fn contrast_is_deterministic_across_runs() {
    let left = vec![row("b", "b-body", "p1"), row("a", "a-body", "p2")];
    let right = vec![row("c", "c-body", "p3")];
    assert_eq!(
        render_contrast("h", "l", &left, "r", &right, 0),
        render_contrast("h", "l", &left, "r", &right, 0)
    );
}
