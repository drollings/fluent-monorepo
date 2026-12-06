//! Bulk helpers over concrete types with shared-state layout.
//!
//! `decide_all` fans `&[Question]` out over the existing `ResultPool` (no new
//! pool, no bare spawn, no per-call runtime): the state renders once per
//! question from the shared borrow, submissions run concurrently under the
//! caller's cap, and outputs preserve input order via `submit_all`.
//! `bulk_filter` / `bulk_rerank` / `bulk_route` are pure post-processors.

use std::sync::Arc;

use fluent_concurrency::pool::{ResultPool, ResultPoolError};
use fluent_wvr::WvrRuntime;

use crate::client::LlmClient;
use crate::decision::{
    CacheKeyInput, DecideRequest, Decision, DecisionCache, DecisionError, DecisionOption, Question,
    QuestionSpec, decide_verdict,
};

/// Owned bulk job: the full validated request. Borrowed `Question`s render
/// into these before fan-out so the pool owns `'static` work. The job
/// carries `state`/`question`/`model` through scheduling — never dropped
/// and reconstructed — so the sender transmits what was rendered.
type OwnedJob = DecideRequest;

/// Rendered requests become owned jobs: identity — the single
/// request→job mapping every pool path shares (fan-out, cached misses,
/// sync judge).
fn requests_to_jobs(requests: Vec<DecideRequest>) -> Vec<OwnedJob> {
    requests
}

/// Owned-request pool fan-out: one `try_submit_all` round over `pool`,
/// outputs aligned with inputs, pool errors mapped into `Unavailable`.
///
/// Deprecated: the canonical pre-rendered fan-out is
/// [`decide_bulk_requests`]; this shim exists for external callers only.
#[deprecated(note = "use `decide_bulk_requests(pool, requests, BulkAdmission::FailFast, abort)`")]
pub async fn decide_requests_with_pool(
    pool: &DecidePool,
    requests: Vec<DecideRequest>,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    decide_bulk_requests(pool, requests, BulkAdmission::FailFast, abort).await
}

/// Bounded owned-request pool fan-out: one `submit_all` round over
/// `pool` (waits for space).
///
/// Deprecated: see [`decide_requests_with_pool`].
#[deprecated(note = "use `decide_bulk_requests(pool, requests, BulkAdmission::Wait, abort)`")]
pub async fn decide_requests_with_pool_wait(
    pool: &DecidePool,
    requests: Vec<DecideRequest>,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    decide_bulk_requests(pool, requests, BulkAdmission::Wait, abort).await
}

/// One `try_submit_all` round over a raw pool with the shared mapping.
/// Fail-fast preserved: a full queue fails that job instead of waiting,
/// so bulk behavior is unchanged by the pool's submit convention.
async fn submit_owned(
    pool: &ResultPool<OwnedJob, Decision, DecisionError>,
    requests: Vec<DecideRequest>,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    let jobs = requests_to_jobs(requests);
    let mut out = Vec::with_capacity(jobs.len());
    for result in pool.try_submit_all(jobs, abort).await {
        out.push(result.map_err(pool_error));
    }
    out
}

/// One `submit_all` round over a raw pool with the shared mapping:
/// waits for queue space instead of failing fast. The reusable bounded
/// bulk path — same job mapping and per-index alignment as
/// [`submit_owned`], only the admission semantics differ (wait vs
/// reject). Legacy fail-fast entry points stay on `try_submit_all`.
async fn submit_owned_wait(
    pool: &ResultPool<OwnedJob, Decision, DecisionError>,
    requests: Vec<DecideRequest>,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    let jobs = requests_to_jobs(requests);
    let mut out = Vec::with_capacity(jobs.len());
    for result in pool.submit_all(jobs, abort).await {
        out.push(result.map_err(pool_error));
    }
    out
}

fn pool_error(error: ResultPoolError<DecisionError>) -> DecisionError {
    fluent_concurrency::pool::map_pool_error(
        error,
        |pool| DecisionError::Unavailable(pool.to_string()),
        || DecisionError::Unavailable("bulk submit canceled".to_string()),
        |inner| inner,
    )
}

/// Caller-owned decision pool: a `ResultPool` bound to one client's
/// prompt handler, living across calls instead of per call.
///
/// Pool sizing (`cap`, `queue_capacity`) is backpressure tuning owned by
/// the caller (router/orchestrator), not by the decision library: a
/// saturated pool slows submitters down, never changes a verdict.
///
/// The pool records the client it was bound to (`api_base`/`model`/
/// backend presence). Bulk entry points validate that the rendering
/// client matches before sending, so a reused pool cannot silently
/// transmit under the wrong model or endpoint.
///
/// Canonical bulk surface is [`decide_bulk`] (questions) plus
/// [`decide_bulk_requests`] (pre-rendered requests) parameterized by
/// [`BulkPool`]/[`BulkAdmission`]/[`BulkCache`]; the `decide_all*` and
/// `decide_requests_*` names below are thin delegates for compatibility.
pub struct DecidePool {
    pool: ResultPool<OwnedJob, Decision, DecisionError>,
    api_base: String,
    model: String,
    has_backend: bool,
    transport: crate::decision::DecisionTransport,
    think: Option<bool>,
    extra_body_params: Option<serde_json::Value>,
}

impl DecidePool {
    /// Build a pool bound to `client`'s prompt handler. Degenerate bounds
    /// clamp to 1, matching the ephemeral path.
    pub fn new(
        runtime: Arc<dyn WvrRuntime>,
        client: &LlmClient,
        cap: usize,
        queue_capacity: usize,
    ) -> Self {
        let pool = ResultPool::new(runtime, cap.max(1), queue_capacity.max(1), {
            let client = client.clone();
            move |job: OwnedJob| {
                let client = client.clone();
                async move { client.decide_request(job).await }
            }
        });
        Self {
            pool,
            api_base: client.decider.api_base().to_string(),
            model: client.decider.model().to_string(),
            has_backend: client.decider.decide_backend.is_some(),
            transport: client.decider.decision_transport.clone(),
            think: client.decider.config().think,
            extra_body_params: client.decider.config().extra_body_params.clone(),
        }
    }

    /// True when `client` is the same sending identity this pool was
    /// bound to: same endpoint, same model, same backend presence.
    /// A mismatch must fail closed before any send.
    #[must_use]
    pub fn matches_client(&self, client: &LlmClient) -> bool {
        self.api_base == client.decider.api_base()
            && self.model == client.decider.model()
            && self.has_backend == client.decider.decide_backend.is_some()
            && self.transport.policy_eq(&client.decider.decision_transport)
            && self.think == client.decider.config().think
            && self.extra_body_params == client.decider.config().extra_body_params
    }

    /// The configured number of workers, stable for the pool's lifetime.
    #[must_use]
    pub fn worker_count(&self) -> usize {
        self.pool.worker_count()
    }

    /// Shut the pool down: close the queue and await the workers.
    pub async fn shutdown(self) {
        self.pool.shutdown().await;
    }
}

/// Admission control for bulk fan-out: fail-fast rejects on a full
/// queue, wait applies backpressure instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BulkAdmission {
    /// Fail-fast: a full queue fails that job with `Unavailable`.
    #[default]
    FailFast,
    /// Bounded: wait for queue space instead of failing.
    Wait,
}

/// Pool scope for [`decide_bulk`]: reuse a caller-owned pool across
/// calls, or build an ephemeral pool for one call. When the client owns a
/// [`DecideBackend`](crate::decision::DecideBackend), the backend owns
/// batching and the pool never sends — but a borrowed pool that fails
/// [`DecidePool::matches_client`] still fails closed before any send.
pub enum BulkPool<'a> {
    /// Reuse across calls; shut down when the owner is done.
    Borrowed(&'a DecidePool),
    /// Build for one call then shut down; bounds clamp to 1.
    Ephemeral { cap: usize, queue_capacity: usize },
}

/// Cache scope for [`decide_bulk`]: `None` skips lookup/populate.
pub struct BulkCache<'a> {
    /// Bounded decision cache for hits and eligible inserts.
    pub cache: &'a DecisionCache,
    /// Canary fingerprint scoping the key (`None` = unscoped).
    pub fingerprint: Option<String>,
}

impl<'a> BulkCache<'a> {
    /// Borrow a cache with an optional fingerprint scope.
    #[must_use]
    pub fn new(cache: &'a DecisionCache, fingerprint: Option<String>) -> Self {
        Self { cache, fingerprint }
    }
}

/// Shared validated request builder: one home for spec→request rendering
/// (validation, label/description pairing, prompt render, model/timeout).
/// Every entry point — raw, spec, sync, bulk — funnels through here, so
/// ballot identity and model attribution cannot drift between paths.
pub(crate) fn build_request_from_spec(
    client_model: &str,
    spec: &QuestionSpec,
    state: &str,
    question: &str,
) -> Result<DecideRequest, DecisionError> {
    spec.validate()
        .map_err(|e| DecisionError::Rejected(e.to_string()))?;
    // Labels pair with descriptions by index. A requested rotation must
    // change actual backend option order for its documented benefit
    // (position-bias mitigation): for Choice the options vector rotates
    // in the same permutation as the prompt text, so chat and native
    // transports both observe the rotated ballot. Score keeps declared
    // order — the ordinal moment runs over distribution order, so a
    // shuffled wire would move the mean — and Noul answers fixed Yes/No.
    // The prompt rotation is prompt-text only; this is the option-order
    // half for transports that rank structured options.
    let labels = spec.options();
    let descriptions = spec.descriptions();
    debug_assert!(
        descriptions.is_empty() || descriptions.len() == labels.len(),
        "validated specs pair every option with a description"
    );
    let kind = spec
        .kind_enum()
        .map_err(|e| DecisionError::Rejected(e.to_string()))?;
    let (labels, descriptions) = match kind {
        crate::decision::DecisionKind::Choice => {
            let salt = common_core::hash::fnv1a64(question.as_bytes());
            let rotated_labels =
                crate::decision::rotated_options(&labels, &spec.rotation, spec.seed, salt);
            let rotated_descriptions = if descriptions.is_empty() {
                Vec::new()
            } else {
                crate::decision::rotated_options(&descriptions, &spec.rotation, spec.seed, salt)
            };
            (rotated_labels, rotated_descriptions)
        }
        _ => (labels, descriptions),
    };
    let options: Vec<DecisionOption> = labels
        .into_iter()
        .enumerate()
        .map(|(i, label)| DecisionOption {
            description: descriptions.get(i).cloned().unwrap_or_default(),
            label,
        })
        .collect();
    let prompt = Question {
        spec,
        state,
        question,
    }
    .render();
    // Native instructions: the rendered template plus the question,
    // without the state (the state rides separately on the wire). Legacy
    // raw callers leave this empty and send `question`/`prompt` directly.
    let instructions = match (
        spec.prompt_template.trim().is_empty(),
        question.trim().is_empty(),
    ) {
        (true, true) => String::new(),
        (true, false) => question.to_string(),
        (false, true) => spec.prompt_template.clone(),
        (false, false) => format!("{}\n\n{question}", spec.prompt_template),
    };
    Ok(DecideRequest {
        instructions,
        redacted_policy: None,
        prompt,
        state: state.to_string(),
        question: question.to_string(),
        question_id: spec.id.clone(),
        options,
        kind,
        version: spec.version,
        timeout: std::time::Duration::from_millis(spec.timeout_ms),
        model: client_model.to_string(),
    })
}

/// Validated render shared by both entry points: invalid specs become
/// loud per-index `Rejected`, never a send; the `order` vector preserves
/// input positions across the concurrent fan-out.
struct Rendered {
    outcomes: Vec<Option<Result<Decision, DecisionError>>>,
    order: Vec<usize>,
    requests: Vec<DecideRequest>,
}

fn render_requests(client: &LlmClient, questions: &[Question<'_>]) -> Rendered {
    let mut outcomes: Vec<Option<Result<Decision, DecisionError>>> = Vec::new();
    outcomes.resize_with(questions.len(), || None);
    let mut order: Vec<usize> = Vec::new();
    let mut requests: Vec<DecideRequest> = Vec::new();
    for (index, q) in questions.iter().enumerate() {
        match build_request_from_spec(client.decider.model(), q.spec, q.state, q.question) {
            Ok(request) => {
                if let Err(error) = client
                    .decider
                    .decision_transport
                    .validate_ballot_stability(&request)
                {
                    outcomes[index] = Some(Err(error));
                } else {
                    order.push(index);
                    requests.push(request);
                }
            }
            Err(error) => {
                outcomes[index] = Some(Err(error));
            }
        }
    }
    Rendered {
        outcomes,
        order,
        requests,
    }
}

/// Collect pre-filled outcomes into the dense per-index result vector.
// `render_requests` sizes `outcomes` to the input length, so `None`
// here is a caller bug: fail closed per index, never panic.
/// Collect pre-filled outcomes into the dense per-index result vector.
/// `render_requests` sizes `outcomes` to the input length, so `None`
/// here is a caller bug: fail closed per index, never panic.
fn finalize(
    outcomes: Vec<Option<Result<Decision, DecisionError>>>,
) -> Vec<Result<Decision, DecisionError>> {
    outcomes
        .into_iter()
        .map(|slot| {
            debug_assert!(slot.is_some(), "every index filled");
            slot.unwrap_or_else(|| Err(DecisionError::Unavailable("missing decision slot".into())))
        })
        .collect()
}

/// Backend fan-out shared by both entry points: the multi-question path
/// zipped back into input positions.
async fn fan_out_backend(
    client: &LlmClient,
    mut outcomes: Vec<Option<Result<Decision, DecisionError>>>,
    order: Vec<usize>,
    requests: Vec<DecideRequest>,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    for (slot, result) in order
        .into_iter()
        .zip(client.decide_batch_requests(requests, abort).await)
    {
        outcomes[slot] = Some(result);
    }
    finalize(outcomes)
}

/// Pool fan-out: rendered requests become owned jobs, one round runs
/// them concurrently, results land back in input order. Admission
/// selects fail-fast vs wait; mapping is otherwise identical.
async fn fan_out_pool(
    pool: &ResultPool<OwnedJob, Decision, DecisionError>,
    mut outcomes: Vec<Option<Result<Decision, DecisionError>>>,
    order: Vec<usize>,
    requests: Vec<DecideRequest>,
    admission: BulkAdmission,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    let mut slots = order.into_iter();
    let results = match admission {
        BulkAdmission::FailFast => submit_owned(pool, requests, abort).await,
        BulkAdmission::Wait => submit_owned_wait(pool, requests, abort).await,
    };
    for result in results {
        let Some(slot) = slots.next() else {
            debug_assert!(false, "slots match results");
            break;
        };
        outcomes[slot] = Some(result);
    }
    finalize(outcomes)
}

/// Canonical question fan-out: render once, then backend or pool.
/// Single home for the `decide_all*` matrix (scope/admission/cache axes).
pub async fn decide_bulk(
    client: &LlmClient,
    questions: &[Question<'_>],
    pool: BulkPool<'_>,
    admission: BulkAdmission,
    cache: Option<BulkCache<'_>>,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    match cache {
        Some(scope) => {
            decide_bulk_cached_inner(client, questions, scope, pool, admission, abort).await
        }
        None => decide_bulk_uncached_inner(client, questions, pool, admission, abort).await,
    }
}

/// Canonical pre-rendered fan-out over a borrowed pool.
/// Handler already captures its client, so no backend/identity branch.
pub async fn decide_bulk_requests(
    pool: &DecidePool,
    requests: Vec<DecideRequest>,
    admission: BulkAdmission,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    match admission {
        BulkAdmission::FailFast => submit_owned(&pool.pool, requests, abort).await,
        BulkAdmission::Wait => submit_owned_wait(&pool.pool, requests, abort).await,
    }
}

async fn decide_bulk_uncached_inner(
    client: &LlmClient,
    questions: &[Question<'_>],
    pool: BulkPool<'_>,
    admission: BulkAdmission,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    let rendered = render_requests(client, questions);
    if rendered.requests.is_empty() {
        return finalize(rendered.outcomes);
    }
    if client.decider.decide_backend.is_some() {
        // The backend owns batching, so the pool never sends — but a
        // borrowed pool bound to a different client still fails closed
        // instead of silently ignoring the mismatch.
        if let BulkPool::Borrowed(pool) = pool
            && !pool.matches_client(client)
        {
            return reject_pool_mismatch(rendered.outcomes, rendered.order);
        }
        return fan_out_backend(
            client,
            rendered.outcomes,
            rendered.order,
            rendered.requests,
            abort,
        )
        .await;
    }
    match pool {
        BulkPool::Borrowed(pool) => {
            if !pool.matches_client(client) {
                return reject_pool_mismatch(rendered.outcomes, rendered.order);
            }
            fan_out_pool(
                &pool.pool,
                rendered.outcomes,
                rendered.order,
                rendered.requests,
                admission,
                abort,
            )
            .await
        }
        BulkPool::Ephemeral {
            cap,
            queue_capacity,
        } => {
            let owned = DecidePool::new(
                fluent_concurrency::tokio_runtime(),
                client,
                cap.max(1),
                queue_capacity.max(1),
            );
            let out = fan_out_pool(
                &owned.pool,
                rendered.outcomes,
                rendered.order,
                rendered.requests,
                admission,
                abort,
            )
            .await;
            owned.shutdown().await;
            out
        }
    }
}

fn reject_pool_mismatch(
    mut outcomes: Vec<Option<Result<Decision, DecisionError>>>,
    order: Vec<usize>,
) -> Vec<Result<Decision, DecisionError>> {
    for slot in order {
        outcomes[slot] = Some(Err(DecisionError::Rejected(
            "decision pool bound to a different client (endpoint/model/backend mismatch)"
                .to_string(),
        )));
    }
    finalize(outcomes)
}

/// Decide every question concurrently over a caller-owned pool,
/// preserving input order in the outputs.
///
/// Deprecated: the canonical question fan-out is [`decide_bulk`]; this
/// shim exists for external callers only.
///
/// ```rust
/// # #[allow(deprecated)]
/// use std::sync::Arc;
/// use fluent_llm::client::{block_on, LlmClient};
/// use fluent_llm::decision::{
///     decide_all_with_pool, DecidePool, Decision, Question, QuestionSpec, ScriptedDecideBackend,
/// };
///
/// let backend = Arc::new(ScriptedDecideBackend::canned(
///     Decision::from_distribution(
///         "B",
///         vec![("B".to_string(), 0.9), ("A".to_string(), 0.1)],
///         "stub".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ));
/// let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
/// client.decider.decide_backend = Some(backend);
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("choice".to_string())
/// #     .prompt_template("Pick.".to_string()).options_csv("A,B".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// let out = block_on(async {
///     let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 2, 4);
///     let questions = [Question { spec: &spec, state: "st", question: "qq?" }];
///     let out = decide_all_with_pool(&client, &pool, &questions, None).await;
///     assert_eq!(out.len(), 1);
///     pool.shutdown().await;
/// });
/// ```
#[deprecated(
    note = "use `decide_bulk(client, questions, BulkPool::Borrowed(pool), BulkAdmission::FailFast, None, abort)`"
)]
pub async fn decide_all_with_pool(
    client: &LlmClient,
    pool: &DecidePool,
    questions: &[Question<'_>],
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    decide_bulk(
        client,
        questions,
        BulkPool::Borrowed(pool),
        BulkAdmission::FailFast,
        None,
        abort,
    )
    .await
}

/// Bounded bulk over a caller-owned pool: waits for queue space instead
/// of failing fast.
///
/// Deprecated: see [`decide_all_with_pool`].
#[deprecated(note = "use `decide_bulk` with `BulkAdmission::Wait`")]
pub async fn decide_all_with_pool_bounded(
    client: &LlmClient,
    pool: &DecidePool,
    questions: &[Question<'_>],
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    decide_bulk(
        client,
        questions,
        BulkPool::Borrowed(pool),
        BulkAdmission::Wait,
        None,
        abort,
    )
    .await
}

/// Decide every question concurrently, preserving input order in the outputs.
///
/// With a configured backend the batch goes through its multi-question
/// path; otherwise each question fans out over the pool. Either way an
/// invalid spec is a loud per-index `Rejected`, never a send.
///
/// Hot loops should build one `DecidePool` and use [`decide_bulk`]
/// with [`BulkPool::Borrowed`] instead: without a backend this entry
/// builds and shuts down a pool per call, kept for byte-identical
/// single calls.
///
/// ```rust
/// use std::sync::Arc;
/// use fluent_llm::client::{block_on, LlmClient};
/// use fluent_llm::decision::{decide_all, Decision, Question, QuestionSpec, ScriptedDecideBackend};
///
/// let backend = Arc::new(ScriptedDecideBackend::canned(
///     Decision::from_distribution(
///         "B",
///         vec![("B".to_string(), 0.9), ("A".to_string(), 0.1)],
///         "stub".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ));
/// let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
/// client.decider.decide_backend = Some(backend);
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("choice".to_string())
/// #     .prompt_template("Pick.".to_string()).options_csv("A,B".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// let questions = [Question { spec: &spec, state: "st", question: "qq?" }];
/// let out = block_on(decide_all(&client, &questions, 2, 4, None));
/// assert_eq!(out.len(), 1);
/// ```
pub async fn decide_all(
    client: &LlmClient,
    questions: &[Question<'_>],
    cap: usize,
    queue_capacity: usize,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    decide_bulk(
        client,
        questions,
        BulkPool::Ephemeral {
            cap,
            queue_capacity,
        },
        BulkAdmission::FailFast,
        None,
        abort,
    )
    .await
}

/// Default-cap `decide_all`: `cap = len`, `queue = 2*len`.
///
/// Deprecated: see [`decide_all_with_pool`].
#[deprecated(note = "use `decide_all` or `decide_bulk` with default bounds")]
pub async fn decide_all_default(
    client: &LlmClient,
    questions: &[Question<'_>],
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    let cap = questions.len().max(1);
    decide_all(client, questions, cap, cap.saturating_mul(2), abort).await
}

/// Cache-aware `decide_all`: same fan-out, but valid questions consult
/// `cache` first via `CacheKeyInput` (spec id/version plus pack hash,
/// state, question, model, endpoint, fingerprint). Hits return
/// `cached=true` without a pool slot; misses fan out exactly like
/// `decide_all` and only non-degraded successes populate. Additive:
/// existing `decide_all` callers behave byte-identically until they
/// opt into this entry.
/// Cache-aware `decide_all` over a caller-owned pool: hits return
/// `cached=true` without a pool slot; misses fan out through `pool` and
/// only non-degraded successes populate. The pool outlives the call —
/// build one, share it across calls, shut it down when done.
///
/// Deprecated: the canonical cache-aware fan-out is [`decide_bulk`]
/// with `Some(BulkCache)`; this shim exists for external callers only.
#[deprecated(note = "use `decide_bulk` with `Some(BulkCache)`")]
pub async fn decide_all_cached_with_pool(
    client: &LlmClient,
    pool: &DecidePool,
    questions: &[Question<'_>],
    cache: &DecisionCache,
    fingerprint: Option<String>,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    decide_bulk(
        client,
        questions,
        BulkPool::Borrowed(pool),
        BulkAdmission::FailFast,
        Some(BulkCache::new(cache, fingerprint)),
        abort,
    )
    .await
}

/// Deprecated: see [`decide_all_cached_with_pool`].
#[deprecated(note = "use `decide_bulk` with `Some(BulkCache)`")]
pub async fn decide_all_cached(
    client: &LlmClient,
    questions: &[Question<'_>],
    cache: &DecisionCache,
    fingerprint: Option<String>,
    cap: usize,
    queue_capacity: usize,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    decide_bulk(
        client,
        questions,
        BulkPool::Ephemeral {
            cap,
            queue_capacity,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(cache, fingerprint)),
        abort,
    )
    .await
}

/// Miss fan-out: one round over the raw pool, results align with the
/// miss shortlist in order. Admission selects fail-fast vs wait.
async fn submit_misses(
    pool: &ResultPool<OwnedJob, Decision, DecisionError>,
    miss_requests: Vec<DecideRequest>,
    admission: BulkAdmission,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    match admission {
        BulkAdmission::FailFast => submit_owned(pool, miss_requests, abort).await,
        BulkAdmission::Wait => submit_owned_wait(pool, miss_requests, abort).await,
    }
}

async fn decide_bulk_cached_inner(
    client: &LlmClient,
    questions: &[Question<'_>],
    scope: BulkCache<'_>,
    pool: BulkPool<'_>,
    admission: BulkAdmission,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    decide_all_cached_impl(
        client,
        questions,
        scope.cache,
        scope.fingerprint,
        pool,
        admission,
        abort,
    )
    .await
}

async fn decide_all_cached_impl(
    client: &LlmClient,
    questions: &[Question<'_>],
    cache: &DecisionCache,
    fingerprint: Option<String>,
    pool: BulkPool<'_>,
    admission: BulkAdmission,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<Decision, DecisionError>> {
    let rendered = render_requests(client, questions);
    if rendered.requests.is_empty() {
        return finalize(rendered.outcomes);
    }
    // Backend-scoped endpoint: distinct backends never collide in a shared
    // cache even when they front the same chat base URL.
    let endpoint = client
        .decider
        .decide_backend
        .as_ref()
        .and_then(|backend| backend.cache_identity())
        .unwrap_or(client.decider.api_base())
        .to_string();
    let mut outcomes = rendered.outcomes;
    let mut miss_order: Vec<usize> = Vec::new();
    let mut miss_requests: Vec<DecideRequest> = Vec::new();
    // `None` = `cacheable=false` bypass (origin only, never stored);
    // `Some(key)` = cacheable miss to populate on eligible success.
    let mut miss_keys: Vec<(usize, Option<String>)> = Vec::new();
    for (pos, slot) in rendered.order.into_iter().enumerate() {
        let q = &questions[slot];
        // `cacheable=false` opts out of reads and writes: serve from
        // origin every time, never probe and never populate.
        if !q.spec.cacheable {
            miss_order.push(slot);
            miss_requests.push(rendered.requests[pos].clone());
            miss_keys.push((slot, None));
            continue;
        }
        // Key the wire evidence, not the pre-redaction request: a shared
        // cache across differently configured clients must never cross-hit.
        // The scrubbed wire doubles as the miss payload, so the send path
        // (which skips re-scrubbing for this policy) applies a
        // non-idempotent hook exactly once per miss.
        let mut wire = rendered.requests[pos].clone();
        client.decider.decision_transport.redact_request(&mut wire);
        let key = CacheKeyInput {
            state: wire.state.clone(),
            question: wire.question.clone(),
            prompt: wire.prompt.clone(),
            instructions: wire.instructions.clone(),
            question_id: q.spec.id.clone(),
            version: q.spec.version,
            model: client.decider.model().to_string(),
            endpoint: endpoint.clone(),
            extras: client
                .decider
                .config()
                .extra_body_params
                .clone()
                .unwrap_or(serde_json::Value::Null),
            think: client.decider.config().think,
            redaction_policy: client.decider.decision_transport.policy_id(),
            fingerprint: fingerprint.clone(),
            descriptions: if wire.options.iter().all(|o| o.description.is_empty()) {
                Vec::new()
            } else {
                wire.options.iter().map(|o| o.description.clone()).collect()
            },
            kind: wire.kind,
            options: wire.options.iter().map(|o| o.label.clone()).collect(),
        }
        .key();
        if let Some(hit) = cache.get(&key) {
            outcomes[slot] = Some(Ok(hit));
        } else {
            miss_order.push(slot);
            miss_requests.push(wire);
            miss_keys.push((slot, Some(key)));
        }
    }
    if miss_requests.is_empty() {
        return finalize(outcomes);
    }
    // Deduplicate identical cacheable miss keys within one batch: one
    // backend/pool call fans back out to every matching slot. Bypass
    // (`None` key) misses always run their own call.
    let mut unique_positions: Vec<usize> = Vec::with_capacity(miss_requests.len());
    let mut seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut unique_requests: Vec<DecideRequest> = Vec::new();
    for (position, (_, key)) in miss_keys.iter().enumerate() {
        if let Some(key) = key
            && let Some(&first) = seen.get(key.as_str())
        {
            unique_positions.push(first);
            continue;
        }
        if let Some(key) = key {
            seen.insert(key.as_str(), unique_requests.len());
        }
        unique_positions.push(unique_requests.len());
        unique_requests.push(miss_requests[position].clone());
    }
    let unique_results: Vec<Result<Decision, DecisionError>> = if matches!(
        pool,
        BulkPool::Borrowed(borrowed) if !borrowed.matches_client(client)
    ) {
        // A borrowed pool bound to a different client fails closed before
        // any send — even when the backend owns batching and the pool
        // would never send (mirrors `decide_bulk_uncached_inner`).
        unique_requests
            .into_iter()
            .map(|_| {
                Err(DecisionError::Rejected(
                    "decision pool bound to a different client (endpoint/model/backend mismatch)"
                        .to_string(),
                ))
            })
            .collect()
    } else if client.decider.decide_backend.is_some() {
        client.decide_batch_requests(unique_requests, abort).await
    } else {
        match pool {
            BulkPool::Borrowed(pool) => {
                if pool.matches_client(client) {
                    submit_misses(&pool.pool, unique_requests, admission, abort).await
                } else {
                    unique_requests
                            .into_iter()
                            .map(|_| {
                                Err(DecisionError::Rejected(
                                    "decision pool bound to a different client (endpoint/model/backend mismatch)"
                                        .to_string(),
                                ))
                            })
                            .collect()
                }
            }
            BulkPool::Ephemeral {
                cap,
                queue_capacity,
            } => {
                let owned = DecidePool::new(
                    fluent_concurrency::tokio_runtime(),
                    client,
                    cap.max(1),
                    queue_capacity.max(1),
                );
                let mapped = submit_misses(&owned.pool, unique_requests, admission, abort).await;
                owned.shutdown().await;
                mapped
            }
        }
    };
    // Scatter unique results back to every matching miss slot; unfilled
    // slots fail closed.
    for (position, (slot, key)) in miss_keys.into_iter().enumerate() {
        let result = unique_results
            .get(unique_positions[position])
            .cloned()
            .unwrap_or_else(|| {
                Err(DecisionError::Unavailable(
                    "bulk submit canceled".to_string(),
                ))
            });
        match result {
            Ok(decision) => {
                let mut stored = decision.clone();
                stored.cached = false;
                // `cacheable=false` bypasses (key `None`) never populate;
                // cacheable misses populate only eligible (non-degraded)
                // successes — `insert` refuses degraded regardless.
                if let Some(key) = key
                    && !decision.degraded
                {
                    cache.insert(key, decision.clone());
                }
                outcomes[slot] = Some(Ok(stored));
            }
            Err(error) => {
                outcomes[slot] = Some(Err(error));
            }
        }
    }
    // Any unfilled order slot (pool-cancel short return) fails closed.
    for index in miss_order {
        if outcomes[index].is_none() {
            outcomes[index] = Some(Err(DecisionError::Unavailable(
                "bulk submit canceled".to_string(),
            )));
        }
    }
    finalize(outcomes)
}

/// Merge per-rotation decisions by summing label masses and renormalizing.
/// The label is the merged argmax; latency sums (total spend); the
/// aggregate is degraded when any input is (mixed evidence is never
/// presented as a clean majority). `None` on empty input.
///
/// ```rust
/// use fluent_llm::decision::{aggregate_rotations, Decision};
///
/// let mk = |top: f64| {
///     Decision::from_distribution(
///         "A",
///         vec![("A".to_string(), top), ("B".to_string(), 1.0 - top)],
///         "m".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned")
/// };
/// let merged = aggregate_rotations(&[mk(0.7), mk(0.8)]).expect("merge");
/// assert_eq!(merged.label, "A");
/// ```
#[must_use]
pub fn aggregate_rotations(decisions: &[Decision]) -> Option<Decision> {
    if decisions.is_empty() {
        return None;
    }
    let mut labels: Vec<String> = Vec::new();
    for decision in decisions {
        for (label, _) in &decision.distribution {
            if !labels.contains(label) {
                labels.push(label.clone());
            }
        }
    }
    let mut masses = vec![0.0f64; labels.len()];
    for decision in decisions {
        let total: f64 = decision.distribution.iter().map(|(_, p)| p).sum();
        if total > 0.0 {
            for (label, mass) in &decision.distribution {
                if let Some(i) = labels.iter().position(|l| l == label) {
                    masses[i] += mass / total;
                }
            }
        }
    }
    let total: f64 = masses.iter().sum();
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    let distribution: Vec<(String, f64)> = labels
        .into_iter()
        .zip(masses.iter())
        .map(|(label, mass)| (label, mass / total))
        .collect();
    let mut order: Vec<usize> = (0..distribution.len()).collect();
    order.sort_by(|a, b| distribution[*b].1.total_cmp(&distribution[*a].1));
    let first = &decisions[0];
    let mut merged = Decision::from_distribution(
        &distribution[order[0]].0.clone(),
        distribution,
        first.model.clone(),
        first.question_version,
        decisions.iter().map(|d| d.latency_ms).sum(),
        false,
    )
    .ok()?;
    merged.degraded = decisions.iter().any(|d| d.degraded);
    Some(merged)
}

/// True when a non-empty rotation set names one label throughout.
///
/// ```rust
/// use fluent_llm::decision::{rotation_agreement, Decision};
///
/// let mk = |label: &str| {
///     Decision::from_distribution(
///         label,
///         vec![(label.to_string(), 0.9), ("other".to_string(), 0.1)],
///         "m".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned")
/// };
/// assert!(rotation_agreement(&[mk("A"), mk("A")]));
/// assert!(!rotation_agreement(&[mk("A"), mk("B")]));
/// ```
#[must_use]
pub fn rotation_agreement(decisions: &[Decision]) -> bool {
    match decisions.first() {
        None => false,
        Some(first) => decisions.iter().all(|d| d.label == first.label),
    }
}
/// Shuffle-and-aggregate mitigation: `rotations` renderings of one question
/// with seeds `base_seed..`, decided through the batch path and merged by
/// `aggregate_rotations`. Cost is `rotations`× model calls and tokens —
/// spend it where position bias was measured, not by default. Any rotation
/// error fails the whole aggregate loudly; a zero count is rejected.
///
/// ```rust
/// use std::sync::Arc;
/// use fluent_llm::client::{block_on, LlmClient};
/// use fluent_llm::decision::{decide_aggregated, Decision, QuestionSpec, ScriptedDecideBackend};
///
/// let backend = Arc::new(ScriptedDecideBackend::canned(
///     Decision::from_distribution(
///         "B",
///         vec![("B".to_string(), 0.8), ("A".to_string(), 0.2)],
///         "stub".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ));
/// let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
/// client.decider.decide_backend = Some(backend);
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("choice".to_string())
/// #     .prompt_template("Pick.".to_string()).options_csv("A,B".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// let merged = block_on(decide_aggregated(&client, &spec, "st", "qq?", 2, 7, None))
///     .expect("aggregate");
/// assert_eq!(merged.label, "B");
/// ```
pub async fn decide_aggregated(
    client: &LlmClient,
    spec: &QuestionSpec,
    state: &str,
    question: &str,
    rotations: usize,
    base_seed: u64,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Result<Decision, DecisionError> {
    spec.validate()
        .map_err(|e| DecisionError::Rejected(e.to_string()))?;
    if rotations == 0 {
        return Err(DecisionError::Rejected(
            "rotations must be >= 1".to_string(),
        ));
    }
    let specs: Vec<QuestionSpec> = (0..rotations)
        .map(|i| {
            let mut owned = spec.clone();
            owned.seed = base_seed.wrapping_add(i as u64);
            // Rotations only de-bias position when each rendering actually
            // permutes the ballot: an explicit caller rotation is honored,
            // while `"none"` shuffles so the aggregate is not N copies of
            // one rendering.
            if owned.rotation == "none" && rotations > 1 {
                owned.rotation = "shuffle".to_string();
            }
            owned
        })
        .collect();
    let questions: Vec<Question<'_>> = specs
        .iter()
        .map(|owned| Question {
            spec: owned,
            state,
            question,
        })
        .collect();
    let outcomes = decide_all(
        client,
        &questions,
        rotations.max(1),
        rotations.max(1).saturating_mul(2),
        abort,
    )
    .await;
    let mut merged: Vec<Decision> = Vec::with_capacity(outcomes.len());
    for outcome in outcomes {
        merged.push(outcome?);
    }
    aggregate_rotations(&merged)
        .ok_or_else(|| DecisionError::Decode("rotation aggregate found no mass".to_string()))
}
/// Number of labels advancing to the next tournament round: model
/// winners plus unopposed byes.
fn chunks_total(winners: usize, byes: &[Option<(String, String)>]) -> usize {
    winners + byes.iter().filter(|slot| slot.is_some()).count()
}

/// Hierarchical routing for option sets beyond the single-token cap:
/// chunks of at most `MAX_DECISION_OPTIONS` decide in one batch round, each
/// chunk's top label advances, and the winners meet in a final round.
/// Best-effort ordering (a weak chunk winner can eliminate a strong
/// runner-up); calibrate per chunk where it matters. Any round error fails
/// the tournament loudly.
///
/// ```rust
/// use std::sync::Arc;
/// use fluent_llm::client::{block_on, LlmClient};
/// use fluent_llm::decision::{route_hierarchical, Decision, QuestionSpec, ScriptedDecideBackend};
///
/// let backend = Arc::new(ScriptedDecideBackend::canned(
///     Decision::from_distribution(
///         "B",
///         vec![("B".to_string(), 0.9), ("A".to_string(), 0.1)],
///         "stub".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ));
/// let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
/// client.decider.decide_backend = Some(backend);
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("choice".to_string())
/// #     .prompt_template("Pick.".to_string()).options_csv("A,B".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// let winner = block_on(route_hierarchical(&client, &spec, "st", "qq?", None))
///     .expect("tournament");
/// assert_eq!(winner.label, "B");
/// ```
pub async fn route_hierarchical(
    client: &LlmClient,
    spec: &QuestionSpec,
    state: &str,
    question: &str,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Result<Decision, DecisionError> {
    use crate::decision::{MAX_DECISION_OPTIONS, QuestionError};
    // Hierarchical routing is a Choice tournament: any other kind is a
    // caller error, never a silent reinterpretation.
    if spec
        .kind_enum()
        .is_ok_and(|kind| kind != crate::decision::DecisionKind::Choice)
    {
        return Err(DecisionError::Rejected(
            "route_hierarchical needs a Choice spec".to_string(),
        ));
    }
    // Too few options fail closed; over-cap is the expected tournament
    // route, not an error — the chunk loop below validates each chunk.
    match crate::decision::validate_ballot(spec.options().len()) {
        Err(QuestionError::OverCap(_)) | Ok(()) => {}
        Err(error) => return Err(DecisionError::Rejected(error.to_string())),
    }
    // The ballot must name distinct options: duplicates would collapse
    // chunk winners and double-count one label in the final round.
    {
        let options = spec.options();
        let mut seen = std::collections::HashSet::new();
        for option in &options {
            if !seen.insert(option) {
                return Err(DecisionError::Rejected(format!(
                    "route_hierarchical needs distinct options, got {option:?} twice"
                )));
            }
        }
    }
    // Descriptions shape fails loudly up front so chunking never realigns
    // a mismatched column or swallows a blank entry into a passing chunk.
    let top_descs: Vec<String> = if spec.descriptions_csv.trim().is_empty() {
        Vec::new()
    } else {
        let raw = spec.descriptions_raw();
        if raw.len() != spec.options().len() {
            return Err(DecisionError::Rejected(
                crate::decision::QuestionError::DescriptionsMismatch {
                    expected: spec.options().len(),
                    found: raw.len(),
                }
                .to_string(),
            ));
        }
        if raw.iter().any(String::is_empty) {
            return Err(DecisionError::Rejected(
                crate::decision::QuestionError::EmptyDescription.to_string(),
            ));
        }
        raw
    };
    let mut round: Vec<String> = spec.options();
    let mut round_descs: Vec<String> = top_descs;
    loop {
        let chunks: Vec<Vec<String>> = round
            .chunks(MAX_DECISION_OPTIONS)
            .map(<[String]>::to_vec)
            .collect();
        // Winners carry full option data: each chunk's criteria ride
        // parallel to its options, so later rounds rank described
        // winners rather than bare labels.
        let desc_chunks: Vec<Vec<String>> = if round_descs.is_empty() {
            vec![Vec::new(); chunks.len()]
        } else {
            round_descs
                .chunks(MAX_DECISION_OPTIONS)
                .map(<[String]>::to_vec)
                .collect()
        };
        // A trailing single-option chunk advances unopposed: no model
        // call is spent electing the only candidate.
        let mut byes: Vec<Option<(String, String)>> = vec![None; chunks.len()];
        let mut real: Vec<(usize, QuestionSpec)> = Vec::new();
        for (index, (chunk, descs)) in chunks.into_iter().zip(desc_chunks).enumerate() {
            if chunk.len() == 1 {
                byes[index] = Some((
                    chunk.into_iter().next().unwrap_or_default(),
                    descs.into_iter().next().unwrap_or_default(),
                ));
            } else {
                real.push((index, spec.with_chunk(&chunk, &descs)));
            }
        }
        let subs: Vec<QuestionSpec> = real.iter().map(|(_, sub)| sub.clone()).collect();
        for sub in &subs {
            sub.validate()
                .map_err(|e| DecisionError::Rejected(e.to_string()))?;
        }
        let questions: Vec<Question<'_>> = subs
            .iter()
            .map(|owned| Question {
                spec: owned,
                state,
                question,
            })
            .collect();
        let outcomes = decide_all(
            client,
            &questions,
            subs.len().max(1),
            subs.len().max(1).saturating_mul(2),
            abort.clone(),
        )
        .await;
        let mut winners: Vec<Decision> = Vec::with_capacity(outcomes.len());
        for outcome in outcomes {
            winners.push(outcome?);
        }
        if winners.len() == 1 && byes.iter().all(Option::is_none) {
            // Single chunk: the round decision stands (also the small-set
            // path — one send, no extra round).
            let Some(winner) = winners.into_iter().next() else {
                debug_assert!(false, "single chunk yields one winner");
                return Err(DecisionError::Unavailable("empty tournament round".into()));
            };
            return Ok(winner);
        }
        // Advance winners with their criteria: each winner's description
        // is the one it carried in its chunk, so the final round ranks
        // described options end to end. Unopposed byes advance as-is.
        let mut next_round: Vec<String> = Vec::with_capacity(chunks_total(winners.len(), &byes));
        let mut next_descs: Vec<String> = Vec::with_capacity(next_round.capacity());
        let chunk_options: Vec<Vec<String>> = subs
            .iter()
            .map(super::question::QuestionSpec::options)
            .collect();
        let chunk_descs: Vec<Vec<String>> = subs
            .iter()
            .map(super::question::QuestionSpec::descriptions)
            .collect();
        let mut real_winners: std::collections::VecDeque<Decision> = winners.into_iter().collect();
        let mut real_position = 0usize;
        for bye in byes {
            if let Some((label, description)) = bye {
                next_round.push(label);
                next_descs.push(description);
                continue;
            }
            let Some(winner) = real_winners.pop_front() else {
                debug_assert!(false, "every non-bye chunk yields a winner");
                return Err(DecisionError::Unavailable("empty tournament round".into()));
            };
            let label = winner.label;
            let description = chunk_options
                .get(real_position)
                .and_then(|options| options.iter().position(|o| o == &label))
                .and_then(|pos| {
                    chunk_descs
                        .get(real_position)
                        .and_then(|descs| descs.get(pos).cloned())
                })
                .unwrap_or_default();
            next_round.push(label);
            next_descs.push(description);
            real_position += 1;
        }
        round = next_round;
        round_descs = if next_descs.iter().all(String::is_empty) {
            Vec::new()
        } else {
            next_descs
        };
    }
}

/// One-call Noul filter over statements: per statement, `true` where the
/// answer is `Yes` and the spec's own verdict acts. Built on `decide_all`;
/// anything else (errors included) surfaces per statement.
///
/// ```rust
/// use std::sync::Arc;
/// use fluent_llm::client::{block_on, LlmClient};
/// use fluent_llm::decision::{filter_noul, Decision, QuestionSpec, ScriptedDecideBackend};
///
/// let backend = Arc::new(ScriptedDecideBackend::canned(
///     Decision::from_distribution(
///         "Yes",
///         vec![("Yes".to_string(), 0.97), ("No".to_string(), 0.03)],
///         "stub".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ));
/// let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
/// client.decider.decide_backend = Some(backend);
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("noul".to_string())
/// #     .prompt_template("True?".to_string()).options_csv("Yes,No".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// let kept = block_on(filter_noul(&client, &spec, "st", &["water is wet".to_string()], None));
/// assert_eq!(kept.len(), 1);
/// ```
pub async fn filter_noul(
    client: &LlmClient,
    spec: &QuestionSpec,
    state: &str,
    statements: &[String],
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Vec<Result<bool, DecisionError>> {
    if spec.validate().is_err()
        || spec
            .kind_enum()
            .is_ok_and(|k| k != crate::decision::DecisionKind::Noul)
    {
        return statements
            .iter()
            .map(|_| {
                Err(DecisionError::Rejected(
                    "filter_noul needs a valid Noul spec".to_string(),
                ))
            })
            .collect();
    }
    let thresholds = spec.thresholds();
    let questions: Vec<Question<'_>> = statements
        .iter()
        .map(|statement| Question {
            spec,
            state,
            question: statement,
        })
        .collect();
    decide_all(
        client,
        &questions,
        statements.len().max(1),
        statements.len().max(1).saturating_mul(2),
        abort,
    )
    .await
    .into_iter()
    .map(|outcome| {
        outcome.map(|d| {
            d.label == "Yes" && decide_verdict(&d, &thresholds) == crate::decision::Verdict::Act
        })
    })
    .collect()
}

/// One-call Choice route: the winning label. Built on `decide_all`.
///
/// ```rust
/// use std::sync::Arc;
/// use fluent_llm::client::{block_on, LlmClient};
/// use fluent_llm::decision::{route_choice, Decision, QuestionSpec, ScriptedDecideBackend};
///
/// let backend = Arc::new(ScriptedDecideBackend::canned(
///     Decision::from_distribution(
///         "B",
///         vec![("B".to_string(), 0.9), ("A".to_string(), 0.1)],
///         "stub".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ));
/// let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
/// client.decider.decide_backend = Some(backend);
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("choice".to_string())
/// #     .prompt_template("Pick.".to_string()).options_csv("A,B".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// assert_eq!(block_on(route_choice(&client, &spec, "st", "qq?", None)).expect("route"), "B");
/// ```
pub async fn route_choice(
    client: &LlmClient,
    spec: &QuestionSpec,
    state: &str,
    question: &str,
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Result<String, DecisionError> {
    if spec.validate().is_err()
        || spec
            .kind_enum()
            .is_ok_and(|k| k != crate::decision::DecisionKind::Choice)
    {
        return Err(DecisionError::Rejected(
            "route_choice needs a valid Choice spec".to_string(),
        ));
    }
    let questions = [Question {
        spec,
        state,
        question,
    }];
    decide_all(client, &questions, 1, 2, abort)
        .await
        .into_iter()
        .next()
        .unwrap_or_else(|| Err(DecisionError::Unavailable("empty decide_all".into())))
        .map(|d| d.label)
}

/// One-call Score rank over items: `(index, expected rung)` descending.
/// Degraded moments are uncalibrated and excluded; the first transport
/// error fails the whole rank loudly.
///
/// ```rust
/// use std::sync::Arc;
/// use fluent_llm::client::{block_on, LlmClient};
/// use fluent_llm::decision::{rank_score, Decision, QuestionSpec, ScriptedDecideBackend};
///
/// let backend = Arc::new(ScriptedDecideBackend::canned(
///     Decision::from_distribution(
///         "5",
///         vec![("4".to_string(), 0.1), ("5".to_string(), 0.9)],
///         "stub".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ));
/// let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
/// client.decider.decide_backend = Some(backend);
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("score".to_string())
/// #     .prompt_template("Rate.".to_string()).options_csv("4,5".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// let ranked = block_on(rank_score(&client, &spec, "st", &["item".to_string()], None))
///     .expect("rank");
/// assert_eq!(ranked.len(), 1);
/// ```
pub async fn rank_score(
    client: &LlmClient,
    spec: &QuestionSpec,
    state: &str,
    items: &[String],
    abort: Option<fluent_concurrency::stream::StreamAbort>,
) -> Result<Vec<(usize, f64)>, DecisionError> {
    if spec.validate().is_err()
        || spec
            .kind_enum()
            .is_ok_and(|k| k != crate::decision::DecisionKind::Score)
    {
        return Err(DecisionError::Rejected(
            "rank_score needs a valid Score spec".to_string(),
        ));
    }
    let questions: Vec<Question<'_>> = items
        .iter()
        .map(|item| Question {
            spec,
            state,
            question: item,
        })
        .collect();
    let outcomes = decide_all(
        client,
        &questions,
        items.len().max(1),
        items.len().max(1).saturating_mul(2),
        abort,
    )
    .await;
    let mut ranked: Vec<(usize, f64)> = Vec::new();
    for (index, outcome) in outcomes.into_iter().enumerate() {
        let decision = outcome?;
        if decision.degraded {
            continue;
        }
        if let Some(moment) = crate::decision::score_moment(&decision) {
            ranked.push((index, moment.expected));
        }
    }
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    Ok(ranked)
}
/// Indices whose verdict is `Act` or `Review` at the spec's own thresholds.
/// Invalid thresholds fail closed to empty: no verdict is trustworthy.
///
/// ```rust
/// use fluent_llm::decision::{bulk_filter, Decision, QuestionSpec};
///
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("choice".to_string())
/// #     .prompt_template("Pick.".to_string()).options_csv("A,B".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// let decisions = vec![
///     Decision::from_distribution(
///         "A",
///         vec![("A".to_string(), 0.95), ("B".to_string(), 0.05)],
///         "m".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ];
/// assert_eq!(bulk_filter(&spec, &decisions), vec![0]);
/// ```
#[must_use]
pub fn bulk_filter(spec: &QuestionSpec, decisions: &[Decision]) -> Vec<usize> {
    let Ok(()) = spec.validate() else {
        return Vec::new();
    };
    let thresholds = spec.thresholds();
    decisions
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            !matches!(
                decide_verdict(d, &thresholds),
                crate::decision::Verdict::Escalate
            )
        })
        .map(|(i, _)| i)
        .collect()
}

/// Indices ordered by confidence descending (stable).
///
/// ```rust
/// use fluent_llm::decision::{bulk_rerank, Decision};
///
/// let mk = |top: f64| {
///     Decision::from_distribution(
///         "A",
///         vec![("A".to_string(), top), ("B".to_string(), 1.0 - top)],
///         "m".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned")
/// };
/// assert_eq!(bulk_rerank(&[mk(0.6), mk(0.9)]), vec![1, 0]);
/// ```
#[must_use]
pub fn bulk_rerank(decisions: &[Decision]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..decisions.len()).collect();
    order.sort_by(|a, b| {
        decisions[*b]
            .confidence
            .total_cmp(&decisions[*a].confidence)
    });
    order
}

/// Highest-confidence non-escalated decision with its index, if any.
///
/// ```rust
/// use fluent_llm::decision::{bulk_route, Decision, QuestionSpec};
///
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("choice".to_string())
/// #     .prompt_template("Pick.".to_string()).options_csv("A,B".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// let decisions = vec![
///     Decision::from_distribution(
///         "A",
///         vec![("A".to_string(), 0.95), ("B".to_string(), 0.05)],
///         "m".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"),
/// ];
/// assert!(bulk_route(&spec, &decisions).is_some());
/// ```
/// Invalid thresholds fail closed to `None`.
#[must_use]
pub fn bulk_route(spec: &QuestionSpec, decisions: &[Decision]) -> Option<(usize, Decision)> {
    if spec.validate().is_err() {
        return None;
    }
    let thresholds = spec.thresholds();
    decisions
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            !matches!(
                decide_verdict(d, &thresholds),
                crate::decision::Verdict::Escalate
            )
        })
        .max_by(|(_, a), (_, b)| a.confidence.total_cmp(&b.confidence))
        .map(|(i, d)| (i, d.clone()))
}
