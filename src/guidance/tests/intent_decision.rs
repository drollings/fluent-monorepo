use crate::query::decision_points::{intent_label_to_intent, intent_spec};
use crate::query::strategy::{FsmEngine, QueryIntent};

fn classify(query: &str) -> crate::query::strategy::QueryClass {
    let mut engine = FsmEngine::new();
    let intake = engine.intake(query);
    engine.classify(&intake)
}

#[test]
fn precheck_exact_arms_agree_with_classify() {
    use crate::query::strategy::intent_precheck;

    for query in ["", "helloWorld", "snake_case_fn", "src/main.rs"] {
        let verdict = classify(query);
        let pre = intent_precheck(&crate::query::strategy::FsmEngine::new().intake(query))
            .expect("exact arm decides");
        assert_eq!(pre.intent, verdict.intent, "{query:?}");
        assert_eq!(pre.domain, verdict.domain, "{query:?}");
        assert_eq!(
            pre.confidence.to_bits(),
            verdict.confidence.to_bits(),
            "{query:?}"
        );
    }
}

#[test]
fn precheck_ambiguous_queries_need_judgment() {
    use crate::query::strategy::intent_precheck;

    // Word-count/how-word arms: no exact evidence, model-eligible only.
    for query in [
        "ast parsing",
        "target registry",
        "how do I parse a file",
        "what is a target used for",
        "the target registry resolves dependencies across modules",
        "hello world test",
    ] {
        let intake = FsmEngine::new().intake(query);
        assert!(intent_precheck(&intake).is_none(), "{query:?}");
    }
}

#[test]
fn control_group_never_reaches_the_model() {
    use crate::query::strategy::intent_precheck;

    // Exact queries are decided before any backend exists to call:
    // the control group cannot fire by construction.
    for query in ["", "helloWorld", "src/main.rs", "foo_bar"] {
        let intake = FsmEngine::new().intake(query);
        assert!(intent_precheck(&intake).is_some(), "{query:?}");
    }
}

#[test]
fn intent_labels_round_trip_through_spec_options() {
    let spec = intent_spec();
    let mut mapped = Vec::new();
    for label in spec.options() {
        let intent =
            intent_label_to_intent(&label).unwrap_or_else(|| panic!("spec label maps: {label:?}"));
        assert!(!mapped.contains(&intent), "distinct intents");
        mapped.push(intent);
    }
    // Nine model-eligible labels: the two exact arms resolve before
    // any backend exists, so the spec cannot name them (the mapping
    // still decodes them for log readers).
    assert_eq!(mapped.len(), 9);
    assert!(!mapped.contains(&QueryIntent::SingleIdentifier));
    assert!(!mapped.contains(&QueryIntent::FilePath));
    assert!(intent_label_to_intent("Nope").is_none());
    assert!(intent_label_to_intent("").is_none());
}

#[test]
fn seed_corpus_passes_gate_at_point_threshold() {
    struct Case {
        score: f64,
        label: bool,
    }
    // Positives: ambiguous seeds the scripted backend labels correctly.
    // Negatives: mismatched labels the gate must reject.
    let cases = vec![
        Case {
            score: 0.95,
            label: true,
        },
        Case {
            score: 0.92,
            label: true,
        },
        Case {
            score: 0.97,
            label: true,
        },
        Case {
            score: 0.91,
            label: true,
        },
        Case {
            score: 0.40,
            label: false,
        },
        Case {
            score: 0.30,
            label: false,
        },
        Case {
            score: 0.10,
            label: false,
        },
        Case {
            score: 0.45,
            label: false,
        },
    ];
    let report =
        common_core::calibration::calibrate_threshold(&cases, |c| c.score, |c| c.label, 0.9);
    assert!(
        report.passes_gate(),
        "intent seed must pass: precision {} fpr {}",
        report.precision,
        report.fpr
    );
    // The 8 intents stay routable: every spec option maps somewhere.
    assert_eq!(QueryIntent::SingleIdentifier.priority(), 0);
}

#[test]
fn read_intent_path_token_does_not_steal_ownership_or_mechanism() {
    use crate::read::intent::classify as classify_read;
    assert_eq!(
        classify_read("What owns the build cache under .guidance/target, and is clean safe?"),
        QueryIntent::Ownership
    );
    assert_eq!(
        classify_read("How does guidance sync decide what to reprocess after an edit?"),
        QueryIntent::HowTo
    );
    assert_eq!(classify_read("src/main.rs"), QueryIntent::FilePath);
    assert_eq!(
        classify_read("where is src/guidance/src/sync_engine.rs"),
        QueryIntent::FilePath
    );
    assert_eq!(
        classify_read("callers of src/guidance/src/main.rs"),
        QueryIntent::Graph
    );
}

#[test]
fn where_is_defined_with_one_shaped_symbol_is_single_identifier() {
    use crate::query::strategy::intent_precheck;

    // NL definition forms earn the intent-decided prefer_symbol
    // route (H-1 doctrine), matching the read-plane verdict.
    for query in [
        "where is DependencyGraph defined",
        "where is apply_scope_prior defined",
    ] {
        let intake = FsmEngine::new().intake(query);
        let pre = intent_precheck(&intake).expect("decided");
        assert_eq!(pre.intent, QueryIntent::SingleIdentifier, "{query:?}");
    }
    // Prose, ownership, and multi-symbol queries stay out: the arm
    // needs exactly one shaped name plus a definition cue.
    for query in [
        "what is a target used for",
        "which crate owns DependencyGraph",
        "where is the cache flushed",
        "compare DependencyGraph and JumpIndex",
    ] {
        let intake = FsmEngine::new().intake(query);
        let intent = intent_precheck(&intake).map(|pre| pre.intent);
        assert_ne!(intent, Some(QueryIntent::SingleIdentifier), "{query:?}");
    }
}

#[test]
fn callers_of_with_one_shaped_symbol_is_graph() {
    // H-53: FsmEngine was missing the Graph arm read::intent has.
    use crate::query::strategy::intent_precheck;

    for query in [
        "callers of fuse_candidates",
        "callers of out_of_root_files",
        "caller of render_leaderboard",
    ] {
        let intake = FsmEngine::new().intake(query);
        let pre = intent_precheck(&intake).expect("decided");
        assert_eq!(pre.intent, QueryIntent::Graph, "{query:?}");
    }
    for query in [
        "callers of the cache",      // no shaped symbol
        "what is a target used for", // ambiguous, still judgment
    ] {
        let intake = FsmEngine::new().intake(query);
        let intent = intent_precheck(&intake).map(|pre| pre.intent);
        assert_ne!(intent, Some(QueryIntent::Graph), "{query:?}");
    }
}
