//! Remote opt-in boundary: redaction hook + audit.
//!
//! The default transport is localhost-only. A remote endpoint requires an
//! explicit `allow_remote` flag plus a caller-supplied redaction hook
//! (composing the single `anonymize` entry, never a second scrubber) and
//! emits one audit record per remote call (call id, model, host, sizes —
//! never raw state bytes). Refusals are typed `Rejected`: loud
//! misconfiguration, never a silent send and never a retryable.
//!
//! The hook, once configured, applies to every send (defense in depth);
//! localhost sends without a hook are byte-identical to the pre-boundary
//! behavior. This is the only change in send behavior, and
//! only for the previously-impossible remote path.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use fluent_wvr::ArcIntern;
use fluent_wvr::WvrWorkUnit;

use crate::decision::DecisionError;

/// `RedactHook`: scrubbed text out for raw text in.
pub type RedactHook = Arc<dyn Fn(&str) -> String + Send + Sync>;
/// `AuditSink`: one record per remote call.
pub type AuditSink = Arc<dyn Fn(DecisionAudit) + Send + Sync>;

/// The canonical redaction hook over the single `anonymize` entry.
///
/// ```rust
/// use fluent_llm::decision::anonymize_hook;
///
/// assert_eq!(anonymize_hook()("server 192.168.1.1"), "server [IP_ADDRESS]");
/// ```
#[must_use]
pub fn anonymize_hook() -> RedactHook {
    Arc::new(|text: &str| crate::anonymize::anonymize(text))
}

/// Endpoint capability report: does this endpoint return logprobs and honor
/// the no-think setting, or would every decision silently degrade to the
/// text fallback? Call at startup or first use after a model swap; a
/// degrading endpoint must surface here, never as quiet fallback traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecisionProbe {
    /// `top_logprobs` entries present on the single token.
    pub logprobs: bool,
    /// How many top entries were observed.
    pub top_entries: usize,
    /// Content empty while `reasoning_content` present: the no-think
    /// setting was not honored and the token went to reasoning.
    pub reasoning_hijack: bool,
}

impl DecisionProbe {
    /// True when decisions against this endpoint would fall back to text.
    #[must_use]
    pub fn degrades_to_text(&self) -> bool {
        !self.logprobs || self.reasoning_hijack
    }

    /// Read a probe from a full chat-completion response value.
    ///
    /// ```rust
    /// use fluent_llm::decision::DecisionProbe;
    ///
    /// let body = serde_json::json!({
    ///     "choices": [{
    ///         "message": {"role": "assistant", "content": "A"},
    ///         "logprobs": {"content": [{
    ///             "token": "A", "logprob": -0.02,
    ///             "top_logprobs": [{"token": "A", "logprob": -0.02}],
    ///         }]},
    ///     }],
    /// });
    /// let probe = DecisionProbe::read(&body);
    /// assert!(probe.logprobs && !probe.degrades_to_text());
    /// ```
    #[must_use]
    pub fn read(response: &serde_json::Value) -> Self {
        let choice = response
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first());
        let content_empty = choice
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .is_none_or(|s| s.trim().is_empty());
        let reasoning = choice
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("reasoning_content"))
            .and_then(|c| c.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        let top_entries = choice
            .and_then(|c| c.get("logprobs"))
            .and_then(|l| l.get("content"))
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|e| e.get("top_logprobs"))
            .and_then(|t| t.as_array())
            .map_or(0, Vec::len);
        Self {
            logprobs: top_entries > 0,
            top_entries,
            reasoning_hijack: content_empty && reasoning,
        }
    }
}

/// One audit record per remote decision call (`DecisionAudit`). Metadata only: the prompt
/// bytes never appear here, so PII cannot leak through observability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionAudit {
    pub call_id: String,
    pub model: String,
    pub host: String,
    pub sent_bytes: usize,
    pub redaction_applied: bool,
}

impl From<DecisionAudit> for serde_json::Value {
    fn from(audit: DecisionAudit) -> Self {
        serde_json::to_value(&audit).unwrap_or(serde_json::Value::Null)
    }
}

impl From<DecisionAudit> for crate::telemetry::TelemetryEvent {
    fn from(audit: DecisionAudit) -> Self {
        let record = serde_json::to_value(&audit).unwrap_or(serde_json::Value::Null);
        Self::Audit {
            kind: crate::telemetry::AuditKind::Decision,
            record,
        }
    }
}

impl From<&DecisionAudit> for crate::telemetry::TelemetryEvent {
    fn from(audit: &DecisionAudit) -> Self {
        let record = serde_json::to_value(audit).unwrap_or(serde_json::Value::Null);
        Self::Audit {
            kind: crate::telemetry::AuditKind::Decision,
            record,
        }
    }
}

/// What `prepare` decided about one prompt (`PreparedPrompt`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPrompt {
    pub text: String,
    pub audited: bool,
}

/// Host of an endpoint URL via the shared bracket-aware extractor.
/// Single home for host parsing — no second IPv6 parser here (DRY).
fn endpoint_host(base_url: &str) -> &str {
    crate::url::extract_host(base_url)
}

/// Exact-loopback identity for the send boundary: only canonical loopback
/// forms (plus numeric `127/8` quads) send unredacted. The shared
/// SSRF-range class treats any `127.`-prefixed name as loopback, so a DNS
/// name like `127.0.0.1.evil.example` (attacker-resolved, not loopback)
/// would pass — the decision boundary must not trust DNS structure.
///
/// Delegates the canonical-three check to the shared
/// `hosts_equivalent_with(EXACT_LOOPBACK)` primitive; the pre-normalization
/// (trim, bracket-strip, case-fold) preserves this boundary's contract, and
/// the numeric `127/8` range check preserves the documented range semantics
/// that the trim-only `EXACT_LOOPBACK` class deliberately omits.
fn is_exact_loopback(host: &str) -> bool {
    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_lowercase();
    if crate::url::hosts_equivalent_with(
        &normalized,
        "127.0.0.1",
        crate::url::HostEquivalence::EXACT_LOOPBACK,
    ) {
        return true;
    }
    crate::url::is_loopback_ipv4(&normalized)
}

/// Process-wide source of redaction-policy identities. Policy IDs are
/// cache/reuse keys, never wire data.
static NEXT_POLICY_ID: AtomicU64 = AtomicU64::new(1);

/// Localhost-only by default; remote requires explicit opt-in.
#[derive(Clone, Default)]
pub struct DecisionTransport {
    allow_remote: bool,
    redact: Option<RedactHook>,
    audit: Option<AuditSink>,
    /// Identity of the text-changing policy (`0` = no hook). Clones share
    /// it; a newly installed hook always gets a fresh one.
    policy_id: u64,
}

impl DecisionTransport {
    /// Identity of the text-changing policy: same value means the same
    /// hook was cloned, so decision-cache keys may be shared. A different
    /// value separates independently constructed hooks even when they
    /// scrub identically (safe, if sometimes less cache-efficient).
    #[must_use]
    pub fn policy_id(&self) -> u64 {
        self.policy_id
    }

    /// Reject labels the configured hook would rewrite. Ballot labels are
    /// identity: redacting one changes the ballot the backend discriminates,
    /// while sending it verbatim would bypass the hook.
    pub fn validate_ballot_stability(
        &self,
        request: &crate::decision::DecideRequest,
    ) -> Result<(), crate::decision::DecisionError> {
        let Some(hook) = &self.redact else {
            return Ok(());
        };
        for (index, option) in request.options.iter().enumerate() {
            if hook(&option.label) != option.label {
                return Err(crate::decision::DecisionError::Rejected(format!(
                    "option {index} is not redaction-stable; use an opaque label and put human text in its description"
                )));
            }
        }
        Ok(())
    }

    /// Policy identity: same remote opt-in and the same hook/sink
    /// identities (pointer equality — a different closure is a
    /// different policy even when it scrubs the same strings).
    #[must_use]
    pub fn policy_eq(&self, other: &Self) -> bool {
        self.allow_remote == other.allow_remote
            && match (&self.redact, &other.redact) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
            && match (&self.audit, &other.audit) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    /// Localhost-only, no hook, no audit sink.
    #[must_use]
    pub fn local_only() -> Self {
        Self::default()
    }

    /// Opt in to remote endpoints (still requires a redaction hook to send).
    ///
    /// ```rust
    /// use fluent_llm::decision::DecisionTransport;
    ///
    /// let local = DecisionTransport::local_only();
    /// assert!(local.prepare("http://127.0.0.1:8080", "m", "hi".to_string()).is_ok());
    /// assert!(local.prepare("https://llm.example.invalid", "m", "hi".to_string()).is_err());
    /// ```
    #[must_use]
    pub fn with_allow_remote(mut self, allow: bool) -> Self {
        self.allow_remote = allow;
        self
    }

    /// Redaction hook applied to every send once configured.
    #[must_use]
    pub fn with_redact(mut self, hook: RedactHook) -> Self {
        self.redact = Some(hook);
        self.policy_id = NEXT_POLICY_ID.fetch_add(1, Ordering::Relaxed);
        self
    }

    /// Audit sink for remote calls.
    #[must_use]
    pub fn with_audit(mut self, sink: AuditSink) -> Self {
        self.audit = Some(sink);
        self
    }

    /// Redact without auditing: the caller audits once per whole send.
    ///
    /// ```rust
    /// use fluent_llm::decision::{anonymize_hook, DecisionTransport};
    ///
    /// let transport = DecisionTransport::local_only().with_redact(anonymize_hook());
    /// assert_eq!(transport.redact_text("call 10.0.0.1"), "call [IP_ADDRESS]");
    /// ```
    #[must_use]
    pub fn redact_text(&self, text: &str) -> String {
        match &self.redact {
            Some(hook) => hook(text),
            None => text.to_string(),
        }
    }

    /// Scrub a full request: prompt, state, question, and every option
    /// description. Labels are ballot identity and are never scrubbed:
    /// redacting a label would silently change the ballot the backend
    /// discriminates. Loopback without a hook stays byte-identical.
    pub fn redact_request(&self, request: &mut crate::decision::DecideRequest) {
        request.prompt = self.redact_text(&request.prompt);
        request.state = self.redact_text(&request.state);
        request.question = self.redact_text(&request.question);
        for option in &mut request.options {
            option.description = self.redact_text(&option.description);
        }
    }

    /// Endpoint policy check shared by prompt sends and structured bodies:
    /// returns the host and whether it is remote. Remote requires both the
    /// explicit opt-in and a redaction hook.
    pub(crate) fn check_endpoint(&self, base_url: &str) -> Result<(String, bool), DecisionError> {
        let host = endpoint_host(base_url).to_string();
        let remote = !is_exact_loopback(&host);
        if remote && !self.allow_remote {
            return Err(DecisionError::Rejected(format!(
                "remote decision endpoint refused without explicit opt-in: {host}"
            )));
        }
        if remote && self.redact.is_none() {
            return Err(DecisionError::Rejected(format!(
                "remote decision endpoint refused without a redaction hook: {host}"
            )));
        }
        Ok((host, remote))
    }

    /// Gate one prompt for `base_url`: refuse remote without opt-in (and
    /// without a hook), redact when a hook is configured, audit remote sends.
    pub fn prepare(
        &self,
        base_url: &str,
        model: &str,
        prompt: String,
    ) -> Result<PreparedPrompt, DecisionError> {
        let (host, remote) = self.check_endpoint(base_url)?;
        let text = match &self.redact {
            Some(hook) => hook(&prompt),
            None => prompt,
        };
        if remote {
            self.audit_send(model, host, text.len());
            Ok(PreparedPrompt {
                text,
                audited: true,
            })
        } else {
            Ok(PreparedPrompt {
                text,
                audited: false,
            })
        }
    }

    /// Emit one audit record for a remote send attempt. Callers that retry
    /// a POST audit every attempt (including retries), not just the first
    /// gate: each attempt gets its own `call_id`. Loopback sends never
    /// audit; without a sink this is a no-op.
    pub fn audit_send(&self, model: &str, host: String, sent_bytes: usize) {
        let record = DecisionAudit {
            call_id: common_core::hash::uuid_v4(),
            model: model.to_string(),
            host,
            sent_bytes,
            redaction_applied: self.redact.is_some(),
        };
        if let Some(sink) = &self.audit {
            sink(record);
        }
    }
}

/// Sanitize rung as a `WvrWorkUnit`: typed `prompt` String in, `redacted` String out.
///
/// Runs the transport gate (`prepare`) over the prompt: local-only without a
/// hook is byte-identical passthrough, while a configured hook redacts before
/// any send. A refusal (`Rejected`) surfaces as a `WorkError`, never a
/// sanitized value and never a retryable signal.
///
/// ```rust
/// use fluent_llm::decision::{DecisionTransport, SanitizeUnit};
/// use fluent_wvr::{WorkContext, WvrWorkUnit};
///
/// let unit = SanitizeUnit::new(
///     DecisionTransport::local_only(),
///     "http://127.0.0.1:8080".to_string(),
///     "m".to_string(),
/// );
/// let mut ctx = WorkContext::default();
/// ctx.set("prompt".to_string(), "hello".to_string());
/// let out = unit.execute(&ctx).expect("sanitize");
/// let text: String = out.data_ref().expect("redacted");
/// assert_eq!(text, "hello");
/// ```
pub struct SanitizeUnit {
    transport: DecisionTransport,
    base_url: String,
    model: String,
}

impl SanitizeUnit {
    #[must_use]
    pub fn new(transport: DecisionTransport, base_url: String, model: String) -> Self {
        Self {
            transport,
            base_url,
            model,
        }
    }
}

impl fluent_wvr::WvrWorkUnit for SanitizeUnit {
    fn name(&self) -> &str {
        "decision.sanitize"
    }
    fn depends(&self) -> &[fluent_wvr::ArcIntern<str>] {
        &[]
    }
    /// The sanitized-text capability: rule/cache/fallback carriers depend
    /// on it, so a sanitize refusal cancels the supervised wave through
    /// the shared `DependencyGraph` (genuine graph containment, not a
    /// manual post-wave check).
    fn provides(&self) -> &[fluent_wvr::ArcIntern<str>] {
        static PROVIDES: std::sync::LazyLock<[ArcIntern<str>; 1]> =
            std::sync::LazyLock::new(|| [ArcIntern::from("ladder.sanitized")]);
        &*PROVIDES
    }
    fn execute(
        &self,
        ctx: &fluent_wvr::WorkContext,
    ) -> Result<fluent_wvr::WorkOutput, fluent_wvr::WorkError> {
        let prompt = ctx.get::<String>("prompt");
        let prompt = prompt.as_deref().ok_or_else(|| {
            fluent_wvr::WorkError::execution_display(
                "decision.sanitize: missing typed `prompt`".to_string(),
            )
        })?;
        match self
            .transport
            .prepare(&self.base_url, &self.model, prompt.clone())
        {
            Ok(prepared) => fluent_wvr::WorkOutput::typed("redacted", &prepared.text),
            Err(error) => Err(fluent_wvr::WorkError::execution_display(error.to_string())),
        }
    }
}

fluent_wvr::impl_wvr_fieldless!(SanitizeUnit);

impl fluent_wvr::WvrDescribable for SanitizeUnit {
    fn describe(&self) -> serde_json::Value {
        fluent_wvr::describe_wvr_work_unit(
            self.name(),
            self.depends(),
            self.provides(),
            Some("pure"),
        )
    }
}

fluent_wvr::impl_wvr_component!(SanitizeUnit);
