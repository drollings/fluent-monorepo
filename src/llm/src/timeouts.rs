//! Timeout newtypes: one type per budget layer, values unchanged.
//!
//! Three layers share no value: per-attempt transport (2s), whole-dispatch
//! wall clock (300s), remote-embedding default (60s). New code takes these
//! types at boundaries and converts to [`std::time::Duration`] at the call
//! site; the `MILLIS`/`DURATION` consts keep serde/view defaults identical.

use std::time::Duration;

/// Per-attempt transport budget for one HTTP round-trip (default 2s).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PerAttemptTimeout(pub Duration);

impl PerAttemptTimeout {
    /// Canonical per-attempt budget.
    pub const DURATION: Duration = Duration::from_secs(2);
    /// Same budget in milliseconds for `timeout_ms` views. Tied to
    /// [`Self::DURATION`] by the assertion below: the two homes cannot
    /// drift into disagreeing defaults.
    pub const MILLIS: u64 = 2_000;

    /// Wrap an explicit budget.
    #[must_use]
    pub fn new(duration: Duration) -> Self {
        Self(duration)
    }

    /// The wrapped budget.
    #[must_use]
    pub fn as_duration(self) -> Duration {
        self.0
    }

    /// The wrapped budget in milliseconds.
    #[must_use]
    pub fn as_millis(self) -> u64 {
        u64::try_from(self.0.as_millis()).unwrap_or(u64::MAX)
    }
}

impl Default for PerAttemptTimeout {
    fn default() -> Self {
        Self(Self::DURATION)
    }
}

impl From<PerAttemptTimeout> for Duration {
    fn from(value: PerAttemptTimeout) -> Self {
        value.0
    }
}

impl From<Duration> for PerAttemptTimeout {
    fn from(value: Duration) -> Self {
        Self(value)
    }
}

/// [`PerAttemptTimeout::MILLIS`] names [`PerAttemptTimeout::DURATION`] exactly.
const _: () = assert!(PerAttemptTimeout::MILLIS == PerAttemptTimeout::DURATION.as_millis() as u64);

/// Whole-dispatch wall-clock budget including retries and fallback (300s).#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TotalBudget(pub Duration);

impl TotalBudget {
    /// Canonical whole-dispatch budget.
    pub const DURATION: Duration = Duration::from_secs(300);
    /// Same budget in milliseconds (tied to [`Self::DURATION`] below).
    pub const MILLIS: u64 = 300_000;

    /// Wrap an explicit budget.
    #[must_use]
    pub fn new(duration: Duration) -> Self {
        Self(duration)
    }

    /// The wrapped budget.
    #[must_use]
    pub fn as_duration(self) -> Duration {
        self.0
    }
}

impl Default for TotalBudget {
    fn default() -> Self {
        Self(Self::DURATION)
    }
}

impl From<TotalBudget> for Duration {
    fn from(value: TotalBudget) -> Self {
        value.0
    }
}

impl From<Duration> for TotalBudget {
    fn from(value: Duration) -> Self {
        Self(value)
    }
}

/// [`TotalBudget::MILLIS`] names [`TotalBudget::DURATION`] exactly.
const _: () = assert!(TotalBudget::MILLIS == TotalBudget::DURATION.as_millis() as u64);

/// Remote-embedding default timeout (60s).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RemoteDefault(pub Duration);

impl RemoteDefault {
    /// Canonical remote-embedding budget.
    pub const DURATION: Duration = Duration::from_secs(60);
    /// Same budget in milliseconds for `timeout_ms` views (tied below).
    pub const MILLIS: u64 = 60_000;

    /// Wrap an explicit budget.
    #[must_use]
    pub fn new(duration: Duration) -> Self {
        Self(duration)
    }

    /// The wrapped budget.
    #[must_use]
    pub fn as_duration(self) -> Duration {
        self.0
    }
}

impl Default for RemoteDefault {
    fn default() -> Self {
        Self(Self::DURATION)
    }
}

impl From<RemoteDefault> for Duration {
    fn from(value: RemoteDefault) -> Self {
        value.0
    }
}

impl From<Duration> for RemoteDefault {
    fn from(value: Duration) -> Self {
        Self(value)
    }
}

/// [`RemoteDefault::MILLIS`] names [`RemoteDefault::DURATION`] exactly.
const _: () = assert!(RemoteDefault::MILLIS == RemoteDefault::DURATION.as_millis() as u64);
