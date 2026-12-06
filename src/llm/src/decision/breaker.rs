//! Minimal consecutive-failure breaker with cooldown.
//!
//! Only transport failure (`Unavailable`) counts toward the trip: a permanent
//! rejection proves the endpoint is alive, and a decode failure is a
//! task-value outcome, not endpoint health. No new pool, no new retry — the
//! existing `retry_async` schedule stays the single backoff.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::decision::DecisionError;
use common_core::sync::lock;

struct BreakerState {
    consecutive: u32,
    open_until: Option<std::time::Instant>,
    /// A post-cooldown trial is in flight: concurrent sends wait it out
    /// instead of bursting the recovering endpoint.
    half_open: bool,
    trial_generation: u64,
}

/// Short-circuits sends to a dead endpoint without sending.
///
/// ```rust
/// use fluent_llm::decision::DecisionBreaker;
///
/// let breaker = DecisionBreaker::new(2, 60_000).expect("breaker");
/// breaker.record_transport_failure();
/// assert!(!breaker.is_open());
/// breaker.record_transport_failure();
/// assert!(breaker.is_open());
/// ```
pub struct DecisionBreaker {
    threshold: u32,
    cooldown: Duration,
    /// Injectable clock: production reads wall time through the runtime
    /// seam, tests substitute paused virtual time for deterministic
    /// cooldown assertions (no sleeps).
    clock: Arc<dyn fluent_wvr::WvrRuntime>,
    state: Mutex<BreakerState>,
}

impl DecisionBreaker {
    /// Trip after `threshold` consecutive transport failures; stay open for
    /// `cooldown_ms`. `threshold` must be ≥ 1. Reads wall time through the
    /// production runtime; use [`with_runtime`](Self::with_runtime) to
    /// inject a clock.
    pub fn new(threshold: u32, cooldown_ms: u64) -> Result<Self, String> {
        Self::with_runtime(threshold, cooldown_ms, fluent_concurrency::tokio_runtime())
    }

    /// [`new`](Self::new) with an explicit clock: pass a
    /// `TestRuntime` under paused time to assert cooldown expiry by
    /// advancing virtual time instead of sleeping.
    pub fn with_runtime(
        threshold: u32,
        cooldown_ms: u64,
        clock: Arc<dyn fluent_wvr::WvrRuntime>,
    ) -> Result<Self, String> {
        if threshold == 0 {
            return Err("breaker threshold must be >= 1".to_string());
        }
        Ok(Self {
            threshold,
            cooldown: Duration::from_millis(cooldown_ms),
            clock,
            state: Mutex::new(BreakerState {
                consecutive: 0,
                open_until: None,
                half_open: false,
                trial_generation: 0,
            }),
        })
    }

    /// `true` while the breaker is open (a send must be skipped). An
    /// in-flight half-open trial also reads open: one trial at a time.
    #[must_use]
    pub fn is_open(&self) -> bool {
        let state = lock(&self.state);
        if state.half_open {
            return true;
        }
        state
            .open_until
            .is_some_and(|until| self.clock.now() < until)
    }

    /// Gate a send: `Unavailable` when open, without sending. The first
    /// call past the cooldown takes the single half-open trial.
    ///
    /// Prefer [`acquire_trial`](Self::acquire_trial) at call sites that may
    /// panic or cancel mid-send: the guard releases the trial on drop, while
    /// a `check` + manual `record_*` pair wedges half-open on panic.
    ///
    /// ```rust
    /// use fluent_llm::decision::DecisionBreaker;
    ///
    /// let breaker = DecisionBreaker::new(1, 60_000).expect("breaker");
    /// assert!(breaker.check().is_ok());
    /// assert!(!breaker.is_open());
    /// ```
    pub fn check(&self) -> Result<(), DecisionError> {
        self.transition().map(|_| ())
    }

    /// Admit one send as a RAII trial: the guard resolves through exactly
    /// one terminal `record_*`, and a dropped (panicked or canceled) trial
    /// releases without counting a failure, so the next caller gets a
    /// fresh trial instead of wedging forever.
    pub fn acquire_trial(&self) -> Result<TrialGuard<'_>, DecisionError> {
        self.transition().map(|token| TrialGuard {
            breaker: self,
            token,
        })
    }

    fn transition(&self) -> Result<Option<u64>, DecisionError> {
        let mut state = lock(&self.state);
        if state
            .open_until
            .is_some_and(|until| self.clock.now() < until)
        {
            return Err(DecisionError::Unavailable("breaker open".to_string()));
        }
        if state.half_open {
            return Err(DecisionError::Unavailable(
                "half-open trial in flight".to_string(),
            ));
        }
        // Single-trial probation while the count justifies it: the first
        // post-cooldown admission clears the open window, and every
        // admission with a trip-level count stays exclusive until a
        // success resets the count. A canceled trial releases via its
        // guard without touching the count, so the next admission is
        // again exactly one trial — never a burst, never a penalty.
        if state.open_until.is_some() || state.consecutive >= self.threshold {
            state.half_open = true;
            state.open_until = None;
            state.trial_generation = state.trial_generation.wrapping_add(1);
            Ok(Some(state.trial_generation))
        } else {
            Ok(None)
        }
    }

    /// A transport failure counts toward the trip (and resolves a trial).
    pub fn record_transport_failure(&self) {
        let mut state = lock(&self.state);
        state.half_open = false;
        state.consecutive += 1;
        if state.consecutive >= self.threshold {
            state.open_until = Some(self.clock.now() + self.cooldown);
        }
    }

    /// A permanent rejection proves the endpoint answers: reset the count,
    /// never trip (and resolve a trial the same way a success would).
    pub fn record_permanent(&self) {
        let mut state = lock(&self.state);
        state.consecutive = 0;
        state.half_open = false;
    }

    /// A success clears the count and closes the breaker.
    pub fn record_success(&self) {
        let mut state = lock(&self.state);
        state.consecutive = 0;
        state.open_until = None;
        state.half_open = false;
    }

    /// Release one owned half-open trial without recording: an
    /// abandoned (canceled) trial recovers instead of wedging the
    /// breaker, and the untouched count means the next admission is
    /// again exactly one trial. Only the exact generation releases —
    /// a guard that never owned a trial (`None`) never touches a live
    /// one. Terminal paths (`record_*`) already resolve the trial.
    pub fn release_trial_token(&self, generation: u64) {
        let mut state = lock(&self.state);
        if state.half_open && state.trial_generation == generation {
            state.half_open = false;
        }
    }
}

/// Half-open trial ownership: admitted by `acquire_trial`, released on
/// drop unless a terminal `record_*` already resolved it. Exactly one
/// terminal accounting per trial — a dropped (canceled) trial never
/// counts as a transport failure, and a tokenless guard never clears
/// a live trial it did not acquire.
/// Half-open trial ownership: admitted by `acquire_trial`, released on
/// drop unless a terminal `record_*` already resolved it. Exactly one
/// terminal accounting per trial — a dropped (canceled) trial never
/// counts as a transport failure, and a tokenless guard never clears
/// a live trial it did not acquire.
pub struct TrialGuard<'a> {
    breaker: &'a DecisionBreaker,
    token: Option<u64>,
}

impl TrialGuard<'_> {
    /// Resolve the trial as a success: reset the count, close the breaker.
    pub fn record_success(mut self) {
        self.token = None;
        self.breaker.record_success();
    }

    /// Resolve the trial as a transport failure: count toward the trip.
    pub fn record_transport_failure(mut self) {
        self.token = None;
        self.breaker.record_transport_failure();
    }

    /// Resolve the trial as permanent (rejection or decode): reset without tripping.
    pub fn record_permanent(mut self) {
        self.token = None;
        self.breaker.record_permanent();
    }
}

impl Drop for TrialGuard<'_> {
    fn drop(&mut self) {
        if let Some(generation) = self.token.take() {
            self.breaker.release_trial_token(generation);
        }
    }
}
