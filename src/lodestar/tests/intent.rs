//! Intent calibration: hand-labeled goldens per intent, a held-out
//! split the rules never tuned on, and a must-not-route control
//! set. Bars: every tune golden and every held-out golden routes
//! correctly, every control stays unknown. Misroute rate is
//! task-value; confidence is producer self-doubt — reported, never
//! trusted, uncalibrated until the honesty pass.

use super::intent::{Intent, classify};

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
        // Snake_case subjects head the query with "what" instead
        // of the symbol — same intent, different parse seat.
        ("what does query_row do", Intent::DefinitionSeeking, false),
        ("what does save_sync do", Intent::DefinitionSeeking, false),
        ("what does root_panes do", Intent::DefinitionSeeking, false),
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

/// M32 blind set: 75 queries over symbols disjoint from the tune,
/// held-out, and battery vocabularies, labeled by construction
/// before the snake_case repairs below. Bars match the M14
/// precedent (per-intent precision/recall >= 0.8, controls silent);
/// the report prints the full table for the calibration log.
fn blind_goldens() -> Vec<(&'static str, Intent)> {
    vec![
        // Caller-seeking (20): plural heads, who/what callers,
        // use-variants, list-variant; snake, Camel, SCREAM shapes.
        ("callers of render_search", Intent::CallerSeeking),
        ("callers of drive_wave", Intent::CallerSeeking),
        ("callers of normalize_calls", Intent::CallerSeeking),
        ("callers of edge_affected_files", Intent::CallerSeeking),
        ("callers of stage_sources", Intent::CallerSeeking),
        ("callers of filter_eval_leaks", Intent::CallerSeeking),
        ("callers of write_atomic", Intent::CallerSeeking),
        (
            "callers of first_accept_in_order_sync",
            Intent::CallerSeeking,
        ),
        ("who calls days_to_civil", Intent::CallerSeeking),
        ("who calls scaled_min_terms", Intent::CallerSeeking),
        ("who calls verify_file", Intent::CallerSeeking),
        ("who calls SupervisedBatch", Intent::CallerSeeking),
        ("what calls lookup_live", Intent::CallerSeeking),
        ("what calls PipelineStats", Intent::CallerSeeking),
        ("what calls DEFAULT_DEBOUNCE", Intent::CallerSeeking),
        ("which functions call ComposerInput", Intent::CallerSeeking),
        ("which functions call GateReport", Intent::CallerSeeking),
        ("who uses WvrRuntime", Intent::CallerSeeking),
        ("who uses RecallConfig", Intent::CallerSeeking),
        ("list callers of IntentVerdict", Intent::CallerSeeking),
        // Definition-seeking (22): where-is across shapes, what-is,
        // define-variants, definition-of variants, does-do.
        (
            "where is normalize_calls defined",
            Intent::DefinitionSeeking,
        ),
        (
            "where is SupervisedBatch defined",
            Intent::DefinitionSeeking,
        ),
        ("where is SCHEMA_VERSION defined", Intent::DefinitionSeeking),
        (
            "where is edge_affected_files defined",
            Intent::DefinitionSeeking,
        ),
        ("where is IntentVerdict defined", Intent::DefinitionSeeking),
        (
            "where is FTS_COLUMN_WEIGHTS defined",
            Intent::DefinitionSeeking,
        ),
        ("where is drive_wave defined", Intent::DefinitionSeeking),
        ("where is CallEdge defined", Intent::DefinitionSeeking),
        (
            "where is DEFAULT_DEBOUNCE defined",
            Intent::DefinitionSeeking,
        ),
        ("where is ComposerInput defined", Intent::DefinitionSeeking),
        ("what is VectorStore", Intent::DefinitionSeeking),
        ("what is DocComment", Intent::DefinitionSeeking),
        ("what is RecallConfig", Intent::DefinitionSeeking),
        ("what is Fragment", Intent::DefinitionSeeking),
        ("define write_atomic", Intent::DefinitionSeeking),
        ("define stage_sources", Intent::DefinitionSeeking),
        ("define GateReport", Intent::DefinitionSeeking),
        (
            "show me the definition of FileSymbols",
            Intent::DefinitionSeeking,
        ),
        (
            "show me the definition of filter_eval_leaks",
            Intent::DefinitionSeeking,
        ),
        ("find the definition of CallEdge", Intent::DefinitionSeeking),
        (
            "find the definition of days_to_civil",
            Intent::DefinitionSeeking,
        ),
        ("what does stage do", Intent::DefinitionSeeking),
        // Conceptual (15): how/why/explain/about/use across shapes.
        ("how does render_search work", Intent::Conceptual),
        ("how does drive_wave work", Intent::Conceptual),
        ("how does SupervisedBatch decide", Intent::Conceptual),
        ("how does RecallConfig suppress", Intent::Conceptual),
        ("how does write_atomic converge", Intent::Conceptual),
        ("why does normalize_calls skip files", Intent::Conceptual),
        ("why does stage_sources reparse", Intent::Conceptual),
        ("why does drain retire", Intent::Conceptual),
        ("explain RecallConfig", Intent::Conceptual),
        ("explain ComposerInput", Intent::Conceptual),
        ("explain GateReport", Intent::Conceptual),
        ("tell me about WvrRuntime", Intent::Conceptual),
        ("tell me about PipelineStats", Intent::Conceptual),
        ("how do I use FileSymbols", Intent::Conceptual),
        ("how do I use write_atomic", Intent::Conceptual),
        // Unknown (18): bare symbols, code shapes, nonsense,
        // lone function words, target-less constructions.
        ("render_search", Intent::Unknown),
        ("SupervisedBatch", Intent::Unknown),
        ("SCHEMA_VERSION", Intent::Unknown),
        ("fn main() {}", Intent::Unknown),
        ("x = y + 1", Intent::Unknown),
        ("if err != nil {", Intent::Unknown),
        ("=> Self::IsDone,", Intent::Unknown),
        ("row.status ==", Intent::Unknown),
        ("asdf qwerty zzz", Intent::Unknown),
        ("!!! ???", Intent::Unknown),
        ("the and of things", Intent::Unknown),
        ("callers", Intent::Unknown),
        ("where", Intent::Unknown),
        ("defined", Intent::Unknown),
        ("who", Intent::Unknown),
        ("callers of", Intent::Unknown),
        ("what does do", Intent::Unknown),
        ("show me", Intent::Unknown),
    ]
}

#[test]
fn blind_set_routes_at_bar() {
    struct BlindStats<'a> {
        truth: usize,
        predicted: usize,
        correct: usize,
        misses: Vec<(&'a str, Intent, Option<String>)>,
    }
    fn stats<'a>(goldens: &'a [(&'static str, Intent)], intent: Intent) -> BlindStats<'a> {
        let mut table = BlindStats {
            truth: 0,
            predicted: 0,
            correct: 0,
            misses: Vec::new(),
        };
        for (query, expected) in goldens {
            let verdict = classify(query);
            if *expected == intent {
                table.truth += 1;
            }
            if verdict.intent == intent {
                table.predicted += 1;
            }
            if *expected == intent && verdict.intent == intent {
                table.correct += 1;
            } else if *expected == intent {
                table
                    .misses
                    .push((*query, verdict.intent, verdict.target.clone()));
            }
        }
        table
    }
    let goldens = blind_goldens();
    let mut all_misses = Vec::new();
    for intent in [
        Intent::CallerSeeking,
        Intent::DefinitionSeeking,
        Intent::Conceptual,
        Intent::Unknown,
    ] {
        let table = stats(&goldens, intent);
        let precision = table.correct as f64 / table.predicted.max(1) as f64;
        let recall = table.correct as f64 / table.truth.max(1) as f64;
        eprintln!(
            "blind {intent:?}: truth={} predicted={} correct={} precision={precision:.3} recall={recall:.3}",
            table.truth, table.predicted, table.correct
        );
        if intent == Intent::Unknown {
            assert_eq!(
                table.correct, table.truth,
                "blind controls stay silent: {:?}",
                table.misses
            );
        } else {
            assert!(
                precision >= 0.8 && recall >= 0.8,
                "blind per-intent bars (0.8/0.8): {intent:?} p={precision:.3} r={recall:.3} : {:?}",
                table.misses
            );
        }
        all_misses.extend(table.misses);
    }
    eprintln!("blind misses ({}): {all_misses:?}", all_misses.len());
}

#[test]
fn targets_preserve_surface_case() {
    // The pipeline lemmatizes heads ("PipelineStats" ->
    // "pipelinestat"); the index keys surface forms. Targets must
    // name what the index holds, so verdicts surface the token.
    for (query, expected) in [
        (
            "what does EntitySimilarityIndex do",
            "EntitySimilarityIndex",
        ),
        ("what calls PipelineStats", "PipelineStats"),
        ("callers of fuse_candidates", "fuse_candidates"),
        ("where is apply_scope_prior defined", "apply_scope_prior"),
        ("what does run do", "run"),
    ] {
        let verdict = classify(query);
        assert_eq!(
            verdict.target.as_deref(),
            Some(expected),
            "surface target for {query:?}"
        );
    }
}

#[test]
fn warmed_pipeline_matches_fresh_on_goldens_and_blind_set() {
    // Fresh-vs-warmed behavioral parity: the compiled tables must not
    // move a single verdict on the calibration goldens or the blind
    // set. Table export/import is load-bearing for every query, so
    // the pin lives at verdict level, not just bytes.
    let fresh = spacy_rs::pipeline::NlpPipeline::en_default().expect("pipeline builds");
    let snapshot = fresh.tokenizer().export_compiled().expect("exports");
    let warmed = spacy_rs::pipeline::NlpPipeline::en_default_with_tables(&snapshot).expect("warms");
    let mut checked = 0usize;
    for (query, _, _) in goldens() {
        assert_eq!(
            super::intent::classify_with(&fresh, query),
            super::intent::classify_with(&warmed, query),
            "parity for golden {query:?}"
        );
        checked += 1;
    }
    for (query, _) in blind_goldens() {
        assert_eq!(
            super::intent::classify_with(&fresh, query),
            super::intent::classify_with(&warmed, query),
            "parity for blind {query:?}"
        );
        checked += 1;
    }
    assert!(checked > 90, "parity covers tune + heldout + blind");
}
