//! Bounded in-process cache (no persistence).
//!
//! `DecisionCache` composes `AsyncLoadCache` (bounded LRU + eviction) with
//! `blake3_hex` composite keys — no bespoke map, no second hash. The sync
//! `get_or_load` seam cannot drive the async network load, so the async
//! `get_or_decide` composes `get`/`insert` around the same eviction engine
//! and inserts only `Ok` decisions admitted by the shared
//! [`CacheAdmission`]: `Unavailable`/`Decode`
//! errors and degraded successes never populate the cache (pinned by the
//! must-not-cache controls).

use std::future::Future;

use fluent_concurrency::cache::AsyncLoadCache;

use crate::cache::{CacheAdmission, CacheIdentity};
use crate::decision::{Decision, DecisionError};

/// One in-flight load is owned by `AsyncLoadCache` (singleflight
/// election, cancel-safe retire); this module owns only the key framing
/// (`CacheKeyInput`) and the admission policy (degraded never stored, via
/// the shared [`CacheAdmission::AdmitNonDegraded`]).
/// Composite cache-key input: every identity axis in one struct so the key
/// can grow without another signature break. `key()` frames each part with
/// its length; presence/count framing distinguishes an absent section from
/// an empty one. `DecisionCache` is in-process only, so a key-format change
/// invalidates entries without migration.
///
/// ```rust
/// use fluent_llm::decision::{CacheKeyInput, DecisionKind};
///
/// let input = CacheKeyInput {
///     state: "s".to_string(),
///     question: "q?".to_string(),
///     prompt: "s q?".to_string(),
///     instructions: "s q?".to_string(),
///     question_id: "id".to_string(),
///     version: 1,
///     model: "m".to_string(),
///     endpoint: "http://a".to_string(),
///     extras: serde_json::json!({}),
///     think: None,
///     redaction_policy: 0,
///     fingerprint: None,
///     descriptions: Vec::new(),
///     kind: DecisionKind::Choice,
///     options: vec!["A".to_string(), "B".to_string()],
/// };
/// assert_eq!(input.key().len(), 64);
/// ```
#[derive(Debug, Clone, bon::Builder)]
pub struct CacheKeyInput {
    pub state: String,
    pub question: String,
    /// Rendered prompt (for cache use: after the transport's redaction).
    /// Binds the template and the exact model-facing text.
    pub prompt: String,
    /// Rendered instructions (for cache use: after the transport's
    /// redaction). Native endpoints discriminate on this, so two requests
    /// differing only here must never share a slot.
    #[builder(default)]
    pub instructions: String,
    pub question_id: String,
    pub version: u64,
    pub model: String,
    pub endpoint: String,
    pub extras: serde_json::Value,
    pub think: Option<bool>,
    /// Text-changing policy identity (`0` = no redaction hook). Two
    /// transports with different hooks never share wire evidence.
    pub redaction_policy: u64,
    /// Canary fingerprint of the weights actually probed (`None` = unscoped).
    pub fingerprint: Option<String>,
    /// Per-option descriptions in effective order (`[]` = labels only).
    pub descriptions: Vec<String>,
    /// Ballot shape: choice/score/noul judgments on the same options
    /// are different effective judgments and never share a slot.
    pub kind: crate::decision::DecisionKind,
    /// Canonical option labels in declared order. Two ballots with the
    /// same id/version but different options never collide.
    pub options: Vec<String>,
}

impl CacheKeyInput {
    /// Hash the framed identity tuple through the shared
    /// [`frame_parts`](crate::cache::frame_parts) vocabulary. Presence,
    /// counts, and a kind tag domain-separate the sections, so a
    /// fingerprint never aliases a description and equal options under
    /// different kinds never share a slot.
    ///
    /// The digest stays `blake3` (not the response cache's `sha256`):
    /// decision keys hash a framed composite identity tuple, response keys
    /// hash one opaque request blob as `model:sha256(request)`. Different
    /// shapes, different hashes, one framing vocabulary.
    #[must_use]
    pub fn key(&self) -> String {
        let extras_json = serde_json::to_string(&self.extras).unwrap_or_default();
        let think_byte = match self.think {
            None => "n",
            Some(true) => "t",
            Some(false) => "f",
        };
        let mut bytes = crate::cache::frame_parts(&[
            self.state.as_bytes(),
            self.question.as_bytes(),
            self.prompt.as_bytes(),
            self.instructions.as_bytes(),
            self.question_id.as_bytes(),
            extras_json.as_bytes(),
            self.endpoint.as_bytes(),
        ]);
        match &self.fingerprint {
            None => bytes.push(0u8),
            Some(fingerprint) => {
                bytes.push(1u8);
                bytes.extend_from_slice(&crate::cache::frame_parts(&[fingerprint.as_bytes()]));
            }
        }
        bytes.extend_from_slice(&self.redaction_policy.to_le_bytes());
        bytes.extend_from_slice(&(self.descriptions.len() as u64).to_le_bytes());
        {
            let slices: Vec<&[u8]> = self.descriptions.iter().map(String::as_bytes).collect();
            bytes.extend_from_slice(&crate::cache::frame_parts(&slices));
        }
        bytes.push(match self.kind {
            crate::decision::DecisionKind::Choice => 0u8,
            crate::decision::DecisionKind::Score => 1u8,
            crate::decision::DecisionKind::Noul => 2u8,
        });
        bytes.extend_from_slice(&(self.options.len() as u64).to_le_bytes());
        {
            let slices: Vec<&[u8]> = self.options.iter().map(String::as_bytes).collect();
            bytes.extend_from_slice(&crate::cache::frame_parts(&slices));
        }
        bytes.extend_from_slice(&self.version.to_le_bytes());
        bytes.extend_from_slice(&(self.model.len() as u64).to_le_bytes());
        bytes.extend_from_slice(self.model.as_bytes());
        bytes.extend_from_slice(think_byte.as_bytes());
        common_core::hash::blake3_hex(&bytes)
    }
}

impl CacheIdentity for CacheKeyInput {
    /// The framed composite identity tuple as its store key.
    fn cache_key(&self) -> String {
        self.key()
    }
}

/// Bounded LRU cache of decisions keyed by [`CacheKeyInput::key`].
///
/// ```rust
/// use fluent_llm::decision::{Decision, DecisionCache, DecisionError};
/// use fluent_llm::client::block_on;
///
/// let cache = DecisionCache::try_new(16).expect("capacity");
/// let decision = block_on(cache.get_or_decide("k".to_string(), async {
///     Ok::<_, DecisionError>(Decision::from_distribution(
///         "A",
///         vec![("A".to_string(), 1.0)],
///         "m".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("canned"))
/// }))
/// .expect("load");
/// assert!(!decision.cached);
/// ```
pub struct DecisionCache {
    inner: AsyncLoadCache<String, Decision, DecisionError>,
}

impl DecisionCache {
    /// Create a cache holding up to `capacity` decisions.
    #[must_use = "a constructed cache must be stored, or entries are lost"]
    pub fn try_new(capacity: usize) -> Result<Self, String> {
        Ok(Self {
            inner: AsyncLoadCache::try_new(capacity)?,
        })
    }

    /// Look up `key`, running `decide` on a miss and caching only success.
    ///
    /// Singleflight election lives in `AsyncLoadCache`; the policy here is
    /// admission only, through the shared [`CacheAdmission`]: degraded
    /// successes are usable once, never stored (caching them would cement
    /// an uncalibrated prior as a result).
    #[must_use = "the returned future does no work until polled"]
    pub async fn get_or_decide<Fut>(
        &self,
        key: String,
        decide: Fut,
    ) -> Result<Decision, DecisionError>
    where
        Fut: Future<Output = Result<Decision, DecisionError>> + Send,
    {
        if let Some(hit) = self.inner.get(&key)
            && CacheAdmission::AdmitNonDegraded.admits(hit.degraded)
        {
            let mut decision = hit;
            decision.cached = true;
            return Ok(decision);
        }
        let (mut outcome, was_hit) = self
            .inner
            .get_or_compute_with_status(key, decide, |d| {
                CacheAdmission::AdmitNonDegraded.admits(d.degraded)
            })
            .await?;
        // Coalesced singleflight waiters share the leader's value: they
        // report a cache hit, while the computing leader reports a miss.
        outcome.cached = was_hit;
        Ok(outcome)
    }

    /// Look up `key` without loading. Hits are marked `cached`.
    ///
    /// ```rust
    /// use fluent_llm::decision::DecisionCache;
    ///
    /// let cache = DecisionCache::try_new(4).expect("capacity");
    /// assert!(cache.get("missing").is_none());
    /// assert_eq!(cache.len(), 0);
    /// assert!(cache.is_empty());
    /// ```
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Decision> {
        self.inner.get(key).map(|mut hit| {
            hit.cached = true;
            hit
        })
    }

    /// Insert `decision` under `key`, replacing any existing entry.
    /// Degraded evidence is refused: an uncalibrated prior is usable
    /// once, never stored — including through this direct path.
    pub fn insert(&self, key: String, decision: Decision) {
        if decision.degraded {
            return;
        }
        self.inner.insert(key, decision);
    }

    /// Number of entries currently held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// `true` when the cache holds no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// The maximum entries before LRU eviction.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }
}
