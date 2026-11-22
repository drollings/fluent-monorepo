//! LLM telemetry vocabulary + structured events — the single owner.
//!
//! This module owns `ToolName` (the router-relevant tool names, including the LLM
//! spells `Embed`, `LlmComplete`, `LlmStream`, `Classify`, `Summarize`),
//! `ProviderCategory` (routing-decision categories — never a provider name),
//! and `FeatureName` (usage-tracking features), plus the structured event
//! contract — `TelemetryEvent`, `TelemetrySink`, `TracingSink`, `NoopSink` —
//! because the event type is typed over the vocabulary and could not stay
//! behind without either a second vocabulary definition or a
//! `common-core → fluent-llm` dependency cycle (dependencies flow
//! `fluent-llm → common-core`, never the reverse). Dependencies are
//! `serde`/`serde_json`/`tracing` only.
//!
//! What stays in `common_core::telemetry`: the generic failure taxonomy —
//! `FailureClass` + `label()` — which `llm::http_class` composes via its
//! single-definition re-export (do not reintroduce a duplicate). This
//! module owns the LLM/router vocabulary: the one `snake_case` label set
//! in the workspace, plus the PII-free event envelope over it.
//!
//! Calibration: these are task-value routing/usage labels,
//! not producer confidence — a `llm_complete` event label never endorses the
//! output's correctness.

use std::sync::Arc;

use serde::Serialize;

/// Router-relevant tool names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolName {
    Search,
    Embed,
    LlmComplete,
    LlmStream,
    Classify,
    Summarize,
    Score,
    Filter,
    Transform,
}

/// Provider categories for routing decisions — never the provider name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCategory {
    FirstPartyCloud,
    ThirdPartyCloud,
    Local,
    Proxy,
    Unknown,
}

/// Feature names for usage tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureName {
    OutputSanitization,
    InjectionDetection,
    SearchFusion,
    SecretMasking,
    PiiAnonymize,
    PlanRoute,
    RigorRoute,
    KvCacheRestore,
    FrontierFallback,
    DiscoveryPoll,
}

// ─── Structured events ───────
// The event contract follows the vocabulary — it is typed over the
// three enums above. `FailureClass` (the one generic piece) stays in
// `common-core`; the variants below reference it through the single
// `http_class` re-export, never a duplicate definition.

/// A structured telemetry event. Every variant carries only controlled-vocabulary or numeric fields. No free strings, no PII.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
/// ─── Structured events ───────
/// The event contract follows the vocabulary — it is typed over the
/// three enums above. `FailureClass` (the one generic piece) stays in
/// `common-core`; the variants below reference it through the single
/// `http_class` re-export, never a duplicate definition.
/// A structured telemetry event. Every variant carries only controlled-vocabulary or numeric fields. No free strings, no PII.
pub enum TelemetryEvent {
    ToolInvoked {
        tool: ToolName,
    },
    ToolCompleted {
        tool: ToolName,
        duration_ms: u64,
        success: bool,
    },
    Routing {
        category: ProviderCategory,
    },
    Error {
        class: crate::http_class::FailureClass,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    FeatureUsed {
        feature: FeatureName,
    },
    /// Metadata-only audit envelope (`DecisionAudit` / `ReviewAudit` via
    /// `From`). `record` is the audit struct as JSON (counts/sizes/hosts,
    /// never raw values), `kind` pins which audit it is.
    Audit {
        kind: AuditKind,
        record: serde_json::Value,
    },
}

/// Which metadata-only audit an [`TelemetryEvent::Audit`] envelope carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    Decision,
    Review,
}

/// A sink for structured telemetry events.
pub trait TelemetrySink: Send + Sync {
    fn emit(&self, event: &TelemetryEvent);
}

/// Sink that writes events to the tracing system as structured info logs.
pub struct TracingSink;

impl TelemetrySink for TracingSink {
    fn emit(&self, event: &TelemetryEvent) {
        tracing::info!(
            target: "router.telemetry",
            event = %serde_json::to_string(event).unwrap_or_else(|_| "serialization_error".into()),
            "telemetry event"
        );
    }
}

/// Sink that discards all events (for tests and when telemetry is disabled).
pub struct NoopSink;

impl TelemetrySink for NoopSink {
    fn emit(&self, _event: &TelemetryEvent) {}
}

// ─── Shared audit seam (proposal 3) ─────────────────────────────────────────
// One generic sink over metadata-only audit records (`DecisionAudit`,
// `ReviewAudit` — both `Serialize + Clone`, never raw values). Existing
// per-call sinks (`decision::AuditSink`, `anonymize::ReviewAuditSink`)
// keep working unchanged; this trait is the shared vocabulary they bridge
// into via `FnAuditSink` + `From<...> for TelemetryEvent` impls beside
// each audit struct (leaf `telemetry` never imports `decision`).

/// Shared audit sink over serializable metadata-only records.
pub trait AuditSink<T: Serialize>: Send + Sync {
    /// Emit one audit record (metadata only, never raw values).
    fn emit(&self, record: &T);
}

/// Emit one audit record through an optional sink; `None` is a no-op.
/// Never panics: serialization failures inside sinks must be handled by
/// the sink, not here.
pub fn emit_audit<T: Serialize>(sink: Option<&Arc<dyn AuditSink<T>>>, record: &T) {
    if let Some(sink) = sink {
        sink.emit(record);
    }
}

impl<T: Serialize + Send + Sync> AuditSink<T> for TracingSink {
    fn emit(&self, record: &T) {
        tracing::info!(
            target: "router.telemetry",
            record = %serde_json::to_value(record).map_or_else(
                |_| "serialization_error".to_string(),
                |v| v.to_string()
            ),
            "audit event"
        );
    }
}

impl<T: Serialize + Send + Sync> AuditSink<T> for NoopSink {
    fn emit(&self, _record: &T) {}
}

/// Adapter from legacy by-value `Fn(T)` sinks to [`AuditSink<T>`].
/// Lets existing `Arc<dyn Fn(DecisionAudit)>` / `Arc<dyn Fn(ReviewAudit)>`
/// closures feed the shared seam without changing their call sites.
pub struct FnAuditSink<T>(pub Arc<dyn Fn(T) + Send + Sync>);

impl<T> FnAuditSink<T> {
    /// Wrap a by-value `Fn(T)` sink.
    #[must_use]
    pub fn new(sink: Arc<dyn Fn(T) + Send + Sync>) -> Self {
        Self(sink)
    }
}

impl<T: Serialize + Clone + Send + Sync> AuditSink<T> for FnAuditSink<T> {
    fn emit(&self, record: &T) {
        (self.0)(record.clone());
    }
}

impl<T: Serialize + Send + Sync> AuditSink<T> for Arc<dyn Fn(&T) + Send + Sync> {
    fn emit(&self, record: &T) {
        (**self)(record);
    }
}
