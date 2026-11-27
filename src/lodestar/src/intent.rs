//! Intent verdicts from routing signals: caller-seeking,
//! definition-seeking, conceptual, or unknown. Structural rules over
//! predicate/subject/object plus role slots — never regexes over raw
//! text. The layer advises only: nothing steers on these verdicts
//! until a later milestone earns it with the calibration below, and
//! confidence is reported, never trusted.

use std::sync::OnceLock;

/// What the asker wants: callers, a definition, an explanation, or
/// none of the above (ambiguous — must not route confidently).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Intent {
    /// Who calls/names X.
    CallerSeeking,
    /// What X is / where X is defined.
    DefinitionSeeking,
    /// How/why explanations.
    Conceptual,
    /// Ambiguous or unparseable — never steered on.
    Unknown,
}

/// One verdict: the intent plus the uncalibrated confidence that
/// produced it (reported, never trusted).
#[derive(Debug, Clone, PartialEq)]
pub struct IntentVerdict {
    /// The verdict.
    pub intent: Intent,
    /// Rule-match strength in `[0, 1]`. Uncalibrated until the
    /// honesty pass measures it — display only.
    pub confidence: f64,
    /// Predicate lemma that fired the rule, if any.
    pub predicate: Option<String>,
    /// Subject or argument the verdict hangs on, if any.
    pub target: Option<String>,
}

/// Warmed tables, set once per process before the first query by an
/// explicit `warm_tables` call at the serving edge. `None` (never
/// warmed, or warming failed) means fresh-build — tests and
/// unwarmed paths never read the artifact.
static WARMED: OnceLock<Option<spacy_rs::tokenizer::CompiledTables>> = OnceLock::new();

/// Warm the shared pipeline from a state-dir artifact, building and
/// storing it on first serving use when absent. Never fails: any
/// fault leaves fresh-build in place.
pub fn warm_tables(state_dir: &std::path::Path) {
    let _ = WARMED.get_or_init(|| {
        if let Some(tables) = crate::compiled_tables::load_tables(state_dir) {
            return Some(tables);
        }
        let pipeline = spacy_rs::pipeline::NlpPipeline::en_default().ok()?;
        let snapshot = pipeline.tokenizer().export_compiled().ok()?;
        let _ = crate::compiled_tables::save_tables(state_dir, &snapshot);
        Some(snapshot)
    });
}

fn pipeline() -> &'static spacy_rs::pipeline::NlpPipeline {
    static PIPELINE: OnceLock<spacy_rs::pipeline::NlpPipeline> = OnceLock::new();
    PIPELINE.get_or_init(|| {
        if let Some(tables) = WARMED.get().and_then(|warmed| warmed.as_ref()) {
            if let Ok(warmed) =
                spacy_rs::pipeline::NlpPipeline::en_default_with_tables(tables)
            {
                return warmed;
            }
        }
        spacy_rs::pipeline::NlpPipeline::en_default().expect("hermetic English pipeline")
    })
}

/// Classify one query from its first sentence's routing signal.
/// Closed rule set — every arm below names the probe that earned
/// it; unprobed phrasings fall through to [`Intent::Unknown`] by
/// construction.
#[must_use]
pub fn classify(query: &str) -> IntentVerdict {
    classify_with(pipeline(), query)
}

/// Classify against an explicit pipeline: the fresh-vs-warmed parity
/// pin composes this, serving composes [`classify`].
#[must_use]
pub(crate) fn classify_with(
    pipeline: &spacy_rs::pipeline::NlpPipeline,
    query: &str,
) -> IntentVerdict {
    let Ok(doc) = pipeline.process_sync(query, None) else {
        return unknown();
    };
    let mut signals = spacy_rs::routing::extract_routing_signals(&doc);
    let Some(signal) = signals.pop() else {
        return unknown();
    };
    // Caller-seeking: who/what calls X, callers/use of X.
    // Priority first: a call predicate with an object beats the
    // "what is X" shape below ("what calls load" is not a definition
    // question). The object falls back to the unattached dependent:
    // snake_case names parse as `dep`, not `pobj`, so the of-target
    // lands in dependents instead of arguments.
    if signal.predicate == "call"
        && (signal.direct_object.is_some() || !signal.dependents.is_empty())
    {
        let target = signal
            .direct_object
            .clone()
            .or_else(|| signal.dependents.first().cloned());
        return verdict(Intent::CallerSeeking, 0.9, &signal, target);
    }
    if signal.predicate == "use"
        && signal.subject.as_deref() == Some("who")
        && signal.direct_object.is_some()
    {
        return verdict(
            Intent::CallerSeeking,
            0.85,
            &signal,
            signal.direct_object.clone(),
        );
    }
    if signal.predicate == "caller" && (has_of_arg(&signal) || !signal.dependents.is_empty()) {
        return verdict(Intent::CallerSeeking, 0.85, &signal, of_arg(&signal));
    }
    if signal.direct_object.as_deref() == Some("caller") && has_of_arg(&signal) {
        return verdict(Intent::CallerSeeking, 0.8, &signal, of_arg(&signal));
    }
    // Definition-seeking: define X, what is X, where is X, the
    // definition of X.
    if signal.predicate == "define" && !signal.dependents.is_empty() {
        let target = signal.dependents.first().cloned();
        return verdict(Intent::DefinitionSeeking, 0.85, &signal, target);
    }
    if signal.subject.as_deref() == Some("what")
        && signal.direct_object.is_none()
        && signal.arguments.is_empty()
    {
        return verdict(
            Intent::DefinitionSeeking,
            0.75,
            &signal,
            Some(signal.predicate.clone()),
        );
    }
    // Snake_case subjects head the query with "what" instead of the
    // symbol (no subject slot): the topic sits in dependents beside
    // the do-auxiliaries. Same intent, different parse seat.
    if signal.predicate == "what" && signal.subject.is_none() && signal.direct_object.is_none() {
        let target = signal
            .dependents
            .iter()
            .find(|dependent| *dependent != "do" && *dependent != "does" && *dependent != "did")
            .cloned();
        if target.is_some() {
            return verdict(Intent::DefinitionSeeking, 0.75, &signal, target);
        }
    }
    if signal.qualifiers.iter().any(|q| q == "where") {
        return verdict(
            Intent::DefinitionSeeking,
            0.8,
            &signal,
            Some(where_target(&signal)),
        );
    }
    if signal.direct_object.as_deref() == Some("definition") && has_of_arg(&signal) {
        return verdict(Intent::DefinitionSeeking, 0.85, &signal, of_arg(&signal));
    }
    if signal.dependents.iter().any(|d| d == "definition") && has_of_arg(&signal) {
        return verdict(Intent::DefinitionSeeking, 0.8, &signal, of_arg(&signal));
    }
    // Conceptual: how/why questions, explanations, about-topics.
    // The question word qualifies single-word subjects but drops to
    // an unattached dependent beside multi-word ones — either seat
    // counts, since the ladder serves every conceptual query the
    // same way regardless of where the parser files the word.
    if signal.qualifiers.iter().any(|q| q == "how" || q == "why")
        || signal
            .dependents
            .iter()
            .any(|dependent| dependent == "how" || dependent == "why")
    {
        return verdict(
            Intent::Conceptual,
            0.85,
            &signal,
            signal.direct_object.clone(),
        );
    }
    if signal.predicate == "explain"
        && (signal.direct_object.is_some() || !signal.dependents.is_empty())
    {
        let target = signal
            .direct_object
            .clone()
            .or_else(|| signal.dependents.first().cloned());
        return verdict(Intent::Conceptual, 0.7, &signal, target);
    }
    if signal.arguments.iter().any(|(prep, _)| prep == "about") {
        let target = signal
            .arguments
            .iter()
            .find(|(prep, _)| prep == "about")
            .map(|(_, object)| object.clone());
        return verdict(Intent::Conceptual, 0.7, &signal, target);
    }
    unknown()
}

fn has_of_arg(signal: &spacy_rs::routing::RoutingSignal) -> bool {
    of_arg(signal).is_some()
}

fn of_arg(signal: &spacy_rs::routing::RoutingSignal) -> Option<String> {
    signal
        .arguments
        .iter()
        .find(|(prep, _)| prep == "of" || prep == "to")
        .map(|(_, object)| object.clone())
        // Parser fallback: names the grammar cannot attach (dep,
        // not pobj) land in dependents; the head's lone nominal
        // dependent is the of-target by construction.
        .or_else(|| signal.dependents.first().cloned())
}

/// The defined symbol in a where-construction: the attached object
/// when the parser keeps one, else the predicate unless it is the
/// copula or the construction word itself, else the content
/// dependent. Single-word symbols surface as the predicate;
/// snake_case drops to a dependent and SCREAMING to the object.
fn where_target(signal: &spacy_rs::routing::RoutingSignal) -> String {
    if let Some(object) = signal.direct_object.clone() {
        return object;
    }
    if signal.predicate != "be" && signal.predicate != "defined" {
        return signal.predicate.clone();
    }
    if let Some(symbol) = signal
        .dependents
        .iter()
        .find(|dependent| *dependent != "be" && *dependent != "defined")
    {
        return symbol.clone();
    }
    signal.predicate.clone()
}

fn verdict(
    intent: Intent,
    confidence: f64,
    signal: &spacy_rs::routing::RoutingSignal,
    target: Option<String>,
) -> IntentVerdict {
    IntentVerdict {
        intent,
        confidence,
        predicate: Some(signal.predicate.clone()),
        target: target.map(|name| surface_for(signal, &name).unwrap_or(name)),
    }
}

/// Surface token for a lemma: the pipeline lemmatizes heads
/// ("PipelineStats" -> "pipelinestat") but the index keys surface
/// forms, so targets name the token, never the lemma. Inverts the
/// pipeline's own lemma mapping first, falls back to a
/// case-insensitive token match; no match keeps the lemma and
/// resolution fails closed downstream.
fn surface_for(signal: &spacy_rs::routing::RoutingSignal, lemma: &str) -> Option<String> {
    if let Some(index) = signal.lemmas.iter().position(|other| other == lemma) {
        if let Some(token) = signal.tokens.get(index) {
            return Some(token.clone());
        }
    }
    let want = lemma.to_lowercase();
    signal
        .tokens
        .iter()
        .find(|token| token.to_lowercase() == want)
        .cloned()
}

fn unknown() -> IntentVerdict {
    IntentVerdict {
        intent: Intent::Unknown,
        confidence: 0.0,
        predicate: None,
        target: None,
    }
}
