//! Low-boilerplate logical flow over decision models.
//!
//! The `bulk`/`ladder`/`question` modules own the mechanisms (fan-out,
//! tournaments, specs); this module owns the call shapes an
//! orchestrator actually writes: a semantic if, a multi-arm match, a
//! one-call rerank, and a per-node tree descent. Specs are built
//! internally from one [`FlowAsk`]; failures resolve to the
//! caller's fail-closed default, never to an exception-shaped
//! verdict.

use crate::LlmClient;
use crate::decision::{
    CalibratedGate, Decision, DecisionError, MAX_DECISION_OPTIONS, Question, QuestionError,
    QuestionSpec, UnaskedReason, confidence_act, match_text_label, route_hierarchical,
    validate_ballot,
};

/// Shared ask parameters for the flow helpers: question identity,
/// act gate, and per-call timeout. The act gate is producer self-doubt
/// (whether to consider the winner), never a correctness claim — see
/// the calibration story before trusting any bar in production.
/// Prefer explicit `ask(...)` at call sites; the `Default` is a
/// conservative 0.8 backstop, not a tuned value.
#[derive(Debug, Clone)]
pub struct FlowAsk {
    /// Question id base (`:if`, `:match`, … suffixed per helper).
    pub id: String,
    /// Question version.
    pub version: u64,
    /// Act gate on producer confidence. Raising it trims doubt, never
    /// error rate: only a calibrated gate earns task-value trust.
    pub act: f64,
    /// Per-call timeout in ms.
    pub timeout_ms: u64,
    /// Optional workflow prompt pack: overrides the built-in template
    /// and folds `v{version}:{hash}` into the spec id, so a pack bump
    /// rotates cache keys automatically. `None` behaves byte-identically
    /// to the inline templates.
    pub pack: Option<super::prompts::PromptPack>,
}

impl FlowAsk {
    /// Minimal ask: gate at `act`, default identity and timeout, no pack.
    #[must_use]
    pub fn ask(act: f64) -> Self {
        Self {
            id: "flow".to_string(),
            version: 1,
            act,
            timeout_ms: crate::timeouts::PerAttemptTimeout::MILLIS,
            pack: None,
        }
    }

    /// Checked ask: `act` must lie in `[0,1]`.
    pub fn try_ask(act: f64) -> Result<Self, String> {
        if !(0.0..=1.0).contains(&act) || !act.is_finite() {
            return Err(format!("act {act} outside [0,1]"));
        }
        Ok(Self::ask(act))
    }

    /// Ask with a cached workflow pack: the pack's template replaces the
    /// built-in wording, and its id/version ride the ask identity so
    /// cache keys and calibration points follow the pack.
    #[must_use]
    pub fn ask_packed(act: f64, pack: super::prompts::PromptPack) -> Self {
        Self {
            id: pack.id.clone(),
            version: pack.version,
            act,
            timeout_ms: crate::timeouts::PerAttemptTimeout::MILLIS,
            pack: Some(pack),
        }
    }

    /// Attach a pack while keeping the caller's `id`/`version`: the
    /// template still wins and the pack hash still rides the spec id,
    /// but calibration points stay under the caller's identity.
    #[must_use]
    pub fn with_pack(mut self, pack: super::prompts::PromptPack) -> Self {
        self.pack = Some(pack);
        self
    }
}

impl Default for FlowAsk {
    /// Default act gate: winners under 0.8 confidence do not act.
    fn default() -> Self {
        Self::ask(0.8)
    }
}

fn choice_spec(
    id: &str,
    version: u64,
    template: &str,
    options: &str,
    ask: &FlowAsk,
) -> QuestionSpec {
    super::prompts::pack_aware_spec(
        id,
        version,
        "choice",
        template,
        options,
        ask.act,
        ask.timeout_ms,
        ask.pack.as_ref(),
    )
}

/// One yes/no ask shared by `semantic_if` and `semantic_if_gated`:
/// `Ok(Some)` is a yes at or above the act bar, `Ok(None)` is a no or a
/// doubtful winner, `Err` is a validation, transport, or decoding failure.
async fn ask_yes_no(
    client: &LlmClient,
    state: &str,
    question: &str,
    ask: &FlowAsk,
) -> Result<Option<Decision>, DecisionError> {
    let spec = choice_spec(
        &format!("{}:if", ask.id),
        ask.version,
        "Answer yes or no.",
        "yes,no",
        ask,
    );
    spec.validate()
        .map_err(|detail| DecisionError::Rejected(detail.to_string()))?;
    let questions = Question {
        spec: &spec,
        state,
        question,
    };
    // Single-question fast path: one judgment through the client's
    // native async seam, never an ephemeral pool for one question.
    match client.decide_async(&questions).await {
        Ok(decision)
            if match_text_label(&decision.label, &["yes", "no"]) == Some("yes")
                && confidence_act(&decision, ask.act) =>
        {
            Ok(Some(decision))
        }
        Ok(_) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Semantic if: ask a yes/no question, take the `then` branch only
/// when the winner is "yes" at or above `ask.act`. Anything else —
/// "no", an unknown label, a below-gate "yes" — is false; transport
/// and decoding failures return `default` (fail-closed).
pub async fn semantic_if(
    client: &LlmClient,
    state: &str,
    question: &str,
    ask: &FlowAsk,
    default: bool,
) -> bool {
    match ask_yes_no(client, state, question, ask).await {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(_) => default,
    }
}

/// Gated semantic if: like `semantic_if`, but a yes acts only when the
/// calibrated gate authorizes the decision for task-value use. A
/// confident-but-uncalibrated yes stays false (fail-closed toward
/// inaction); transport and decoding failures return `default`.
pub async fn semantic_if_gated(
    client: &LlmClient,
    state: &str,
    question: &str,
    ask: &FlowAsk,
    gate: &CalibratedGate,
    default: bool,
) -> bool {
    match ask_yes_no(client, state, question, ask).await {
        Ok(Some(decision)) => gate.authorizes(&decision),
        Ok(None) => false,
        Err(_) => default,
    }
}

/// Outcome of `match_arm_reasoned`: the winning arm index, the decision,
/// and — when no arm ran — why nothing was asked.
#[derive(Debug, Clone)]
pub struct ArmOutcome {
    /// Winning arm index, or the caller default when no arm ran.
    pub index: usize,
    /// The settling decision (`None` when no winner cleared the gate or
    /// nothing was asked).
    pub decision: Option<Decision>,
    /// Why nothing ran (`None` when an arm was asked).
    pub unasked: Option<UnaskedReason>,
}

/// Multi-arm match: one choice question over a valid ballot, returning the
/// winning arm index plus the decision — but only when the winner clears
/// `ask.act`, with the reason recorded when nothing runs. A below-gate
/// winner, an unknown winner label, and transport or validation failures
/// all resolve to the caller default; `unasked` tells which one fired.
/// The gate is producer self-doubt, and a doubtful winner is not a result.
pub async fn match_arm_reasoned(
    client: &LlmClient,
    state: &str,
    question: &str,
    arms: &[String],
    ask: &FlowAsk,
    default: usize,
) -> ArmOutcome {
    if let Err(error) = validate_ballot(arms.len()) {
        let reason = match error {
            QuestionError::OverCap(_) => UnaskedReason::OverCap(arms.len()),
            detail => UnaskedReason::Invalid(detail.to_string()),
        };
        return ArmOutcome {
            index: default,
            decision: None,
            unasked: Some(reason),
        };
    }
    let options = arms.join(",");
    let spec = choice_spec(
        &format!("{}:match", ask.id),
        ask.version,
        "Pick one.",
        &options,
        ask,
    );
    if let Err(detail) = spec.validate() {
        return ArmOutcome {
            index: default,
            decision: None,
            unasked: Some(UnaskedReason::Invalid(detail.to_string())),
        };
    }
    let questions = Question {
        spec: &spec,
        state,
        question,
    };
    // Single-question fast path (see `ask_yes_no`).
    match client.decide_async(&questions).await {
        Ok(decision) if confidence_act(&decision, ask.act) => {
            let options: Vec<&str> = arms.iter().map(String::as_str).collect();
            let Some(winner) = match_text_label(&decision.label, &options) else {
                // An off-ballot winner settles nothing: fail closed on the
                // default with the reason recorded, never a phantom index
                // paired with the undecided distribution.
                return ArmOutcome {
                    index: default,
                    decision: None,
                    unasked: Some(UnaskedReason::Invalid(format!(
                        "winner {:?} not on ballot",
                        decision.label
                    ))),
                };
            };
            let index = arms.iter().position(|arm| arm == winner).unwrap_or(default);
            ArmOutcome {
                index,
                decision: Some(decision),
                unasked: None,
            }
        }
        Ok(_) => ArmOutcome {
            index: default,
            decision: None,
            unasked: Some(UnaskedReason::Gate),
        },
        Err(_) => ArmOutcome {
            index: default,
            decision: None,
            unasked: Some(UnaskedReason::Transport),
        },
    }
}

/// Multi-arm match: one choice question over 2..=MAX options, return
/// the winning arm index plus the decision — but only when the winner
/// clears `ask.act`. A below-gate winner, an unknown winner label, and
/// transport or validation failures all resolve to `(default, None)`:
/// the gate is producer self-doubt, and a doubtful winner is not a
/// result. Use `match_arm_reasoned` to distinguish the reason.
pub async fn match_arm(
    client: &LlmClient,
    state: &str,
    question: &str,
    arms: &[String],
    ask: &FlowAsk,
    default: usize,
) -> (usize, Option<Decision>) {
    let outcome = match_arm_reasoned(client, state, question, arms, ask, default).await;
    (outcome.index, outcome.decision)
}

/// Bounded hierarchical match: at-or-under-cap sets delegate to
/// `match_arm` byte-identically; over-cap sets tournament through the
/// shared `route_hierarchical` core (never a second tournament).
/// Best-effort: a weak chunk winner can eliminate a strong runner-up;
/// order within chunks is declared order, never a relevance claim.
pub async fn match_arm_many(
    client: &LlmClient,
    state: &str,
    question: &str,
    arms: &[String],
    ask: &FlowAsk,
    default: usize,
) -> (usize, Option<Decision>) {
    match validate_ballot(arms.len()) {
        // At-or-under-cap sets delegate to `match_arm` byte-identically.
        Ok(()) => return match_arm(client, state, question, arms, ask, default).await,
        // Over-cap ballots tournament through the shared core below.
        Err(QuestionError::OverCap(_)) => {}
        // Too few arms (or any other refusal): fail closed on the default.
        Err(_) => return (default, None),
    }
    let options = arms.join(",");
    let spec = choice_spec(
        &format!("{}:match", ask.id),
        ask.version,
        "Pick one.",
        &options,
        ask,
    );
    // Over-cap ballots cannot validate as one question by design; the
    // tournament below validates each chunk instead.
    match route_hierarchical(client, &spec, state, question, None).await {
        Ok(decision) if confidence_act(&decision, ask.act) => {
            let options: Vec<&str> = arms.iter().map(String::as_str).collect();
            // An off-ballot winner settles nothing: fail closed on the
            // default with no decision, matching `match_arm_reasoned` —
            // never a phantom index paired with the undecided distribution.
            let Some(winner) = match_text_label(&decision.label, &options) else {
                return (default, None);
            };
            let index = arms.iter().position(|arm| arm == winner).unwrap_or(default);
            (index, Some(decision))
        }
        _ => (default, None),
    }
}

/// One item to rank or filter: stable id plus the text a question reads.
///
/// Single identity behind the three historical aliases
/// ([`RerankItem`], [`SetItem`](crate::decision::SetItem),
/// [`SortItem`](crate::decision::SortItem)): every item list is an id
/// plus a text, and the aliases exist only so existing call sites
/// (`wasm-llm-tools`, external consumers) keep compiling unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextItem {
    /// Stable id (returned positions index the input slice).
    pub id: String,
    /// Text the question grades.
    pub text: String,
}

/// One item to rank: id plus the text the Score question reads.
/// Alias of [`TextItem`] (see its docs for why the names coexist).
pub type RerankItem = TextItem;

/// One-call rerank: score every item text on a 1–5 rung scale, order
/// by expected rung descending, return input positions. Ordering only:
/// scores are never gated, so a low-confidence order still returns —
/// inspect per-item decisions separately when a bar matters. Transport
/// failure fails open to input order (rank preserved, never
/// reordered on no signal).
///
/// Single implementation behind this name and
/// [`sort_positions`](crate::decision::sort_positions): both route to
/// the shared `sort_positions_with_prompt` core with the default
/// relevance wording. Pass the calibrated wording to
/// `sort_positions_with_prompt` directly when the task has one.
pub async fn rerank_items(
    client: &LlmClient,
    state: &str,
    items: &[RerankItem],
    ask: &FlowAsk,
) -> Vec<usize> {
    // `RerankItem` is [`TextItem`], as is `SortItem`: the same slice
    // serves the shared core with no mapping layer.
    super::logic::sort_positions_with_prompt(
        client,
        state,
        items,
        ask,
        "Rate relevance from 1 to 5.",
        "1,2,3,4,5",
    )
    .await
}

/// One tree level: its own question, options, and act gate.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeLevel {
    /// State block for this level.
    pub state: String,
    /// Question for this level.
    pub question: String,
    /// Closed option labels for this level.
    pub options: Vec<String>,
    /// Act gate: settle on the first winner clearing it.
    pub act: f64,
}

/// Why one tree level was skipped instead of asked. Skips are recorded
/// on the outcome (never silent); the walk continues past them.
#[derive(Debug, Clone, PartialEq)]
pub enum SkipReason {
    /// The level's option count is outside the askable 2..=MAX range.
    OptionCount(usize),
    /// The level's spec failed validation (detail).
    InvalidSpec(String),
}

/// Descent outcome: the (level, winner) path walked, the settling
/// decision if any level clears its gate, whether the walk settled,
/// and every level skipped instead of asked.
#[derive(Debug, Clone, Default)]
pub struct DescentOutcome {
    /// `(level index, winner label)` for every level asked.
    pub path: Vec<(usize, String)>,
    /// Settling decision (`None` when no level cleared its gate or
    /// a transport failure stopped the walk).
    pub decision: Option<Decision>,
    /// True when a level cleared its gate.
    pub settled: bool,
    /// `(level index, cause)` for every level skipped instead of asked,
    /// in walk order. Skips never settle and never fail the walk.
    pub skipped: Vec<(usize, SkipReason)>,
}

/// Tree descent: ask each level in order with its own options and
/// act gate; stop at the first winner at or above its gate. Covers
/// logical trees (per-node closed options) and percent-matched
/// trees (per-node act bars). An empty level list or a transport
/// failure yields an unsettled outcome with the path walked so far.
/// Levels outside the askable range or with invalid specs are recorded
/// in `skipped`, never asked and never silent.
pub async fn descend_tree(
    client: &LlmClient,
    ask: &FlowAsk,
    levels: &[TreeLevel],
) -> DescentOutcome {
    let mut outcome = DescentOutcome::default();
    for (index, level) in levels.iter().enumerate() {
        if level.options.len() < 2 || level.options.len() > MAX_DECISION_OPTIONS {
            tracing::debug!(
                level = index,
                options = level.options.len(),
                "descend_tree skipped a level outside the askable range"
            );
            outcome
                .skipped
                .push((index, SkipReason::OptionCount(level.options.len())));
            continue;
        }
        let options = level.options.join(",");
        let spec = choice_spec(
            &format!("{}:tree:{index}", ask.id),
            ask.version,
            "Pick one.",
            &options,
            &FlowAsk {
                act: level.act,
                ..ask.clone()
            },
        );
        if let Err(detail) = spec.validate() {
            tracing::debug!(
                level = index,
                detail = detail.to_string(),
                "descend_tree skipped a level whose spec failed validation"
            );
            outcome
                .skipped
                .push((index, SkipReason::InvalidSpec(detail.to_string())));
            continue;
        }
        let questions = Question {
            spec: &spec,
            state: &level.state,
            question: &level.question,
        };
        // Single-question fast path (see `ask_yes_no`): a transport
        // failure stops the walk with the path walked so far.
        let Ok(decision) = client.decide_async(&questions).await else {
            return outcome;
        };
        let options: Vec<&str> = level.options.iter().map(String::as_str).collect();
        // An off-ballot winner is not a path entry and never settles the
        // walk: stop here with the path walked so far.
        let Some(winner) = match_text_label(&decision.label, &options) else {
            return outcome;
        };
        outcome.path.push((index, winner.to_string()));
        if confidence_act(&decision, level.act) {
            outcome.decision = Some(decision);
            outcome.settled = true;
            return outcome;
        }
    }
    outcome
}
