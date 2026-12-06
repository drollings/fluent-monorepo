//! Logic-flow combinators over decision models: `switch`/match dispatch
//! tables (vtables), boolean gates, set operations, and score-ordered
//! iteration.
//!
//! `flow` owns the single-question call shapes; this module owns their
//! *composition* into program flow — the "semantic if" generalized to the
//! constructs an orchestrator actually writes: multi-arm dispatch, `and`/`or`
//! over evidence, set filtering/partitioning, and ranked iteration.
//!
//! Design rules (shared with `flow` and `bulk`):
//! - One model call per question per pass: `semantic_all`/`semantic_any`,
//!   `filter_set`, and `sort_positions` each fan out through a single
//!   `decide_bulk` batch. Order-debiasing costs extra passes, so it is
//!   opt-in (`switch_stable`), never default.
//! - Fail-closed with caller-visible defaults: transport and validation
//!   failures resolve to the caller's default (or the documented
//!   fail-open for filters, where dropping data would be worse).
//! - Owned, monomorphized tables: dispatch arms are owned `Vec`s of
//!   label/handler pairs, resolved by the first matching arm — the same
//!   no-vtable-in-the-hot-path discipline as
//!   `fluent_wvr::ladder::first_accept_in_order`. The only trait objects
//!   here are caller-provided handlers (`Arc<dyn WvrComponent>` in the
//!   component binding).
//! - Pure dispatch is sync and total: [`VTable::resolve`] never sends.
//!   Only the `switch` runners and the batch gates are `async`.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use fluent_wvr::WvrComponent;

use crate::client::LlmClient;
use crate::decision::{
    BulkAdmission, BulkPool, CalibratedGate, DecidePool, Decision, FlowAsk, Question,
    QuestionError, QuestionSpec, UnaskedReason, confidence_act, decide_aggregated, decide_bulk,
    match_text_label, rank_score, validate_ballot,
};

/// One [`VArm`] dispatch-table arm: the labels that select it plus its handler.
///
/// Labels match a decision winner case-insensitively after trimming
/// (same contract as the `switch` runners): decoders normalize case, so
/// `"YES"` selects a `"yes"` arm. Exact matches win first; the fallback
/// is ASCII case-insensitive.
#[derive(Debug)]
pub struct VArm<H> {
    /// Closed labels selecting this arm.
    pub labels: Vec<String>,
    /// Handler run when this arm wins.
    pub handler: H,
}

impl<H> VArm<H> {
    /// One arm over `labels` with its `handler`.
    pub fn new(labels: Vec<String>, handler: H) -> Self {
        Self { labels, handler }
    }
}

/// Single arm-matching predicate: exact match first, then ASCII
/// case-insensitive after trimming. One home so `VTable::resolve`
/// and `VTable::arm_index` cannot drift.
fn arm_matches<H>(arm: &VArm<H>, label: &str) -> bool {
    if arm.labels.iter().any(|l| l == label) {
        return true;
    }
    arm.labels
        .iter()
        .any(|l| crate::decision::match_text_label(label, &[l.as_str()]).is_some())
}

/// Ordered dispatch table (vtable): first matching arm wins.
/// Two justified shapes: `VTable<SwitchFn>` one-shot via `switch`,
/// `VTable<Arc<F>>` reusable via `switch_ref`.
#[derive(Debug, Default)]
pub struct VTable<H> {
    arms: Vec<VArm<H>>,
}

impl<H> VTable<H> {
    /// Empty table.
    #[must_use]
    pub fn new() -> Self {
        Self { arms: Vec::new() }
    }

    /// Push one arm over `labels` with its `handler` (builder style).
    #[must_use]
    pub fn arm(mut self, labels: impl IntoIterator<Item = impl Into<String>>, handler: H) -> Self {
        self.arms.push(VArm {
            labels: labels.into_iter().map(Into::into).collect(),
            handler,
        });
        self
    }

    /// First arm whose labels contain `label`, else `None`.
    /// Pure: never sends, never fails. Exact match first, then ASCII
    /// case-insensitive after trimming — the same contract `switch`
    /// uses, so pure `resolve` and async dispatch agree.
    #[must_use]
    pub fn resolve(&self, label: &str) -> Option<&H> {
        self.arm_index(label).map(|i| &self.arms[i].handler)
    }

    /// [`resolve`](Self::resolve) with a caller default on miss.
    #[must_use]
    pub fn resolve_or<'a>(&'a self, label: &str, default: &'a H) -> &'a H {
        self.resolve(label).unwrap_or(default)
    }

    /// Union of arm labels in first-seen order (the choice ballot).
    #[must_use]
    pub fn labels(&self) -> Vec<String> {
        let mut out = Vec::new();
        for arm in &self.arms {
            for label in &arm.labels {
                if !out.contains(label) {
                    out.push(label.clone());
                }
            }
        }
        out
    }

    /// Arm index whose labels contain `label`, else `None`. Same
    /// exact-then-case-insensitive contract as [`resolve`](Self::resolve).
    #[must_use]
    pub fn arm_index(&self, label: &str) -> Option<usize> {
        self.arms.iter().position(|arm| arm_matches(arm, label))
    }

    /// Number of arms.
    #[must_use]
    pub fn len(&self) -> usize {
        self.arms.len()
    }

    /// True when the table holds no arms.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.arms.is_empty()
    }

    /// Consume the table into its arms in order (for one-shot dispatch).
    /// Prefer [`switch_ref`] with a
    /// borrowed table when the ballot is reused across calls.
    #[must_use]
    pub fn into_arms(self) -> Vec<VArm<H>> {
        self.arms
    }

    /// Borrow arms in order without consuming the table.
    #[must_use]
    pub fn arms(&self) -> &[VArm<H>] {
        &self.arms
    }
}

/// [`dispatch`]: resolve a decision's winner through a table. Pure: never sends.
#[must_use]
pub fn dispatch<'a, H>(decision: &Decision, table: &'a VTable<H>) -> Option<&'a H> {
    table.resolve(&decision.label)
}

/// [`dispatch_component`]: resolve a decision's winner to a shared component. Pure: clones the
/// winning arm's `Arc`, never sends, never executes.
#[must_use]
pub fn dispatch_component(
    decision: &Decision,
    table: &VTable<Arc<dyn WvrComponent>>,
) -> Option<Arc<dyn WvrComponent>> {
    table.resolve(&decision.label).map(Arc::clone)
}

/// Boxed one-shot async handler for [`switch`]: takes the winning
/// decision, produces the arm output.
///
/// Each closure has its own type, so arms holding different closures
/// cannot share one `VTable<F>` generic — wrap each closure with
/// [`handler_fn`] and the table stays homogeneous and low-boilerplate.
pub type SwitchFn<R> = Box<dyn FnOnce(Decision) -> Pin<Box<dyn Future<Output = R> + Send>> + Send>;

/// Wrap an async closure into a [`SwitchFn`] for table arms.
#[must_use]
pub fn handler_fn<F, Fut, R>(run: F) -> SwitchFn<R>
where
    F: FnOnce(Decision) -> Fut + Send + 'static,
    Fut: Future<Output = R> + Send + 'static,
{
    Box::new(|decision| Box::pin(run(decision)) as Pin<Box<dyn Future<Output = R> + Send>>)
}

fn choice_spec_for(id: &str, version: u64, options_csv: &str, ask: &FlowAsk) -> QuestionSpec {
    super::prompts::pack_aware_spec(
        id,
        version,
        "choice",
        "Pick one.",
        options_csv,
        ask.act,
        ask.timeout_ms,
        ask.pack.as_ref(),
    )
}

/// Outcome of `switch_reasoned`: the arm output, the decision, and —
/// when no arm ran — why nothing was asked.
#[derive(Debug)]
pub struct SwitchOutcome<R> {
    /// Winning arm's output, or the caller default when no arm ran.
    pub output: R,
    /// The settling decision (`None` when no winner cleared the gate or
    /// nothing was asked).
    pub decision: Option<Decision>,
    /// Why nothing ran (`None` when an arm was asked).
    pub unasked: Option<UnaskedReason>,
}

/// Dispatch axes for the canonical [`switch_with`] entry: plain
/// confidence dispatch, calibrated-gate authorization, order-debiasing
/// rotations, and the over-cap hierarchical tournament. Axes compose:
/// a gated rotation tournament is one call, not three entry points.
#[derive(Debug, Clone, Copy, Default)]
pub struct SwitchOptions<'a> {
    /// Task-value authorization: when set, the winning arm runs only if
    /// the gate authorizes the decision. A confident-but-uncalibrated
    /// winner resolves `(default, None)` with a `Gate` reason.
    pub gate: Option<&'a CalibratedGate>,
    /// Order-debiasing: `(rotations, seed)` renderings decided and merged
    /// by mass sum before dispatch. Spends `rotations`× calls.
    pub rotations: Option<(usize, u64)>,
    /// Over-cap tournament: at-or-under-cap tables dispatch in one call,
    /// over-cap tables tournament through the shared
    /// `route_hierarchical` core.
    pub hierarchical: bool,
}

/// Canonical dispatch: one choice call over a table's ballot (plus the
/// selected [`SwitchOptions`] axes), then the winning arm's handler.
/// Only winners clearing `ask.act` — and, when set, `options.gate` —
/// dispatch; below-gate winners resolve `(default, None)`. Unknown
/// winners clearing the bars return `(default, Some(decision))`;
/// invalid tables and transport failures return `(default, None)`.
///
/// The ballot is the table's label union (a valid Choice spec is
/// required); an out-of-range table never sends. Takes the table by
/// value because handlers are `FnOnce` (one-shot by construction);
/// reuse the ballot across calls via pure [`VTable::resolve`] /
/// [`dispatch`], which borrow.
pub async fn switch_with<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    options: &SwitchOptions<'_>,
    default: R,
) -> (R, Option<Decision>) {
    let outcome = switch_with_reasoned(client, state, question, table, ask, options, default).await;
    (outcome.output, outcome.decision)
}

/// Reasoned [`switch_with`]: like [`switch_with`], but records why
/// nothing ran — over-cap ballot, invalid spec, below-gate winner, or
/// transport failure — so callers can tell "never asked" from "asked
/// but doubtful". The gate is producer self-doubt, never a correctness
/// claim.
pub(crate) async fn switch_with_reasoned<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    options: &SwitchOptions<'_>,
    default: R,
) -> SwitchOutcome<R> {
    // Only the over-cap arm is gated here: a one-label table is still a
    // valid Choice spec (unknown winners report with their decision), so
    // short ballots fall through to spec validation below. The shared
    // validator stays the single home for the range itself.
    if let Err(QuestionError::OverCap(_)) = validate_ballot(table.labels().len()) {
        if !options.hierarchical {
            return SwitchOutcome {
                output: default,
                decision: None,
                unasked: Some(UnaskedReason::OverCap(table.labels().len())),
            };
        }
        return switch_tournament(client, state, question, table, ask, options, default).await;
    }
    if let Some((rotations, seed)) = options.rotations {
        return switch_rotated(
            client, state, question, table, ask, options, rotations, seed, default,
        )
        .await;
    }
    let option_list = table.labels().join(",");
    let spec = choice_spec_for(
        &format!("{}:switch", ask.id),
        ask.version,
        &option_list,
        ask,
    );
    if let Err(detail) = spec.validate() {
        return SwitchOutcome {
            output: default,
            decision: None,
            unasked: Some(UnaskedReason::Invalid(detail.to_string())),
        };
    }
    run_switch(client, state, question, &spec, table, ask, options, default).await
}

/// Rotations axis of [`switch_with`]: `rotations` renderings with seeds
/// `seed..` decided and merged by mass sum before dispatch. Spends
/// `rotations`× calls — use where position bias was measured, not by
/// default. Same gate as the plain path; a zero count resolves
/// `(default, None)` without sending.
async fn switch_rotated<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    options: &SwitchOptions<'_>,
    rotations: usize,
    seed: u64,
    default: R,
) -> SwitchOutcome<R> {
    let option_list = table.labels().join(",");
    let mut spec = choice_spec_for(
        &format!("{}:switch", ask.id),
        ask.version,
        &option_list,
        ask,
    );
    // Order-debiasing only works when rotations permute the ballot:
    // force shuffle so the aggregate is not N copies of one rendering.
    spec.rotation = "shuffle".to_string();
    if spec.validate().is_err() || rotations == 0 {
        return SwitchOutcome {
            output: default,
            decision: None,
            unasked: Some(UnaskedReason::Invalid(
                "invalid rotation ballot".to_string(),
            )),
        };
    }
    let merged = decide_aggregated(client, &spec, state, question, rotations, seed, None).await;
    let Ok(decision) = merged else {
        return SwitchOutcome {
            output: default,
            decision: None,
            unasked: Some(UnaskedReason::Transport),
        };
    };
    settle_table(table, decision, ask.act, options, default).await
}

/// Tournament axis of [`switch_with`]: over-cap tables tournament
/// through the shared `route_hierarchical` core (never a second
/// tournament). Same gate as the plain path; best-effort caveat
/// applies (weak chunk winner can eliminate a strong runner-up).
async fn switch_tournament<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    options: &SwitchOptions<'_>,
    default: R,
) -> SwitchOutcome<R> {
    let option_list = table.labels().join(",");
    let spec = choice_spec_for(
        &format!("{}:switch", ask.id),
        ask.version,
        &option_list,
        ask,
    );
    // Over-cap ballots cannot validate as one question by design; the
    // tournament below validates each chunk.
    let winner = crate::decision::route_hierarchical(client, &spec, state, question, None).await;
    let Ok(decision) = winner else {
        return SwitchOutcome {
            output: default,
            decision: None,
            unasked: Some(UnaskedReason::Transport),
        };
    };
    settle_table(table, decision, ask.act, options, default).await
}

/// Single dispatch-table settlement shared by every [`switch_with`]
/// axis: the one home for gate-then-arm resolution. Below-gate winners
/// and unauthorized winners resolve to the default with a `Gate` reason;
/// unknown winners clearing both bars report `(default, Some(decision))`;
/// the winning arm runs with the decision.
async fn settle_table<R>(
    table: VTable<SwitchFn<R>>,
    decision: Decision,
    act: f64,
    options: &SwitchOptions<'_>,
    default: R,
) -> SwitchOutcome<R> {
    // The bar is producer self-doubt (see `FlowAsk`): a doubtful winner
    // is not a result, and an unauthorized winner never acts.
    if !confidence_act(&decision, act)
        || options.gate.is_some_and(|gate| !gate.authorizes(&decision))
    {
        return SwitchOutcome {
            output: default,
            decision: None,
            unasked: Some(UnaskedReason::Gate),
        };
    }
    // `arm_index` over borrowed arms, then remove the winner
    // so the `FnOnce` handler moves out without consuming siblings.
    let pos = table.arm_index(&decision.label);
    match pos {
        Some(i) => {
            let mut arms = table.into_arms();
            let arm = arms.swap_remove(i);
            // `swap_remove` reorders; only the winner is used.
            let output = (arm.handler)(decision.clone());
            SwitchOutcome {
                output: output.await,
                decision: Some(decision),
                unasked: None,
            }
        }
        None => SwitchOutcome {
            output: default,
            decision: Some(decision),
            unasked: None,
        },
    }
}

/// [`switch`]: dispatch one choice call over a table's ballot and run the winning
/// arm's handler with the decision. Only winners clearing `ask.act`
/// dispatch; below-gate winners resolve `(default, None)`. Unknown
/// winners clearing the bar return `(default, Some(decision))`;
/// invalid tables and transport failures return `(default, None)` —
/// the caller's fail-closed default. Use [`switch_with`] with
/// [`SwitchOptions`] for the gated, rotated, or hierarchical axes.
///
/// The ballot is the table's label union (a valid Choice spec is
/// required); an out-of-range table never sends. Takes the table by
/// value because handlers are `FnOnce` (one-shot by construction);
/// reuse the ballot across calls via pure [`VTable::resolve`] /
/// [`dispatch`], which borrow.
pub async fn switch<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    default: R,
) -> (R, Option<Decision>) {
    switch_with(
        client,
        state,
        question,
        table,
        ask,
        &SwitchOptions::default(),
        default,
    )
    .await
}

/// Reasoned [`switch`]: like [`switch`], but records why nothing ran —
/// over-cap ballot, invalid spec, below-gate winner, or transport
/// failure — so callers can tell "never asked" from "asked but
/// doubtful". The gate is producer self-doubt, never a correctness
/// claim.
///
/// Prefer [`switch_with`]: this shim exists for external callers that
/// match on the reason.
#[deprecated(note = "use `switch_with` with `SwitchOptions::default()`")]
pub async fn switch_reasoned<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    default: R,
) -> SwitchOutcome<R> {
    switch_with_reasoned(
        client,
        state,
        question,
        table,
        ask,
        &SwitchOptions::default(),
        default,
    )
    .await
}

/// Gated [`switch`]: like [`switch`], but the winning arm runs only when
/// the calibrated gate authorizes the decision for task-value use. A
/// confident-but-uncalibrated winner resolves `(default, None)` with a
/// `Gate` reason (fail-closed toward inaction); unknown winners clearing
/// both bars still return `(default, Some(decision))`.
///
/// Prefer [`switch_with`]: this shim exists for external callers only.
#[deprecated(note = "use `switch_with` with `SwitchOptions { gate, .. }`")]
pub async fn switch_gated<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    gate: &CalibratedGate,
    default: R,
) -> (R, Option<Decision>) {
    switch_with(
        client,
        state,
        question,
        table,
        ask,
        &SwitchOptions {
            gate: Some(gate),
            ..SwitchOptions::default()
        },
        default,
    )
    .await
}

/// Reasoned [`switch_gated`]: like [`switch_reasoned`], but dispatch
/// additionally requires gate authorization.
///
/// Prefer [`switch_with`]: this shim exists for external callers only.
#[deprecated(note = "use `switch_with` with `SwitchOptions { gate, .. }`")]
pub async fn switch_gated_reasoned<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    gate: &CalibratedGate,
    default: R,
) -> SwitchOutcome<R> {
    switch_with_reasoned(
        client,
        state,
        question,
        table,
        ask,
        &SwitchOptions {
            gate: Some(gate),
            ..SwitchOptions::default()
        },
        default,
    )
    .await
}

/// [`switch_ref`]: borrowed-table `switch` for reusable ballots with cloneable handlers.
/// `FnOnce` handlers cannot rerun from a borrow, so this variant clones
/// an `Arc`-wrapped handler per call; use plain [`switch`] for inline
/// `handler_fn` closures. Same gate as [`switch`]: below-bar winners
/// resolve `(default, None)`. Asks one judgment through the client's
/// native async seam (no pool is built for one question).
pub async fn switch_ref<R, F>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: &VTable<std::sync::Arc<F>>,
    ask: &FlowAsk,
    default: R,
) -> (R, Option<Decision>)
where
    F: Fn(Decision) -> std::pin::Pin<Box<dyn Future<Output = R> + Send>> + Send + Sync + 'static,
{
    let option_list = table.labels().join(",");
    let spec = choice_spec_for(
        &format!("{}:switch", ask.id),
        ask.version,
        &option_list,
        ask,
    );
    if spec.validate().is_err() {
        return (default, None);
    }
    let asked = Question {
        spec: &spec,
        state,
        question,
    };
    match client.decide_async(&asked).await {
        Ok(decision) if confidence_act(&decision, ask.act) => {
            match table.resolve(&decision.label) {
                Some(handler) => {
                    let output = handler(decision.clone());
                    (output.await, Some(decision))
                }
                None => (default, Some(decision)),
            }
        }
        _ => (default, None),
    }
}

async fn run_switch<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    spec: &QuestionSpec,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    options: &SwitchOptions<'_>,
    default: R,
) -> SwitchOutcome<R> {
    // Single-question fast path: one judgment through the client's
    // native async seam, never an ephemeral pool for one question.
    let asked = Question {
        spec,
        state,
        question,
    };
    match client.decide_async(&asked).await {
        Ok(decision) => settle_table(table, decision, ask.act, options, default).await,
        Err(_) => SwitchOutcome {
            output: default,
            decision: None,
            unasked: Some(UnaskedReason::Transport),
        },
    }
}

/// [`switch_stable`]: [`switch`] with order-debiasing: `rotations` renderings with seeds
/// `seed..` are decided and merged by mass sum before dispatch.
/// Spends `rotations`× calls — use where position bias was measured,
/// not by default (single-pass [`switch`] otherwise). Same gate as
/// [`switch`]: merged winners below the bar resolve `(default, None)`.
///
/// Prefer [`switch_with`]: this shim exists for external callers only.
#[deprecated(note = "use `switch_with` with `SwitchOptions { rotations, .. }`")]
pub async fn switch_stable<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    rotations: usize,
    seed: u64,
    default: R,
) -> (R, Option<Decision>) {
    switch_with(
        client,
        state,
        question,
        table,
        ask,
        &SwitchOptions {
            rotations: Some((rotations, seed)),
            ..SwitchOptions::default()
        },
        default,
    )
    .await
}

/// [`switch_many`]: bounded hierarchical [`switch`]: at-or-under-cap
/// tables delegate byte-identically; over-cap tables tournament through
/// the shared `route_hierarchical` core (never a second tournament).
/// Same gate as [`switch`]; best-effort caveat applies (weak chunk
/// winner can eliminate a strong runner-up).
///
/// Prefer [`switch_with`]: this shim exists for external callers only.
#[deprecated(note = "use `switch_with` with `SwitchOptions { hierarchical, .. }`")]
pub async fn switch_many<R>(
    client: &LlmClient,
    state: &str,
    question: &str,
    table: VTable<SwitchFn<R>>,
    ask: &FlowAsk,
    default: R,
) -> (R, Option<Decision>) {
    switch_with(
        client,
        state,
        question,
        table,
        ask,
        &SwitchOptions {
            hierarchical: true,
            ..SwitchOptions::default()
        },
        default,
    )
    .await
}

fn noul_spec_for(id: &str, version: u64, ask: &FlowAsk) -> QuestionSpec {
    super::prompts::pack_aware_spec(
        id,
        version,
        "noul",
        "Answer yes or no.",
        "Yes,No",
        ask.act,
        ask.timeout_ms,
        ask.pack.as_ref(),
    )
}

fn is_yes(decision: &Decision, act: f64) -> bool {
    match_text_label(&decision.label, &["yes", "no"]) == Some("yes")
        && confidence_act(decision, act)
}

/// [`semantic_all`]: conjunction over yes/no questions in one batch: `true` only when
/// every question answers "yes" at or above `ask.act`. Any transport
/// failure, undecided winner, or empty input is `false` (fail-closed).
pub async fn semantic_all(
    client: &LlmClient,
    state: &str,
    questions: &[String],
    ask: &FlowAsk,
) -> bool {
    if questions.is_empty() {
        return false;
    }
    let spec = noul_spec_for(&format!("{}:all", ask.id), ask.version, ask);
    if spec.validate().is_err() {
        return false;
    }
    let asked: Vec<Question<'_>> = questions
        .iter()
        .map(|q| Question {
            spec: &spec,
            state,
            question: q,
        })
        .collect();
    let outcomes = decide_all_batched(client, &asked).await;
    if outcomes.len() != asked.len() {
        return false;
    }
    for outcome in outcomes {
        match outcome {
            Ok(decision) if is_yes(&decision, ask.act) => {}
            _ => return false,
        }
    }
    true
}

/// [`semantic_any`]: disjunction over yes/no questions in one batch: `true` when any
/// question answers "yes" at or above `ask.act`. Transport failures
/// and empty input are `false` (fail-closed).
pub async fn semantic_any(
    client: &LlmClient,
    state: &str,
    questions: &[String],
    ask: &FlowAsk,
) -> bool {
    semantic_any_with_stats(client, state, questions, ask)
        .await
        .0
}

/// [`semantic_any_with_stats`]: [`semantic_any`] with transport-error visibility:
/// `(matched, errors)`. `errors` counts dropped transport failures
/// (fail-closed toward `false`).
pub async fn semantic_any_with_stats(
    client: &LlmClient,
    state: &str,
    questions: &[String],
    ask: &FlowAsk,
) -> (bool, usize) {
    if questions.is_empty() {
        return (false, 0);
    }
    let spec = noul_spec_for(&format!("{}:any", ask.id), ask.version, ask);
    if spec.validate().is_err() {
        return (false, 0);
    }
    let asked: Vec<Question<'_>> = questions
        .iter()
        .map(|q| Question {
            spec: &spec,
            state,
            question: q,
        })
        .collect();
    let outcomes = decide_all_batched(client, &asked).await;
    let mut errors = 0usize;
    for outcome in &outcomes {
        if outcome.is_err() {
            errors += 1;
        }
    }
    if errors > 0 {
        tracing::debug!(
            errors,
            total = outcomes.len(),
            "semantic_any dropped transport errors"
        );
    }
    for decision in outcomes.into_iter().flatten() {
        if is_yes(&decision, ask.act) {
            return (true, errors);
        }
    }
    (false, errors)
}

/// One [`SetItem`] in a decision-filtered set: stable id plus the text
/// the yes/no question reads. Alias of
/// [`TextItem`](super::flow::TextItem) (see its docs for why the names
/// coexist).
pub type SetItem = super::flow::TextItem;

/// [`FilterFallback`]: what a set gate does when the model cannot answer.
///
/// No `Default`: callers must choose explicitly — the fail-open
/// `KeepAll` must never be selected by accident near redaction or
/// access control. Prefer `KeepNone` for safety-critical sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterFallback {
    /// Keep every input (fail open: filtering must never lose data on
    /// outage). Explicit opt-in only.
    KeepAll,
    /// Drop every input (fail closed).
    KeepNone,
}

fn fallback_positions(len: usize, fallback: FilterFallback) -> Vec<usize> {
    match fallback {
        FilterFallback::KeepAll => (0..len).collect(),
        FilterFallback::KeepNone => Vec::new(),
    }
}

/// Max questions per `decide_bulk` round for logic combinators: bounds
/// concurrent load for large batches (e.g. 500-span PII scrubs) while
/// preserving input order. Callers that already own a pool should use
/// `decide_bulk` with [`BulkPool::Borrowed`] directly.
pub const MAX_LOGIC_BATCH: usize = 32;

/// Bounded `decide_bulk`: chunk `asked` into `MAX_LOGIC_BATCH` rounds and
/// concatenate, preserving input order. Empty input stays empty. One
/// caller-owned pool serves every chunk (no per-chunk build/shutdown):
/// the backend path never touches it, and the pool path resolves
/// chunk-for-chunk exactly like `decide_bulk`.
pub(crate) async fn decide_all_batched(
    client: &LlmClient,
    asked: &[Question<'_>],
) -> Vec<Result<Decision, crate::decision::DecisionError>> {
    if asked.is_empty() {
        return Vec::new();
    }
    if client.decider.decide_backend.is_some() {
        let mut out = Vec::with_capacity(asked.len());
        for chunk in asked.chunks(MAX_LOGIC_BATCH) {
            let mut part = decide_bulk(
                client,
                chunk,
                BulkPool::Ephemeral {
                    cap: chunk.len(),
                    queue_capacity: chunk.len() + 1,
                },
                BulkAdmission::FailFast,
                None,
                None,
            )
            .await;
            out.append(&mut part);
        }
        return out;
    }
    let cap = asked.len().clamp(1, MAX_LOGIC_BATCH);
    let pool = DecidePool::new(
        fluent_concurrency::tokio_runtime(),
        client,
        cap,
        cap.saturating_mul(2),
    );
    let mut out = Vec::with_capacity(asked.len());
    for chunk in asked.chunks(MAX_LOGIC_BATCH) {
        let mut part = decide_bulk(
            client,
            chunk,
            BulkPool::Borrowed(&pool),
            BulkAdmission::FailFast,
            None,
            None,
        )
        .await;
        out.append(&mut part);
    }
    pool.shutdown().await;
    out
}

/// Shared validate→ask→decide_all_batched preamble for the set gates.
/// `None` means the caller applies its whole-call fallback (invalid spec or
/// pool-cancel short return); `Some(outcomes)` aligns with `items`.
async fn prepare_set_op(
    client: &LlmClient,
    items: &[SetItem],
    question: &str,
    ask: &FlowAsk,
    suffix: &str,
) -> Option<Vec<Result<Decision, crate::decision::DecisionError>>> {
    let spec = noul_spec_for(&format!("{}:{suffix}", ask.id), ask.version, ask);
    if spec.validate().is_err() {
        return None;
    }
    let asked: Vec<Question<'_>> = items
        .iter()
        .map(|item| Question {
            spec: &spec,
            state: &item.text,
            question,
        })
        .collect();
    let outcomes = decide_all_batched(client, &asked).await;
    if outcomes.len() != asked.len() {
        // Pool-cancel short return: fail via the caller's fallback rather
        // than misaligning indices.
        return None;
    }
    Some(outcomes)
}

/// [`filter_set`]: positions whose text answers "yes" at or above `ask.act` — one batch
/// fan-out, input order preserved. Per-index transport failures resolve
/// via `fallback`; an invalid spec resolves the whole call via `fallback`.
pub async fn filter_set(
    client: &LlmClient,
    items: &[SetItem],
    question: &str,
    ask: &FlowAsk,
    fallback: FilterFallback,
) -> Vec<usize> {
    if items.is_empty() {
        return Vec::new();
    }
    let Some(outcomes) = prepare_set_op(client, items, question, ask, "filter").await else {
        return fallback_positions(items.len(), fallback);
    };
    let keep_on_error = fallback == FilterFallback::KeepAll;
    outcomes
        .into_iter()
        .enumerate()
        .filter_map(|(index, outcome)| {
            let keep = match outcome {
                Ok(decision) => is_yes(&decision, ask.act),
                Err(_) => keep_on_error,
            };
            keep.then_some(index)
        })
        .collect()
}

/// [`partition_set`]: split inputs into `(passing, failing)` positions in one batch.
/// Same per-index and whole-call fallback rules as [`filter_set`]:
/// `KeepAll` fails open to `(all, empty)`, `KeepNone` to `(empty, all)`.
pub async fn partition_set(
    client: &LlmClient,
    items: &[SetItem],
    question: &str,
    ask: &FlowAsk,
    fallback: FilterFallback,
) -> (Vec<usize>, Vec<usize>) {
    if items.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let Some(outcomes) = prepare_set_op(client, items, question, ask, "partition").await else {
        return match fallback {
            FilterFallback::KeepAll => ((0..items.len()).collect(), Vec::new()),
            FilterFallback::KeepNone => (Vec::new(), (0..items.len()).collect()),
        };
    };
    let keep_on_error = fallback == FilterFallback::KeepAll;
    let mut passing = Vec::new();
    let mut failing = Vec::new();
    for (index, outcome) in outcomes.into_iter().enumerate() {
        let pass = match outcome {
            Ok(decision) => is_yes(&decision, ask.act),
            Err(_) => keep_on_error,
        };
        if pass {
            passing.push(index);
        } else {
            failing.push(index);
        }
    }
    (passing, failing)
}

/// [`mask_and`]: boolean algebra over decision masks.
/// Prefer [`try_mask_and`]; mismatch warns and truncates for compat.
///
/// Deprecated: the truncating fallback hides caller bugs — fail loudly
/// with [`try_mask_and`] or handle lengths explicitly.
#[deprecated(note = "use `try_mask_and`")]
#[allow(deprecated)]
#[must_use]
pub fn mask_and(a: &[bool], b: &[bool]) -> Vec<bool> {
    debug_assert!(
        a.len() == b.len(),
        "mask_and length mismatch: {} vs {}",
        a.len(),
        b.len()
    );
    if let Ok(masked) = try_mask_and(a, b) {
        masked
    } else {
        tracing::warn!(
            a_len = a.len(),
            b_len = b.len(),
            "mask_and length mismatch; truncating"
        );
        mask_and_truncating(a, b)
    }
}

/// [`mask_and_truncating`]: explicit truncating intersection over decision
/// masks: zips to the shorter input.
///
/// Deprecated: the named legacy contract behind [`mask_and`]; prefer
/// length-checked [`try_mask_and`] when lengths must match.
#[deprecated(note = "use `try_mask_and`")]
#[must_use]
pub fn mask_and_truncating(a: &[bool], b: &[bool]) -> Vec<bool> {
    a.iter().zip(b.iter()).map(|(x, y)| *x && *y).collect()
}

/// [`try_mask_and`]: length-checked [`mask_and`]: `Err` on mismatched lengths instead of
/// silent truncation.
pub fn try_mask_and(a: &[bool], b: &[bool]) -> Result<Vec<bool>, MaskLenError> {
    if a.len() != b.len() {
        return Err(MaskLenError {
            a_len: a.len(),
            b_len: b.len(),
        });
    }
    Ok(a.iter().zip(b.iter()).map(|(x, y)| *x && *y).collect())
}

/// [`mask_or`]: boolean algebra over decision masks: union.
/// Prefer [`try_mask_or`]; mismatch warns and truncates for compat.
///
/// Deprecated: see [`mask_and`].
#[deprecated(note = "use `try_mask_or`")]
#[allow(deprecated)]
#[must_use]
pub fn mask_or(a: &[bool], b: &[bool]) -> Vec<bool> {
    debug_assert!(
        a.len() == b.len(),
        "mask_or length mismatch: {} vs {}",
        a.len(),
        b.len()
    );
    if let Ok(masked) = try_mask_or(a, b) {
        masked
    } else {
        tracing::warn!(
            a_len = a.len(),
            b_len = b.len(),
            "mask_or length mismatch; truncating"
        );
        mask_or_truncating(a, b)
    }
}

/// [`mask_or_truncating`]: explicit truncating union over decision masks:
/// zips to the shorter input.
///
/// Deprecated: the named legacy contract behind [`mask_or`];
/// prefer length-checked [`try_mask_or`] when lengths must match.
#[deprecated(note = "use `try_mask_or`")]
#[must_use]
pub fn mask_or_truncating(a: &[bool], b: &[bool]) -> Vec<bool> {
    a.iter().zip(b.iter()).map(|(x, y)| *x || *y).collect()
}

/// [`try_mask_or`]: length-checked [`mask_or`].
pub fn try_mask_or(a: &[bool], b: &[bool]) -> Result<Vec<bool>, MaskLenError> {
    if a.len() != b.len() {
        return Err(MaskLenError {
            a_len: a.len(),
            b_len: b.len(),
        });
    }
    Ok(a.iter().zip(b.iter()).map(|(x, y)| *x || *y).collect())
}

/// [`MaskLenError`]: mismatched mask lengths for `try_mask_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskLenError {
    /// Length of the left mask.
    pub a_len: usize,
    /// Length of the right mask.
    pub b_len: usize,
}

impl std::fmt::Display for MaskLenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "mask length mismatch: {} vs {}", self.a_len, self.b_len)
    }
}

impl std::error::Error for MaskLenError {}

/// [`mask_not`]: boolean algebra over a decision mask: complement (difference from
/// the full set). Total (unary, cannot fail on length).
#[must_use]
pub fn mask_not(a: &[bool]) -> Vec<bool> {
    a.iter().map(|x| !x).collect()
}

/// [`try_mask_not`]: total complement core behind [`mask_not`].
///
/// Deprecated: the `try_` prefix implies fallibility it does not have
/// (unary: no length pair to check) — call [`mask_not`] directly so
/// generic `try_mask_*` pipelines name only the fallible checks.
#[deprecated(note = "use `mask_not`")]
#[must_use]
pub fn try_mask_not(a: &[bool]) -> Vec<bool> {
    a.iter().map(|x| !x).collect()
}

/// One [`SortItem`] in a decision-ordered ranking: stable id plus graded text.
/// Alias of [`TextItem`](super::flow::TextItem) (see its docs for why
/// the names coexist).
pub type SortItem = super::flow::TextItem;

/// [`sort_positions`]: input positions ordered by expected Score rung descending — one
/// batch fan-out. Degraded/unscored items tail in input order; transport
/// failure fails open to input order (rank preserved, never reordered
/// on no signal). Tail-fill is `O(n)` via a seen set.
pub async fn sort_positions(
    client: &LlmClient,
    state: &str,
    items: &[SortItem],
    ask: &FlowAsk,
) -> Vec<usize> {
    sort_positions_with_prompt(
        client,
        state,
        items,
        ask,
        "Rate relevance from 1 to 5.",
        "1,2,3,4,5",
    )
    .await
}

/// [`sort_positions_with_prompt`]: [`sort_positions`] with caller-supplied Score prompt/options for
/// calibrated rankings. The default prompt above is the uncalibrated
/// fallback; pass the task's calibrated wording here.
pub async fn sort_positions_with_prompt(
    client: &LlmClient,
    state: &str,
    items: &[SortItem],
    ask: &FlowAsk,
    prompt_template: &str,
    options_csv: &str,
) -> Vec<usize> {
    if items.is_empty() {
        return Vec::new();
    }
    let spec = super::prompts::pack_aware_spec(
        &format!("{}:sort", ask.id),
        ask.version,
        "score",
        prompt_template,
        options_csv,
        ask.act,
        ask.timeout_ms,
        ask.pack.as_ref(),
    );
    if spec.validate().is_err() {
        return (0..items.len()).collect();
    }
    let texts: Vec<String> = items.iter().map(|item| item.text.clone()).collect();
    let Ok(ranked) = rank_score(client, &spec, state, &texts, None).await else {
        return (0..items.len()).collect();
    };
    let mut seen = std::collections::HashSet::with_capacity(items.len());
    let mut order: Vec<usize> = Vec::with_capacity(items.len());
    for (index, _) in ranked {
        if seen.insert(index) && index < items.len() {
            order.push(index);
        }
    }
    retain_input_order(&mut order, items.len());
    order
}

/// Append every input position missing from `order`, in input order.
/// Single home for the unscored-tail contract both rerank paths
/// share (`flow::rerank_items` and `sort_positions_with_prompt`):
/// every input appears exactly once, unscored tail in input order.
pub(crate) fn retain_input_order(order: &mut Vec<usize>, len: usize) {
    let mut seen = std::collections::HashSet::with_capacity(len);
    seen.extend(order.iter().copied());
    order.extend((0..len).filter(|index| seen.insert(*index)));
}

/// [`Ranked`]: score-ordered owned collection with iterator semantics: items stream
/// highest-score first without the caller threading positions.
#[derive(Debug, Clone)]
pub struct Ranked<T> {
    queue: VecDeque<(T, f64)>,
}

impl<T> Ranked<T> {
    /// Own the precomputed `(item, score)` pairs in stream order.
    #[must_use]
    pub fn new(ordered: Vec<(T, f64)>) -> Self {
        Self {
            queue: ordered.into(),
        }
    }

    /// Reorder owned `items` by `order` positions. Scores default to
    /// `0.0`: display-only. Pair with real scores via [`Ranked::new`]
    /// when scores drive thresholds — never gate on these synthetic zeros.
    /// Unknown indices are dropped; see [`from_positions_with_dropped`](Self::from_positions_with_dropped)
    /// for the dropped list.
    #[must_use]
    pub fn from_positions(items: Vec<T>, order: &[usize]) -> Self {
        Self::from_positions_with_dropped(items, order).0
    }

    /// [`from_positions`](Self::from_positions) plus dropped indices
    /// (out-of-range positions in `order`, and items never referenced).
    #[must_use]
    pub fn from_positions_with_dropped(items: Vec<T>, order: &[usize]) -> (Self, Vec<usize>) {
        let mut slots: Vec<Option<T>> = items.into_iter().map(Some).collect();
        let mut dropped_order: Vec<usize> = Vec::new();
        let mut ordered: Vec<(T, f64)> = Vec::with_capacity(order.len());
        for &i in order {
            match slots.get_mut(i) {
                Some(slot) => {
                    if let Some(item) = slot.take() {
                        ordered.push((item, 0.0));
                    } else {
                        dropped_order.push(i);
                    }
                }
                None => dropped_order.push(i),
            }
        }
        let mut dropped_items: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_some())
            .map(|(i, _)| i)
            .collect();
        dropped_order.append(&mut dropped_items);
        (Self::new(ordered), dropped_order)
    }

    /// Items still queued.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// True when every item has streamed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Scores in stream order (parallel to the remaining items).
    #[must_use]
    pub fn scores(&self) -> Vec<f64> {
        self.queue.iter().map(|(_, score)| *score).collect()
    }

    /// Next `(item, score)` in rank order.
    pub fn pop(&mut self) -> Option<(T, f64)> {
        self.queue.pop_front()
    }
}

impl<T> Iterator for Ranked<T> {
    type Item = (T, f64);

    fn next(&mut self) -> Option<Self::Item> {
        self.pop()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.queue.len(), Some(self.queue.len()))
    }
}

impl<T> ExactSizeIterator for Ranked<T> {}
