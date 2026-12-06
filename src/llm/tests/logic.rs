//! Logic-combinator tests: dispatch tables, boolean gates, set
//! operations, and score-ordered iteration. Hermetic:
//! `ScriptedDecideBackend`, no endpoint.

use std::sync::Arc;

use fluent_llm::client::{LlmClient, block_on};
use fluent_llm::decision::ScriptedDecideBackend;
use fluent_llm::decision::{
    Decision, DecisionError, FilterFallback, FlowAsk, Ranked, SetItem, SortItem, SwitchOptions,
    VTable, dispatch, dispatch_component, filter_set, handler_fn, mask_not, partition_set,
    semantic_all, semantic_any, sort_positions, switch, switch_with,
};
use fluent_wvr::{WorkContext, WorkOutput, WvrComponent, WvrWorkUnit};

fn choice(label: &str, confidence: f64) -> Decision {
    let (top, top_p, rest_p) = if confidence >= 0.5 {
        (label.to_string(), confidence, 1.0 - confidence)
    } else {
        ("other".to_string(), 1.0 - confidence, confidence)
    };
    let other = if top == label { "other" } else { label };
    Decision::from_distribution(
        label,
        vec![(top, top_p), (other.to_string(), rest_p)],
        "m".into(),
        1,
        5,
        false,
    )
    .expect("canned")
}

fn yes(confidence: f64) -> Decision {
    Decision::from_distribution(
        "yes",
        vec![
            ("yes".to_string(), confidence),
            ("no".to_string(), 1.0 - confidence),
        ],
        "m".into(),
        1,
        5,
        false,
    )
    .expect("canned")
}

fn no(confidence: f64) -> Decision {
    Decision::from_distribution(
        "no",
        vec![
            ("no".to_string(), confidence),
            ("yes".to_string(), 1.0 - confidence),
        ],
        "m".into(),
        1,
        5,
        false,
    )
    .expect("canned")
}

fn score(expected_top: &str, top_p: f64) -> Decision {
    let rungs = ["1", "2", "3", "4", "5"];
    let rest = (1.0 - top_p) / (rungs.len() - 1) as f64;
    Decision::from_distribution(
        expected_top,
        rungs
            .iter()
            .map(|r| (r.to_string(), if *r == expected_top { top_p } else { rest }))
            .collect(),
        "m".into(),
        1,
        5,
        false,
    )
    .expect("canned")
}

fn client(script: Vec<Result<Decision, DecisionError>>) -> LlmClient {
    LlmClient::deciding(
        "http://127.0.0.1:9",
        "stub",
        Arc::new(ScriptedDecideBackend::new(script)),
    )
}

fn canned(decision: Decision) -> LlmClient {
    LlmClient::deciding(
        "http://127.0.0.1:9",
        "stub",
        Arc::new(ScriptedDecideBackend::canned(decision)),
    )
}

// ── VTable ────────────────────────────────────────────────────────────────

#[test]
fn vtable_first_arm_wins_and_miss_is_none() {
    let table = VTable::new()
        .arm(["a", "b"], "first")
        .arm(["b", "c"], "second");
    assert_eq!(table.resolve("a"), Some(&"first"));
    // First-seen arm wins on overlap.
    assert_eq!(table.resolve("b"), Some(&"first"));
    assert_eq!(table.resolve("c"), Some(&"second"));
    assert_eq!(table.resolve("zzz"), None);
    assert_eq!(table.arm_index("c"), Some(1));
    assert_eq!(table.arm_index("zzz"), None);
    assert_eq!(table.resolve_or("zzz", &"dflt"), &"dflt");
    // Ballot is the deduped union in first-seen order.
    let labels: Vec<String> = vec!["a".into(), "b".into(), "c".into()];
    assert_eq!(table.labels(), labels);
    assert_eq!(table.len(), 2);
    assert!(!table.is_empty());
    assert!(VTable::<&str>::new().is_empty());
}

#[test]
fn dispatch_reads_winner_label() {
    let table = VTable::new().arm(["x"], 1).arm(["y"], 2);
    let d = choice("y", 0.9);
    assert_eq!(dispatch(&d, &table), Some(&2));
}

struct StubUnit(&'static str);

impl WvrWorkUnit for StubUnit {
    fn name(&self) -> &str {
        "stub"
    }
    fn depends(&self) -> &[fluent_wvr::ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[fluent_wvr::ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        Ok(WorkOutput::ok(self.0))
    }
}

use fluent_wvr::WorkError;
fluent_wvr::impl_wvr_fieldless!(StubUnit);

impl fluent_wvr::WvrDescribable for StubUnit {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({"name": "stub"})
    }
}

fluent_wvr::impl_wvr_component!(StubUnit);

#[test]
fn dispatch_component_clones_winning_arc() {
    let a: Arc<dyn WvrComponent> = Arc::new(StubUnit("a"));
    let b: Arc<dyn WvrComponent> = Arc::new(StubUnit("b"));
    let table = VTable::new().arm(["x"], Arc::clone(&a)).arm(["y"], b);
    let d = choice("x", 0.9);
    let got = dispatch_component(&d, &table).expect("x wins");
    assert!(Arc::ptr_eq(&got, &a));
    let miss = choice("zzz", 0.9);
    assert!(dispatch_component(&miss, &table).is_none());
}

// ── switch ────────────────────────────────────────────────────────────────

#[test]
fn switch_runs_winning_arm() {
    let ask = FlowAsk::ask(0.5);
    let table = VTable::new()
        .arm(
            ["red"],
            handler_fn(|d: Decision| async move { format!("R:{}", d.label) }),
        )
        .arm(
            ["blue"],
            handler_fn(|_: Decision| async move { "B".to_string() }),
        );
    let (out, decision) = block_on(switch(
        &client(vec![Ok(choice("blue", 0.9))]),
        "st",
        "pick?",
        table,
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(out, "B");
    assert_eq!(decision.expect("decision").label, "blue");
}

#[test]
fn switch_unknown_winner_and_errors_take_default() {
    let ask = FlowAsk::ask(0.5);
    // Unknown winner: default, but the decision is still reported.
    let table = VTable::new().arm(
        ["red"],
        handler_fn(|_: Decision| async move { "R".to_string() }),
    );
    let (out, decision) = block_on(switch(
        &client(vec![Ok(choice("blue", 0.9))]),
        "st",
        "pick?",
        table,
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(out, "dflt");
    assert!(decision.is_some());
    // Transport failure: default, no decision.
    let table = VTable::new().arm(
        ["red"],
        handler_fn(|_: Decision| async move { "R".to_string() }),
    );
    let (out, decision) = block_on(switch(
        &client(vec![Err(DecisionError::Unavailable("down".into()))]),
        "st",
        "pick?",
        table,
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(out, "dflt");
    assert!(decision.is_none());
}

#[test]
fn switch_degenerate_ballot_never_sends() {
    let ask = FlowAsk::ask(0.5);
    // One label cannot form a choice: default without sending (the script
    // holds an error that must never surface).
    let table = VTable::new().arm(
        ["only"],
        handler_fn(|_: Decision| async move { "R".to_string() }),
    );
    let backend = Arc::new(ScriptedDecideBackend::new(vec![Err(
        DecisionError::Unavailable("must not send".into()),
    )]));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend);
    let (out, decision) = block_on(switch(
        &client,
        "st",
        "pick?",
        table,
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(out, "dflt");
    assert!(decision.is_none());
}

#[test]
fn switch_stable_merges_rotations_before_dispatch() {
    let ask = FlowAsk::ask(0.5);
    let table = VTable::new()
        .arm(
            ["red"],
            handler_fn(|_: Decision| async move { "R".to_string() }),
        )
        .arm(
            ["blue"],
            handler_fn(|_: Decision| async move { "B".to_string() }),
        );
    // Two rotations both name blue: merged mass dispatches blue.
    let (out, decision) = block_on(switch_with(
        &client(vec![Ok(choice("blue", 0.8)), Ok(choice("blue", 0.7))]),
        "st",
        "pick?",
        table,
        &ask,
        &SwitchOptions {
            rotations: Some((2, 7)),
            ..SwitchOptions::default()
        },
        "dflt".to_string(),
    ));
    assert_eq!(out, "B");
    assert_eq!(decision.expect("merged").label, "blue");
}

// ── boolean gates ─────────────────────────────────────────────────────────

#[test]
fn semantic_all_needs_every_yes() {
    let ask = FlowAsk::ask(0.5);
    let qs = vec!["q1?".to_string(), "q2?".to_string()];
    assert!(block_on(semantic_all(
        &client(vec![Ok(yes(0.9)), Ok(yes(0.8))]),
        "st",
        &qs,
        &ask
    )));
    assert!(!block_on(semantic_all(
        &client(vec![Ok(yes(0.9)), Ok(no(0.9))]),
        "st",
        &qs,
        &ask
    )));
    // Below-gate yes fails the conjunction (binary winners always carry
    // >= 0.5 mass, so the gate must sit above the winner to probe this).
    let strict = FlowAsk::ask(0.95);
    assert!(!block_on(semantic_all(
        &client(vec![Ok(yes(0.9)), Ok(yes(0.9))]),
        "st",
        &qs,
        &strict
    )));
    // Transport failure fails closed.
    assert!(!block_on(semantic_all(
        &client(vec![
            Ok(yes(0.9)),
            Err(DecisionError::Unavailable("down".into()))
        ]),
        "st",
        &qs,
        &ask
    )));
    // Empty input is false (nothing proven).
    assert!(!block_on(semantic_all(&canned(yes(0.9)), "st", &[], &ask)));
}

#[test]
fn semantic_any_needs_one_yes() {
    let ask = FlowAsk::ask(0.5);
    let qs = vec!["q1?".to_string(), "q2?".to_string()];
    assert!(block_on(semantic_any(
        &client(vec![Ok(no(0.9)), Ok(yes(0.9))]),
        "st",
        &qs,
        &ask
    )));
    assert!(!block_on(semantic_any(
        &client(vec![Ok(no(0.9)), Ok(no(0.8))]),
        "st",
        &qs,
        &ask
    )));
    // All-errored fails closed.
    assert!(!block_on(semantic_any(
        &client(vec![Err(DecisionError::Unavailable("down".into()))]),
        "st",
        &["q1?".to_string()],
        &ask
    )));
    assert!(!block_on(semantic_any(&canned(yes(0.9)), "st", &[], &ask)));
}

// ── set operations ────────────────────────────────────────────────────────

fn items() -> Vec<SetItem> {
    vec![
        SetItem {
            id: "a".into(),
            text: "alpha".into(),
        },
        SetItem {
            id: "b".into(),
            text: "beta".into(),
        },
        SetItem {
            id: "c".into(),
            text: "gamma".into(),
        },
    ]
}

#[test]
fn filter_set_keeps_gated_yes_positions() {
    let ask = FlowAsk::ask(0.5);
    let got = block_on(filter_set(
        &client(vec![Ok(yes(0.9)), Ok(no(0.9)), Ok(yes(0.8))]),
        &items(),
        "relevant?",
        &ask,
        FilterFallback::KeepAll,
    ));
    assert_eq!(got, vec![0, 2]);
    // A gate above the winners filters everything.
    let strict = FlowAsk::ask(0.95);
    let got = block_on(filter_set(
        &client(vec![Ok(yes(0.9)), Ok(yes(0.9)), Ok(yes(0.9))]),
        &items(),
        "relevant?",
        &strict,
        FilterFallback::KeepAll,
    ));
    assert_eq!(got, Vec::<usize>::new());
}

#[test]
fn filter_set_fallback_rules() {
    let ask = FlowAsk::ask(0.5);
    // Per-index error resolves via fallback.
    let got = block_on(filter_set(
        &client(vec![
            Ok(yes(0.9)),
            Err(DecisionError::Unavailable("down".into())),
            Ok(no(0.9)),
        ]),
        &items(),
        "relevant?",
        &ask,
        FilterFallback::KeepAll,
    ));
    assert_eq!(got, vec![0, 1]);
    let got = block_on(filter_set(
        &client(vec![
            Ok(yes(0.9)),
            Err(DecisionError::Unavailable("down".into())),
            Ok(no(0.9)),
        ]),
        &items(),
        "relevant?",
        &ask,
        FilterFallback::KeepNone,
    ));
    assert_eq!(got, vec![0]);
    // Empty input stays empty under either fallback.
    assert!(
        block_on(filter_set(
            &canned(yes(0.9)),
            &[],
            "relevant?",
            &ask,
            FilterFallback::KeepAll
        ))
        .is_empty()
    );
}

#[test]
fn partition_set_splits_pass_and_fail() {
    let ask = FlowAsk::ask(0.5);
    let (pass, fail) = block_on(partition_set(
        &client(vec![Ok(yes(0.9)), Ok(no(0.9)), Ok(yes(0.9))]),
        &items(),
        "relevant?",
        &ask,
        FilterFallback::KeepAll,
    ));
    assert_eq!(pass, vec![0, 2]);
    assert_eq!(fail, vec![1]);
}

#[test]
fn filter_set_batches_large_inputs_in_order() {
    // 70 items span 3 internal batches (32+32+6): order preserved,
    // no truncation, completion across chunks.
    let ask = FlowAsk::ask(0.5);
    let items: Vec<SetItem> = (0..70)
        .map(|i| SetItem {
            id: format!("id{i}"),
            text: format!("text {i}"),
        })
        .collect();
    let script: Vec<Result<Decision, DecisionError>> = (0..70).map(|_| Ok(yes(0.9))).collect();
    let got = block_on(filter_set(
        &client(script),
        &items,
        "relevant?",
        &ask,
        FilterFallback::KeepAll,
    ));
    assert_eq!(got, (0..70).collect::<Vec<_>>());
}

#[test]
fn mask_algebra_is_set_algebra() {
    use fluent_llm::decision::{try_mask_and, try_mask_or};
    let a = [true, true, false, false];
    let b = [true, false, true, false];
    assert_eq!(
        try_mask_and(&a, &b).expect("lengths match"),
        vec![true, false, false, false]
    );
    assert_eq!(
        try_mask_or(&a, &b).expect("lengths match"),
        vec![true, true, true, false]
    );
    assert_eq!(mask_not(&a), vec![false, false, true, true]);
    // Checked variants fail instead of truncating.
    assert!(try_mask_and(&a, &b).is_ok());
    assert!(try_mask_and(&[true], &[true, false]).is_err());
    assert!(try_mask_or(&[true], &[true, false]).is_err());
}

#[test]
#[allow(deprecated)]
fn deprecated_mask_shims_truncate_like_before() {
    // The truncating shims keep their legacy behavior exactly: same
    // lengths zip element-wise, mismatched lengths truncate to the
    // shorter input. New code uses `try_mask_and`/`try_mask_or`/`mask_not`.
    use fluent_llm::decision::{
        mask_and, mask_and_truncating, mask_or, mask_or_truncating, try_mask_not,
    };
    let a = [true, true, false, false];
    let b = [true, false, true, false];
    assert_eq!(mask_and(&a, &b), vec![true, false, false, false]);
    assert_eq!(mask_or(&a, &b), vec![true, true, true, false]);
    assert_eq!(try_mask_not(&a), vec![false, false, true, true]);
    assert_eq!(mask_and_truncating(&[true], &[true, false]), vec![true]);
    assert_eq!(mask_or_truncating(&[true], &[true, false]), vec![true]);
}

#[test]
fn vtable_resolve_agrees_with_switch_matching() {
    // Pure resolve and async dispatch share exact-then-case-insensitive
    // matching: `"YES"` selects a `"yes"` arm in both.
    let table = VTable::new().arm(["yes"], 1).arm(["no"], 2);
    assert_eq!(dispatch(&choice("YES", 0.9), &table), Some(&1));
    assert_eq!(table.resolve("YES"), Some(&1));
    assert_eq!(table.arm_index("NO"), Some(1));
}

#[test]
fn semantic_any_reports_dropped_errors() {
    use fluent_llm::decision::semantic_any_with_stats;
    let ask = FlowAsk::ask(0.5);
    let (matched, errors) = block_on(semantic_any_with_stats(
        &canned(yes(0.9)),
        "st",
        &["q?".to_string()],
        &ask,
    ));
    assert!(matched);
    assert_eq!(errors, 0);
}

// ── sort iteration ────────────────────────────────────────────────────────

fn sort_items() -> Vec<SortItem> {
    vec![
        SortItem {
            id: "a".into(),
            text: "alpha".into(),
        },
        SortItem {
            id: "b".into(),
            text: "beta".into(),
        },
        SortItem {
            id: "c".into(),
            text: "gamma".into(),
        },
    ]
}

#[test]
fn sort_positions_orders_by_expected_rung() {
    let ask = FlowAsk::ask(0.5);
    // b scores 5, a scores 3, c scores 1.
    let got = block_on(sort_positions(
        &client(vec![
            Ok(score("3", 0.8)),
            Ok(score("5", 0.9)),
            Ok(score("1", 0.8)),
        ]),
        "st",
        &sort_items(),
        &ask,
    ));
    assert_eq!(got, vec![1, 0, 2]);
}

#[test]
fn sort_positions_fails_open_to_input_order() {
    let ask = FlowAsk::ask(0.5);
    let got = block_on(sort_positions(
        &client(vec![Err(DecisionError::Unavailable("down".into()))]),
        "st",
        &sort_items(),
        &ask,
    ));
    assert_eq!(got, vec![0, 1, 2]);
    assert!(block_on(sort_positions(&canned(score("5", 0.9)), "st", &[], &ask)).is_empty());
}

#[test]
fn ranked_streams_in_order_with_scores() {
    let mut ranked = Ranked::from_positions(vec!["a", "b", "c"], &[2, 0, 1]);
    assert_eq!(ranked.len(), 3);
    assert_eq!(ranked.next(), Some(("c", 0.0)));
    assert_eq!(ranked.next(), Some(("a", 0.0)));
    assert_eq!(ranked.next(), Some(("b", 0.0)));
    assert_eq!(ranked.next(), None);
    assert!(ranked.is_empty());
    // Unknown indices are dropped, not panicked on.
    let ranked = Ranked::from_positions(vec!["a"], &[0, 9]);
    assert_eq!(ranked.len(), 1);
    let scored = Ranked::new(vec![("x", 0.9), ("y", 0.1)]);
    assert_eq!(scored.scores(), vec![0.9, 0.1]);
    assert_eq!(scored.len(), 2);
    // With-dropped variant reports out-of-range and never-referenced items.
    let (ranked, dropped) = Ranked::from_positions_with_dropped(vec!["a", "b"], &[1, 9]);
    assert_eq!(ranked.len(), 1);
    assert!(dropped.contains(&9));
    assert!(dropped.contains(&0));
}

#[test]
fn switch_and_switch_ref_agree_on_winner() {
    // One resolve core behind both runners: the same winner must pick
    // the same arm through the one-shot and the borrowed tables.
    use fluent_llm::decision::switch_ref;
    let ask = FlowAsk::ask(0.5);
    let one_shot = VTable::new()
        .arm(
            ["red"],
            handler_fn(|d: Decision| async move { format!("R:{}", d.label) }),
        )
        .arm(
            ["blue"],
            handler_fn(|_: Decision| async move { "B".to_string() }),
        );
    let (out, decision) = block_on(switch(
        &client(vec![Ok(choice("blue", 0.9))]),
        "st",
        "pick?",
        one_shot,
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(out, "B");
    assert_eq!(decision.expect("decision").label, "blue");
    let handler = Arc::new(|d: Decision| {
        Box::pin(async move { format!("H:{}", d.label) })
            as std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send>>
    });
    let arm = VTable::new()
        .arm(["red"], Arc::clone(&handler))
        .arm(["blue"], Arc::clone(&handler));
    let (out, decision) = block_on(switch_ref(
        &client(vec![Ok(choice("blue", 0.9))]),
        "st",
        "pick?",
        &arm,
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(out, "H:blue");
    assert_eq!(decision.expect("decision").label, "blue");
}

#[test]
fn switch_below_gate_resolves_default_without_decision() {
    let ask = FlowAsk::ask(0.8);
    let table = VTable::new()
        .arm(
            ["red"],
            handler_fn(|_: Decision| async move { "R".to_string() }),
        )
        .arm(
            ["blue"],
            handler_fn(|_: Decision| async move { "B".to_string() }),
        );
    let (out, decision) = block_on(switch(
        &client(vec![Ok(choice("blue", 0.6))]),
        "st",
        "pick?",
        table,
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(out, "dflt");
    assert!(decision.is_none());
}

#[test]
fn switch_rejects_degraded_high_mass() {
    let ask = FlowAsk::ask(0.5);
    let mut degraded = choice("blue", 0.95);
    degraded.degraded = true;
    let table = VTable::new()
        .arm(
            ["red"],
            handler_fn(|_: Decision| async move { "R".to_string() }),
        )
        .arm(
            ["blue"],
            handler_fn(|_: Decision| async move { "B".to_string() }),
        );
    let (out, decision) = block_on(switch(
        &client(vec![Ok(degraded)]),
        "st",
        "pick?",
        table,
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(out, "dflt");
    assert!(decision.is_none());
}

#[test]
fn confidence_act_rejects_degraded_and_below_bar() {
    use fluent_llm::decision::confidence_act;
    let high = choice("a", 0.9);
    assert!(confidence_act(&high, 0.8));
    let low = choice("a", 0.6);
    assert!(!confidence_act(&low, 0.8));
    let mut degraded = choice("a", 0.95);
    degraded.degraded = true;
    assert!(!confidence_act(&degraded, 0.5));
}

/// One arm with many labels tournaments explicitly: 12 labels chunk
/// 10+2, winners meet once — exactly 3 model calls, never a silent
/// extra round. `_many` is the explicit cost choice; one-call `switch`
/// stays one-call (see `switch_runs_winning_arm`).
#[test]
fn switch_many_twelve_labels_costs_three_calls() {
    let ask = FlowAsk::ask(0.5);
    let mut table = VTable::new();
    for i in 0..12 {
        let label = format!("A{i}");
        table = table.arm(
            [label],
            handler_fn(|d: Decision| async move { format!("W:{}", d.label) }),
        );
    }
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        // Chunk 1 (A0..A9) winner, chunk 2 (A10..A11) winner, final.
        Ok(choice("A3", 0.9)),
        Ok(choice("A11", 0.9)),
        Ok(choice("A11", 0.9)),
    ]));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend.clone());
    let (out, decision) = block_on(switch_with(
        &client,
        "st",
        "pick?",
        table,
        &ask,
        &SwitchOptions {
            hierarchical: true,
            ..SwitchOptions::default()
        },
        "dflt".to_string(),
    ));
    assert_eq!(out, "W:A11");
    assert_eq!(decision.expect("decision").label, "A11");
    assert_eq!(backend.prompts().len(), 3, "two chunks plus final");
}

/// A faulted rank fails loudly: the first transport error fails the
/// whole rank, never a silent partial ordering.
#[test]
fn rank_score_transport_error_fails_loudly() {
    use fluent_llm::decision::{QuestionSpec, rank_score};
    let scale = QuestionSpec::new()
        .id("s".to_string())
        .version(1)
        .kind("score".to_string())
        .prompt_template("Rate.".to_string())
        .options_csv("1,2,3,4,5".to_string())
        .act_threshold(0.5)
        .review_threshold(0.0)
        .timeout_ms(1000)
        .cacheable(false)
        .build();
    let err = block_on(rank_score(
        &client(vec![Err(DecisionError::Unavailable("down".into()))]),
        &scale,
        "st",
        &["item".to_string()],
        None,
    ))
    .expect_err("transport failure fails the rank");
    assert!(matches!(err, DecisionError::Unavailable(_)));
}

/// Sticky degradation across rotations is preserved end to end: any
/// degraded rotation degrades the aggregate the caller merges.
#[test]
fn aggregated_rotation_keeps_degraded_sticky() {
    use fluent_llm::decision::{aggregate_rotations, rotation_agreement};
    let mut bad = choice("A", 0.7);
    bad.degraded = true;
    let merged = aggregate_rotations(&[choice("A", 0.8), bad]).expect("merge");
    assert!(merged.degraded, "mixed evidence never reads clean");
    assert!(!rotation_agreement(&[choice("A", 0.8), choice("B", 0.8)]));
}

#[test]
fn switch_stable_rotates_options_across_rotations() {
    let backend = Arc::new(ScriptedDecideBackend::canned(choice("A", 0.9)));
    let probe = Arc::clone(&backend);
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let ask = FlowAsk::ask(0.5);
    let table = VTable::new().arm(
        ["A", "B", "C", "D"],
        handler_fn(|d: Decision| async move { d.label.clone() }),
    );
    let (out, decision) = block_on(switch_with(
        &client,
        "st",
        "pick?",
        table,
        &ask,
        &SwitchOptions {
            rotations: Some((3, 7)),
            ..SwitchOptions::default()
        },
        "dflt".to_string(),
    ));
    assert_eq!(out, "A");
    assert!(decision.is_some());
    let requests = probe.requests();
    assert_eq!(requests.len(), 3, "three rotations send three requests");
    let orders: Vec<Vec<String>> = requests
        .iter()
        .map(|r| r.options.iter().map(|o| o.label.clone()).collect())
        .collect();
    assert!(
        !(orders[0] == orders[1] && orders[1] == orders[2]),
        "rotations must permute options, got {orders:?}"
    );
}

#[test]
fn switch_many_tournaments_over_cap_label_sets() {
    // 2 arms x 6 labels = 12 labels: over the single-token cap, so the
    // tournament must run and select the winning arm (not refuse on the
    // arm count of 2). Chunk winners differ so the final round stays a
    // valid distinct ballot.
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(choice("L0", 0.9)),
        Ok(choice("M4", 0.9)),
        Ok(choice("L0", 0.9)),
    ]));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let ask = FlowAsk::ask(0.5);
    let table = VTable::new()
        .arm(
            ["L0", "L1", "L2", "L3", "L4", "L5"],
            handler_fn(|_: Decision| async move { "left".to_string() }),
        )
        .arm(
            ["M0", "M1", "M2", "M3", "M4", "M5"],
            handler_fn(|_: Decision| async move { "right".to_string() }),
        );
    let (out, decision) = block_on(switch_with(
        &client,
        "st",
        "pick?",
        table,
        &ask,
        &SwitchOptions {
            hierarchical: true,
            ..SwitchOptions::default()
        },
        "dflt".to_string(),
    ));
    assert_eq!(out, "left");
    assert_eq!(decision.expect("decision").label, "L0");
}

/// Deprecated shims delegate byte-identically to the canonical entry:
/// `switch_reasoned`/`switch_gated(_reasoned)` match `switch_with`
/// outcomes, `switch_stable` matches the rotations axis, `switch_many`
/// matches the hierarchical axis.
#[test]
#[allow(deprecated)]
fn deprecated_switch_shims_match_switch_with() {
    use fluent_llm::decision::{switch_many, switch_reasoned, switch_stable};
    let ask = FlowAsk::ask(0.5);
    let table = || {
        VTable::new()
            .arm(
                ["red"],
                handler_fn(|d: Decision| async move { format!("R:{}", d.label) }),
            )
            .arm(
                ["blue"],
                handler_fn(|_: Decision| async move { "B".to_string() }),
            )
    };
    // Plain shims agree with the canonical entry.
    let outcome = block_on(switch_reasoned(
        &client(vec![Ok(choice("blue", 0.9))]),
        "st",
        "pick?",
        table(),
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(outcome.output, "B");
    assert_eq!(outcome.decision.expect("decision").label, "blue");
    assert!(outcome.unasked.is_none());
    // Rotations axis.
    let (out, _) = block_on(switch_stable(
        &client(vec![Ok(choice("blue", 0.8)), Ok(choice("blue", 0.7))]),
        "st",
        "pick?",
        table(),
        &ask,
        2,
        7,
        "dflt".to_string(),
    ));
    assert_eq!(out, "B");
    // Hierarchical axis.
    let mut big = VTable::new();
    for i in 0..12 {
        let label = format!("A{i}");
        big = big.arm(
            [label],
            handler_fn(|d: Decision| async move { format!("W:{}", d.label) }),
        );
    }
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(choice("A3", 0.9)),
        Ok(choice("A11", 0.9)),
        Ok(choice("A11", 0.9)),
    ]));
    let hclient = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let (out, decision) = block_on(switch_many(
        &hclient,
        "st",
        "pick?",
        big,
        &ask,
        "dflt".to_string(),
    ));
    assert_eq!(out, "W:A11");
    assert_eq!(decision.expect("decision").label, "A11");
}

/// `SwitchOptions` covers every dispatch axis through the single canonical
/// `switch` entry: plain dispatch, calibrated-gate authorization,
/// order-debiasing rotations, and the over-cap hierarchical tournament.
#[test]
fn switch_options_covers_all_axes_through_single_entry() {
    use fluent_llm::decision::{SwitchOptions, switch_with};
    let ask = FlowAsk::ask(0.5);
    let table = || {
        VTable::new()
            .arm(
                ["red"],
                handler_fn(|_: Decision| async move { "R".to_string() }),
            )
            .arm(
                ["blue"],
                handler_fn(|_: Decision| async move { "B".to_string() }),
            )
    };
    // Plain: no gate, no rotations, no hierarchy — dispatches the winner.
    let (out, decision) = block_on(switch_with(
        &client(vec![Ok(choice("blue", 0.9))]),
        "st",
        "pick?",
        table(),
        &ask,
        &SwitchOptions::default(),
        "dflt".to_string(),
    ));
    assert_eq!(out, "B");
    assert_eq!(decision.expect("decision").label, "blue");
    // Rotations axis: merged mass dispatches through the same entry.
    let (out, _) = block_on(switch_with(
        &client(vec![Ok(choice("blue", 0.8)), Ok(choice("blue", 0.7))]),
        "st",
        "pick?",
        table(),
        &ask,
        &SwitchOptions {
            rotations: Some((2, 7)),
            ..SwitchOptions::default()
        },
        "dflt".to_string(),
    ));
    assert_eq!(out, "B");
    // Hierarchical axis: 12 labels tournament through the same entry —
    // exactly 3 model calls, never a silent extra round.
    let mut big = VTable::new();
    for i in 0..12 {
        let label = format!("A{i}");
        big = big.arm(
            [label],
            handler_fn(|d: Decision| async move { format!("W:{}", d.label) }),
        );
    }
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(choice("A3", 0.9)),
        Ok(choice("A11", 0.9)),
        Ok(choice("A11", 0.9)),
    ]));
    let mut hclient = LlmClient::new("http://127.0.0.1:9", "stub");
    hclient.decider.decide_backend = Some(backend.clone());
    let (out, decision) = block_on(switch_with(
        &hclient,
        "st",
        "pick?",
        big,
        &ask,
        &SwitchOptions {
            hierarchical: true,
            ..SwitchOptions::default()
        },
        "dflt".to_string(),
    ));
    assert_eq!(out, "W:A11");
    assert_eq!(decision.expect("decision").label, "A11");
    assert_eq!(backend.prompts().len(), 3);
    // Gate axis: the default carries no gate, so plain dispatch is
    // unaffected by authorization. Gated authorization against a
    // calibrated gate is pinned in decision_gate_calibration (M6).
    assert!(SwitchOptions::default().gate.is_none());
    assert!(SwitchOptions::default().rotations.is_none());
    assert!(!SwitchOptions::default().hierarchical);
}
