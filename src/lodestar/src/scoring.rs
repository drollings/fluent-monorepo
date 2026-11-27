//! Shadow-only comment scoring: closed verdicts over the OpenAI
//! endpoint, strict schema parsing, stub runners in tests. Every
//! failure degrades to `Unjudged` with a reason — a verdict never
//! steers, persists, or caches here; promotion waits on calibration.

use std::sync::Arc;

/// The closed verdict set: stale, ok, or verbose. Anything else is
/// not a verdict — the parser rejects it instead of guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClosedVerdict {
    /// Doc contradicts or outlives the code.
    Stale,
    /// Doc matches the code.
    Ok,
    /// Doc matches but says too much.
    Verbose,
}

/// One cited span: 1-based lines the verdict leans on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocSpan {
    /// First cited line, 1-based.
    pub start_line: u32,
    /// Last cited line, never before the first.
    pub end_line: u32,
}

/// A parsed model verdict: closed verdict, cited spans, producer
/// self-doubt (displayed, never trusted), and a short note.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelScore {
    /// Closed verdict.
    pub verdict: ClosedVerdict,
    /// Cited doc lines (may be empty).
    pub spans: Vec<DocSpan>,
    /// Producer self-doubt in 0.0..=1.0.
    pub confidence: f64,
    /// Short model note.
    pub note: String,
}

/// Shadow outcome: a score, or the honest reason there is none.
#[derive(Debug, Clone, PartialEq)]
pub enum ScoringOutcome {
    /// A schema-valid closed verdict.
    Scored(ModelScore),
    /// Transport failure, schema violation, or unknown verdict.
    Unjudged(String),
}

/// Model-text seam: prompt in, raw response out. Tests inject
/// stubs; production injects the OpenAI endpoint call. Sync by
/// construction — transport blocking lives at the call site.
pub type ScoreRunner = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// Loose wire shape: required fields strict, chatter ignored. The
/// verdict itself decodes through the closed set — no fallback.
#[derive(serde::Deserialize)]
struct RawScore {
    verdict: String,
    spans: Option<Vec<RawSpan>>,
    confidence: Option<f64>,
    note: Option<String>,
}

/// Loose wire span: validated into `DocSpan` below.
#[derive(serde::Deserialize)]
struct RawSpan {
    start_line: u32,
    end_line: u32,
}

/// Strict validation of one decoded object: closed verdict, sane
/// spans, in-range finite confidence. Extra fields were already
/// ignored by the decode — chatter, never verdicts.
fn strict_score(raw: RawScore) -> Result<ModelScore, String> {
    let verdict = match raw.verdict.as_str() {
        "stale" => ClosedVerdict::Stale,
        "ok" => ClosedVerdict::Ok,
        "verbose" => ClosedVerdict::Verbose,
        other => return Err(format!("unknown verdict {other:?}")),
    };
    let mut spans = Vec::new();
    for span in raw.spans.unwrap_or_default() {
        if span.start_line < 1 || span.end_line < span.start_line {
            return Err(format!("bad span {}..={}", span.start_line, span.end_line));
        }
        spans.push(DocSpan {
            start_line: span.start_line,
            end_line: span.end_line,
        });
    }
    let confidence = raw.confidence.unwrap_or(0.0);
    if !(0.0..=1.0).contains(&confidence) || !confidence.is_finite() {
        return Err(format!("confidence {confidence} outside 0.0..=1.0"));
    }
    Ok(ModelScore {
        verdict,
        spans,
        confidence,
        note: raw.note.unwrap_or_default(),
    })
}

/// Fenced fallback: the ```json block when the model wraps its
/// answer in prose. Fence shape only — the schema stays strict.
fn extract_fence(text: &str) -> Option<String> {
    let start = text.find("```json")?;
    let body = &text[start + 7..];
    let end = body.find("```")?;
    Some(body[..end].trim().to_string())
}

/// Parse one response through the ordered ladder: raw JSON first,
/// fenced block second. Non-JSON skips a rung; schema violations
/// stop the walk — a bad verdict never falls through to a guess.
pub fn parse_model_response(text: &str) -> Result<ModelScore, String> {
    let rungs = [
        text.trim().to_string(),
        extract_fence(text).unwrap_or_default(),
    ];
    let outcome: Result<Option<ModelScore>, String> =
        fluent_wvr::ladder::first_accept_in_order_sync(
            rungs,
            |rung: String| {
                if rung.is_empty() {
                    return Ok(None);
                }
                match serde_json::from_str::<RawScore>(&rung) {
                    Ok(raw) => match strict_score(raw) {
                        Ok(score) => Ok(Some(score)),
                        Err(reason) => Err(reason),
                    },
                    Err(_) => Ok(None),
                }
            },
            |_: &String| true,
        );
    outcome?.ok_or_else(|| "no parseable verdict".to_string())
}

/// Prompt for one doc with known symbols: the task definition
/// plus the closed set plus the JSON shape. The criteria name
/// what counts as stale (missing references, unfilled template
/// placeholders, contradiction) because the model cannot judge a
/// standard it was never given; the verdict itself still comes
/// from the model. Additive companion: the doc-only prompt stays
/// for callers without symbol context.
#[must_use]
pub fn scoring_prompt_with_context(doc: &str, known: &[String]) -> String {
    format!(
        "Judge whether this code comment matches its code. Reply with JSON only: \
         {{\"verdict\": \"stale\" | \"ok\" | \"verbose\", \"spans\": \
         [{{\"start_line\": N, \"end_line\": M}}], \"confidence\": 0.0-1.0, \
         \"note\": \"...\"}}. A comment is `stale` if it references symbols \
         not in the known-symbols list, contains an unfilled template placeholder \
         (TODO: add documentation, XXX, TBD, lorem ipsum), or contradicts the code. \
         It is `ok` if it accurately describes the code using known symbols. It is \
         `verbose` if accurate but wordy and redundant. Known symbols: {}. \
         Comment:\n{}",
        known.join(", "),
        doc
    )
}

/// Score one doc with known symbols through a runner: same
/// transport/schema degradation as [`score_comment`], with the
/// criteria-carrying prompt above.
#[must_use]
pub fn score_comment_with_context(
    doc: &str,
    known: &[String],
    runner: &ScoreRunner,
) -> ScoringOutcome {
    let prompt = scoring_prompt_with_context(doc, known);
    match runner(&prompt) {
        Err(fault) => ScoringOutcome::Unjudged(format!("transport: {fault}")),
        Ok(raw) => match parse_model_response(&raw) {
            Ok(score) => ScoringOutcome::Scored(score),
            Err(reason) => ScoringOutcome::Unjudged(format!("schema: {reason}")),
        },
    }
}
/// Prompt for one doc: the closed set plus the exact JSON shape.
/// The model fills fields; the parser decides what counts.
#[must_use]
pub fn scoring_prompt(doc: &str) -> String {
    format!(
        "Judge this code comment. Reply with JSON only: {{\"verdict\": \
         \"stale\"|\"ok\"|\"verbose\", \"spans\": [{{\"start_line\": N, \
         \"end_line\": M}}], \"confidence\": 0.0-1.0, \"note\": \"...\"}}. \
         Comment:\n{doc}"
    )
}

/// Canned-text stub: the hermetic backend. Ignores the prompt.
#[must_use]
pub fn stub_runner(response: &str) -> ScoreRunner {
    let canned = response.to_string();
    Arc::new(move |_| Ok(canned.clone()))
}

/// Always-failing stub: names the transport fault for Unjudged.
#[must_use]
pub fn failing_runner(reason: &str) -> ScoreRunner {
    let reason = reason.to_string();
    Arc::new(move |_| Err(reason.clone()))
}

/// Score one doc through a runner: transport or schema failures
/// become `Unjudged` with the reason, never an error and never a
/// guess. Shadow-only: the caller records, never steers.
#[must_use]
pub fn score_comment(doc: &str, runner: &ScoreRunner) -> ScoringOutcome {
    let prompt = scoring_prompt(doc);
    match runner(&prompt) {
        Err(fault) => ScoringOutcome::Unjudged(format!("transport: {fault}")),
        Ok(raw) => match parse_model_response(&raw) {
            Ok(score) => ScoringOutcome::Scored(score),
            Err(reason) => ScoringOutcome::Unjudged(format!("schema: {reason}")),
        },
    }
}
