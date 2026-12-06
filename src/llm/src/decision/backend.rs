//! Backend substitution seam for bounded judgments.
//!
//! `DecideBackend` takes an owned `DecideRequest` (rendered prompt plus
//! structured state, labelled options, kind) and returns a `Decision`. The
//! boxed-future shape follows the `BackendLoader::load` precedent — no
//! `async-trait` crate. The logprobs-over-chat path stays the default
//! adapter inside `LlmClient`; a native multi-question endpoint overrides
//! `decide_batch`, which otherwise fans out per-question calls in order
//! (the trait carries no `Runtime`, so the default cannot spawn a
//! `ResultPool`; see `decide_batch_concurrent` for the `join_all` helper
//! and `bulk.rs` for the pool-backed `decide_all`).
//! `ScriptedDecideBackend` is the hermetic double for consumer tests.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use common_core::sync::lock;

use crate::decision::{Decision, DecisionError, DecisionKind, DecisionProbe};

/// One labelled option with an optional description for native endpoints
/// that rank option text rather than single tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionOption {
    /// Ballot identity. Must be invariant under the configured redaction
    /// hook (use an opaque token); identifying text belongs in `description`.
    pub label: String,
    pub description: String,
}

/// Owned judgment request (`DecideRequest`): everything a backend needs,
/// no borrows, so it crosses the `dyn` boundary and the pool without
/// per-element dispatch. See `ScriptedDecideBackend` for construction.
/// Prefer [`DecideRequest::builder`] over struct literals for new callers.
#[derive(Debug, Clone, PartialEq, Eq, bon::Builder)]
pub struct DecideRequest {
    pub prompt: String,
    pub state: String,
    pub question: String,
    /// Rendered template plus question without the state: what a native
    /// endpoint should discriminate on. Empty for legacy raw callers (who
    /// send `question`/`prompt` directly); populated by the spec renderer.
    #[builder(default)]
    pub instructions: String,
    /// Identity of the redaction policy that already scrubbed this request
    /// (`None` = unscrubbed): backends skip re-scrubbing only when this
    /// matches their own transport's live policy. A hookless sender leaves
    /// `None` so a backend with a configured hook still scrubs.
    pub redacted_policy: Option<u64>,
    /// Decision-point identity (the calibration point). Empty is the legacy
    /// raw-prompt path; task-value gates reject empty.
    #[builder(default)]
    pub question_id: String,
    #[builder(default)]
    pub options: Vec<DecisionOption>,
    pub kind: DecisionKind,
    #[builder(default)]
    pub version: u64,
    pub timeout: std::time::Duration,
    pub model: String,
}

/// `BatchFuture`: boxed batch outcome future for [`DecideBackend::decide_batch`].
pub type BatchFuture<'a> =
    Pin<Box<dyn Future<Output = Vec<Result<Decision, DecisionError>>> + Send + 'a>>;

/// A decision backend: one judgment per request, batch override for native
/// multi-question endpoints. `dyn` lives on the client (one vtable per
/// call), never per bulk element.
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use fluent_llm::client::LlmClient;
/// use fluent_llm::decision::{Decision, ScriptedDecideBackend};
///
/// let backend = Arc::new(ScriptedDecideBackend::canned(
///     Decision::from_distribution(
///         "A",
///         vec![("A".to_string(), 1.0)],
///         "stub".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ));
/// let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
/// client.decider.decide_backend = Some(backend);
/// ```
pub trait DecideBackend: Send + Sync {
    /// Answer one request.
    fn decide(
        &self,
        request: DecideRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Decision, DecisionError>> + Send + '_>>;

    /// True for in-process trusted backends (scripted doubles, local
    /// deterministic policies): no endpoint, no network, no transport
    /// gate — the caller must not use a fictitious URL as a grant.
    /// Network backends return `false` (the default) and own their
    /// endpoint policy at their POST.
    fn is_local_trusted(&self) -> bool {
        false
    }

    /// Native probe for non-chat backends. The default reports no native
    /// probe (`Ok(None)`) so the caller refuses chat-style probing rather
    /// than sending OpenAI chat JSON to a non-generative endpoint.
    fn probe(
        &self,
        _model: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<DecisionProbe>, DecisionError>> + Send + '_>>
    {
        Box::pin(async move { Ok(None) })
    }

    /// Maximum options this backend accepts in one request (`None` for
    /// no backend-specific cap). The default is the chat single-token
    /// distribution cap; capable native backends override to lift it
    /// instead of inheriting a universal chat limit.
    fn max_options(&self) -> Option<usize> {
        Some(crate::decision::MAX_DECISION_OPTIONS)
    }

    /// Cache scope for this backend (`None` for in-process doubles with no
    /// endpoint). Network backends return their normalized endpoint URL so
    /// distinct backends never collide in a shared [`DecisionCache`].
    fn cache_identity(&self) -> Option<&str> {
        None
    }

    /// Answer many requests, outputs aligned with inputs. The default fans
    /// out sequential per-question calls; a native endpoint overrides this
    /// with one multi-question round trip.
    ///
    /// Sequential by default because the trait carries no `Runtime` and so
    /// cannot spawn a `ResultPool` (the `decide_all`-style pool fan-out
    /// lives in `bulk.rs` behind a caller-owned `DecidePool`). For
    /// concurrent fan-out without a native endpoint see
    /// [`DecideBackend::decide_batch_concurrent`]; for pool-backed bulk
    /// judgments see `decide_all` / `DecidePool`.
    fn decide_batch(&self, requests: Vec<DecideRequest>) -> BatchFuture<'_> {
        Box::pin(async move {
            let mut outcomes = Vec::with_capacity(requests.len());
            for request in requests {
                outcomes.push(self.decide(request).await);
            }
            outcomes
        })
    }

    /// Concurrent fan-out helper: `join_all` over [`DecideBackend::decide`],
    /// outputs aligned with inputs. Order-preserving; requires the backend
    /// to be safe under concurrent `decide` (both shipped backends are:
    /// `ScriptedDecideBackend` records under a mutex, native endpoints are
    /// stateless per request).
    ///
    /// This is the non-pool concurrent path: no `Runtime`, no `ResultPool`,
    /// no backpressure tuning. When the caller owns a `Runtime` and needs
    /// bounded concurrency, prefer the pool-based `decide_all` /
    /// `DecidePool` in `bulk.rs`; when the endpoint supports it, override
    /// [`DecideBackend::decide_batch`] with one multi-question round trip.
    fn decide_batch_concurrent(&self, requests: Vec<DecideRequest>) -> BatchFuture<'_> {
        Box::pin(async move {
            let futures: Vec<_> = requests.into_iter().map(|r| self.decide(r)).collect();
            futures_util::future::join_all(futures).await
        })
    }
}

/// Scripted hermetic double: pops scripted outcomes in order (recording
/// every request), falls back to the canned decision, else errors loudly
/// on exhaustion instead of inventing an answer.
///
/// ```rust
/// use fluent_llm::client::block_on;
/// use fluent_llm::decision::{DecideRequest, Decision, DecisionKind, ScriptedDecideBackend, DecideBackend};
///
/// let backend = ScriptedDecideBackend::canned(
///     Decision::from_distribution(
///         "A",
///         vec![("A".to_string(), 1.0)],
///         "stub".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// );
/// let request = DecideRequest {
///     instructions: String::new(),
///     redacted_policy: None,
///     prompt: "hi".to_string(),
///     state: String::new(),
///     question: "hi".to_string(),
///     question_id: "intent".to_string(),
///     options: Vec::new(),
///     kind: DecisionKind::Choice,
///     version: 1,
///     timeout: std::time::Duration::from_secs(1),
///     model: "stub".to_string(),
/// };
/// let d = block_on(backend.decide(request)).expect("scripted");
/// assert_eq!(d.label, "A");
/// ```
pub struct ScriptedDecideBackend {
    script: Mutex<VecDeque<Result<Decision, DecisionError>>>,
    seen: Mutex<Vec<DecideRequest>>,
    canned: Option<Decision>,
}

impl ScriptedDecideBackend {
    /// Pop `script` in order; error loudly once exhausted.
    #[must_use]
    pub fn new(script: Vec<Result<Decision, DecisionError>>) -> Self {
        Self {
            script: Mutex::new(script.into()),
            seen: Mutex::new(Vec::new()),
            canned: None,
        }
    }

    /// Answer every request with `decision`, recording each one.
    #[must_use]
    pub fn canned(decision: Decision) -> Self {
        Self {
            script: Mutex::new(VecDeque::new()),
            seen: Mutex::new(Vec::new()),
            canned: Some(decision),
        }
    }

    /// Prompts received so far, in order.
    #[must_use]
    pub fn prompts(&self) -> Vec<String> {
        lock(&self.seen).iter().map(|r| r.prompt.clone()).collect()
    }

    /// Full requests received so far, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<DecideRequest> {
        lock(&self.seen).clone()
    }
}

impl DecideBackend for ScriptedDecideBackend {
    fn is_local_trusted(&self) -> bool {
        true
    }

    fn max_options(&self) -> Option<usize> {
        None
    }

    fn decide(
        &self,
        request: DecideRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Decision, DecisionError>> + Send + '_>> {
        lock(&self.seen).push(request);
        let outcome = lock(&self.script)
            .pop_front()
            .or_else(|| self.canned.clone().map(Ok))
            .unwrap_or_else(|| Err(DecisionError::Unavailable("script exhausted".to_string())));
        Box::pin(async move { outcome })
    }
}
