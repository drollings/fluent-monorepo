//! Intent calibration: hand-labeled goldens per intent, a held-out
//! split the rules never tuned on, and a must-not-route control
//! set. Bars: every tune golden and every held-out golden routes
//! correctly, every control stays unknown. Misroute rate is
//! task-value; confidence is producer self-doubt — reported, never
//! trusted, uncalibrated until the honesty pass.

use super::intent::{classify, Intent};

/// Hand-labeled goldens. `heldout` marks the split the rules never
/// tuned on — the only split whose bars mean anything.
fn goldens() -> Vec<(&'static str, Intent, bool)> {
    vec![
        // Caller-seeking (tune: probed structures).
        ("who calls bump", Intent::CallerSeeking, false),
        ("callers of alpha", Intent::CallerSeeking, false),
        ("what calls load", Intent::CallerSeeking, false),
        ("which functions call save", Intent::CallerSeeking, false),
        ("who uses Item", Intent::CallerSeeking, false),
        ("list callers of bump", Intent::CallerSeeking, false),
        // Caller-seeking (held-out: same structures, new symbols).
        ("who calls save", Intent::CallerSeeking, true),
        ("callers of beta", Intent::CallerSeeking, true),
        ("what calls helper", Intent::CallerSeeking, true),
        // Definition-seeking (tune).
        ("where is alpha defined", Intent::DefinitionSeeking, false),
        ("what is Item", Intent::DefinitionSeeking, false),
        ("define bump", Intent::DefinitionSeeking, false),
        (
            "show me the definition of save",
            Intent::DefinitionSeeking,
            false,
        ),
        (
            "find the definition of alpha",
            Intent::DefinitionSeeking,
            false,
        ),
        ("what does run do", Intent::DefinitionSeeking, false),
        // Definition-seeking (held-out).
        ("where is load defined", Intent::DefinitionSeeking, true),
        ("what is Widget", Intent::DefinitionSeeking, true),
        // Conceptual (tune).
        ("how does sync decide", Intent::Conceptual, false),
        ("explain the ladder", Intent::Conceptual, false),
        ("how do I use the ladder", Intent::Conceptual, false),
        ("tell me about gating", Intent::Conceptual, false),
        // Conceptual (held-out).
        ("how does gating work", Intent::Conceptual, true),
        ("why does sync reprocess", Intent::Conceptual, true),
    ]
}

fn controls() -> Vec<&'static str> {
    vec![
        "asdf qwerty",
        "",
        "!!!",
        "alpha",
        "alpha beta",
        "call",
        "define",
        "who",
        "the and of",
    ]
}

#[test]
fn tune_goldens_route_correctly() {
    let mut misroutes = Vec::new();
    for (query, expected, heldout) in goldens() {
        if heldout {
            continue;
        }
        let verdict = classify(query);
        if verdict.intent != expected {
            misroutes.push((query, verdict.intent));
        }
    }
    assert!(
        misroutes.is_empty(),
        "tune misroutes (regression pins): {misroutes:?}"
    );
}

#[test]
fn heldout_goldens_route_correctly() {
    let mut misroutes = Vec::new();
    for (query, expected, heldout) in goldens() {
        if !heldout {
            continue;
        }
        let verdict = classify(query);
        if verdict.intent != expected {
            misroutes.push((query, verdict.intent));
        }
    }
    assert!(
        misroutes.is_empty(),
        "held-out misroutes (generalization bar): {misroutes:?}"
    );
}

#[test]
fn controls_never_route() {
    let mut routed = Vec::new();
    for query in controls() {
        let verdict = classify(query);
        if verdict.intent != Intent::Unknown {
            routed.push((query, verdict.intent, verdict.confidence));
        }
    }
    assert!(routed.is_empty(), "controls must stay unknown: {routed:?}");
}

#[test]
fn calibration_report_per_intent() {
    // Precision/recall per intent over tune + held-out; confidence
    // reported as uncalibrated self-doubt (every firing verdict must
    // carry a positive number, unknown must carry zero).
    for intent in [
        Intent::CallerSeeking,
        Intent::DefinitionSeeking,
        Intent::Conceptual,
    ] {
        let mut truth = 0;
        let mut predicted = 0;
        let mut correct = 0;
        for (query, expected, _) in goldens() {
            let verdict = classify(query);
            if expected == intent {
                truth += 1;
            }
            if verdict.intent == intent {
                predicted += 1;
            }
            if expected == intent && verdict.intent == intent {
                correct += 1;
            }
            if verdict.intent != Intent::Unknown {
                assert!(
                    verdict.confidence > 0.0,
                    "firing verdicts carry confidence: {query}"
                );
            }
        }
        let precision = f64::from(correct) / f64::from(predicted.max(1));
        let recall = f64::from(correct) / f64::from(truth.max(1));
        eprintln!("intent {intent:?}: precision={precision:.3} recall={recall:.3}");
        assert!(
            precision >= 0.8 && recall >= 0.8,
            "per-intent bars (0.8/0.8): {intent:?} p={precision:.3} r={recall:.3}"
        );
    }
    for query in controls() {
        assert_eq!(
            classify(query).confidence.to_bits(),
            0.0f64.to_bits(),
            "unknown is exactly 0.0: {query}"
        );
    }
}
