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
    Decision, MAX_DECISION_OPTIONS, Question, QuestionSpec, confidence_act, decide_all,
    match_text_label, rank_score, route_hierarchical,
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
    /// Act gate on producer confidence.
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
    let spec = choice_spec(
        &format!("{}:if", ask.id),
        ask.version,
        "Answer yes or no.",
        "yes,no",
        ask,
    );
    if spec.validate().is_err() {
        return default;
    }
    let questions = [Question {
        spec: &spec,
        state,
        question,
    }];
    let mut outcomes = decide_all(client, &questions, 1, 2, None).await;
    let Some(outcome) = outcomes.pop() else {
        return default;
    };
    match outcome {
        Ok(decision)
            if match_text_label(&decision.label, &["yes", "no"]) == Some("yes")
                && confidence_act(&decision, ask.act) =>
        {
            true
        }
        Ok(_) => false,
        Err(_) => default,
    }
}

/// Multi-arm match: one choice question over 2..=MAX options, return
/// the winning arm index plus the decision — but only when the winner
/// clears `ask.act`. A below-gate winner, an unknown winner label, and
/// transport or validation failures all resolve to `(default, None)`:
/// the gate is producer self-doubt, and a doubtful winner is not a
/// result.
pub async fn match_arm(
    client: &LlmClient,
    state: &str,
    question: &str,
    arms: &[String],
    ask: &FlowAsk,
    default: usize,
) -> (usize, Option<Decision>) {
    if arms.len() < 2 || arms.len() > MAX_DECISION_OPTIONS {
        return (default, None);
    }
    let options = arms.join(",");
    let spec = choice_spec(
        &format!("{}:match", ask.id),
        ask.version,
        "Pick one.",
        &options,
        ask,
    );
    if spec.validate().is_err() {
        return (default, None);
    }
    let questions = [Question {
        spec: &spec,
        state,
        question,
    }];
    let mut outcomes = decide_all(client, &questions, 1, 2, None).await;
    let Some(outcome) = outcomes.pop() else {
        return (default, None);
    };
    match outcome {
        Ok(decision) if confidence_act(&decision, ask.act) => {
            let options: Vec<&str> = arms.iter().map(String::as_str).collect();
            let index = match_text_label(&decision.label, &options)
                .and_then(|label| arms.iter().position(|arm| arm == label))
                .unwrap_or(default);
            (index, Some(decision))
        }
        _ => (default, None),
    }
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
    if arms.len() <= MAX_DECISION_OPTIONS {
        return match_arm(client, state, question, arms, ask, default).await;
    }
    if arms.len() < 2 {
        return (default, None);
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
            let index = match_text_label(&decision.label, &options)
                .and_then(|label| arms.iter().position(|arm| arm == label))
                .unwrap_or(default);
            (index, Some(decision))
        }
        _ => (default, None),
    }
}

/// One item to rank: id plus the text the Score question reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerankItem {
    /// Stable id (returned positions index the input slice).
    pub id: String,
    /// Text the Score question grades.
    pub text: String,
}

/// One-call rerank: score every item text on a 1–5 rung scale, order
/// by expected rung descending, return input positions. Ordering only:
/// scores are never gated, so a low-confidence order still returns —
/// inspect per-item decisions separately when a bar matters. Transport
/// failure fails open to input order (rank preserved, never
/// reordered on no signal).
pub async fn rerank_items(
    client: &LlmClient,
    state: &str,
    items: &[RerankItem],
    ask: &FlowAsk,
) -> Vec<usize> {
    if items.is_empty() {
        return Vec::new();
    }
    let spec = super::prompts::pack_aware_spec(
        &format!("{}:rerank", ask.id),
        ask.version,
        "score",
        "Rate relevance from 1 to 5.",
        "1,2,3,4,5",
        ask.act,
        ask.timeout_ms,
        ask.pack.as_ref(),
    );
    if spec.validate().is_err() {
        return (0..items.len()).collect();
    }
    let texts: Vec<String> = items.iter().map(|item| item.text.clone()).collect();
    match rank_score(client, &spec, state, &texts, None).await {
        Ok(ranked) => {
            let mut order: Vec<usize> = ranked.into_iter().map(|(index, _)| index).collect();
            // `rank_score` drops degraded/unscored items; keep every
            // input exactly once, unscored tail in input order.
            super::logic::retain_input_order(&mut order, items.len());
            order
        }
        Err(_) => (0..items.len()).collect(),
    }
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

/// Descent outcome: the (level, winner) path walked, the settling
/// decision if any level cleared its gate, and whether the walk
/// settled or ran out/failed.
#[derive(Debug, Clone, Default)]
/// Descent outcome: the (level, winner) path walked, the settling
/// decision if any level clears its gate, and whether the walk
/// settled or ran out/failed.
pub struct DescentOutcome {
    /// `(level index, winner label)` for every level asked.
    pub path: Vec<(usize, String)>,
    /// Settling decision (`None` when no level cleared its gate or
    /// a transport failure stopped the walk).
    pub decision: Option<Decision>,
    /// True when a level cleared its gate.
    pub settled: bool,
}

/// Tree descent: ask each level in order with its own options and
/// act gate; stop at the first winner at or above its gate. Covers
/// logical trees (per-node closed options) and percent-matched
/// trees (per-node act bars). An empty level list or a transport
/// failure yields an unsettled outcome with the path walked so far.
pub async fn descend_tree(
    client: &LlmClient,
    ask: &FlowAsk,
    levels: &[TreeLevel],
) -> DescentOutcome {
    let mut outcome = DescentOutcome::default();
    for (index, level) in levels.iter().enumerate() {
        if level.options.len() < 2 || level.options.len() > MAX_DECISION_OPTIONS {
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
        if spec.validate().is_err() {
            continue;
        }
        let questions = [Question {
            spec: &spec,
            state: &level.state,
            question: &level.question,
        }];
        let mut outcomes = decide_all(client, &questions, 1, 2, None).await;
        let Some(Ok(decision)) = outcomes.pop() else {
            return outcome;
        };
        let options: Vec<&str> = level.options.iter().map(String::as_str).collect();
        let label = match_text_label(&decision.label, &options)
            .unwrap_or_default()
            .to_string();
        outcome.path.push((index, label));
        if confidence_act(&decision, level.act) {
            outcome.decision = Some(decision);
            outcome.settled = true;
            return outcome;
        }
    }
    outcome
}
