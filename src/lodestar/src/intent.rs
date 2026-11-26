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

fn pipeline() -> &'static spacy_rs::pipeline::NlpPipeline {
    static PIPELINE: OnceLock<spacy_rs::pipeline::NlpPipeline> = OnceLock::new();
    PIPELINE.get_or_init(|| {
        spacy_rs::pipeline::NlpPipeline::en_default().expect("hermetic English pipeline")
    })
}

/// Classify one query from its first sentence's routing signal.
/// Closed rule set — every arm below names the probe that earned
/// it; unprobed phrasings fall through to [`Intent::Unknown`] by
/// construction.
#[must_use]
pub fn classify(query: &str) -> IntentVerdict {
    let Ok(doc) = pipeline().process_sync(query, None) else {
        return unknown();
    };
    let mut signals = spacy_rs::routing::extract_routing_signals(&doc);
    let Some(signal) = signals.pop() else {
        return unknown();
    };
    // Caller-seeking: who/what calls X, callers/use of X.
    // Priority first: a call predicate with an object beats the
    // "what is X" shape below ("what calls load" is not a definition
    // question).
    if signal.predicate == "call" && signal.direct_object.is_some() {
        return verdict(
            Intent::CallerSeeking,
            0.9,
            &signal,
            signal.direct_object.clone(),
        );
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
    if signal.predicate == "caller" && has_of_arg(&signal) {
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
    if signal.qualifiers.iter().any(|q| q == "where") {
        return verdict(
            Intent::DefinitionSeeking,
            0.8,
            &signal,
            Some(signal.predicate.clone()),
        );
    }
    if signal.direct_object.as_deref() == Some("definition") && has_of_arg(&signal) {
        return verdict(Intent::DefinitionSeeking, 0.85, &signal, of_arg(&signal));
    }
    if signal.dependents.iter().any(|d| d == "definition") && has_of_arg(&signal) {
        return verdict(Intent::DefinitionSeeking, 0.8, &signal, of_arg(&signal));
    }
    // Conceptual: how/why questions, explanations, about-topics.
    if signal.qualifiers.iter().any(|q| q == "how" || q == "why") {
        return verdict(
            Intent::Conceptual,
            0.85,
            &signal,
            signal.direct_object.clone(),
        );
    }
    if signal.predicate == "explain" && signal.direct_object.is_some() {
        return verdict(
            Intent::Conceptual,
            0.7,
            &signal,
            signal.direct_object.clone(),
        );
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
        target,
    }
}

fn unknown() -> IntentVerdict {
    IntentVerdict {
        intent: Intent::Unknown,
        confidence: 0.0,
        predicate: None,
        target: None,
    }
}
