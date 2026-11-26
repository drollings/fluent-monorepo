//! Debounced watch core: per-path stability windows with
//! removal/modification pairing, so a rename (remove + create)
//! settles as one burst instead of a delete that eats the move.
//! Pure timers-in, paths-out: the watcher loop feeds observations,
//! takes settled bursts, and runs them through the one shared sync
//! entry — never a second writer path. Single-writer by
//! construction: the loop awaits each sync before taking the next
//! burst, and cross-process writers serialize on the DB and the
//! atomic state files.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long a path must sit quiet before its burst may run.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(500);

/// Pending observations: modified paths plus removed paths, each
/// with its last-observation time. Last observation wins per path
/// across flavors: a create after a remove cancels the removal.
#[derive(Debug, Default)]
pub struct Debouncer {
    pending: BTreeMap<PathBuf, Instant>,
    removals: BTreeMap<PathBuf, Instant>,
    duration: Duration,
}

impl Debouncer {
    /// New debouncer with an explicit quiet window.
    #[must_use]
    pub fn new(duration: Duration) -> Self {
        Self {
            pending: BTreeMap::new(),
            removals: BTreeMap::new(),
            duration,
        }
    }

    /// New debouncer with the default quiet window.
    #[must_use]
    pub fn default_window() -> Self {
        Self::new(DEFAULT_DEBOUNCE)
    }

    /// Record a create/modify observation at `now`.
    pub fn record_at(&mut self, path: PathBuf, now: Instant) {
        self.removals.remove(&path);
        self.pending.insert(path, now);
    }

    /// Record a removal observation at `now`.
    pub fn record_removal_at(&mut self, path: PathBuf, now: Instant) {
        self.pending.remove(&path);
        self.removals.insert(path, now);
    }

    /// Record a create/modify observation now.
    pub fn record(&mut self, path: PathBuf) {
        self.record_at(path, Instant::now());
    }

    /// Record a removal observation now.
    pub fn record_removal(&mut self, path: PathBuf) {
        self.record_removal_at(path, Instant::now());
    }

    /// Take modified paths stable for the quiet window at `now`.
    /// Removals ride the settled-burst lane only, so a racing
    /// create is never processed without its matching remove.
    pub fn take_ready_at(&mut self, now: Instant) -> Vec<PathBuf> {
        take_stable(&mut self.pending, self.duration, now)
    }

    /// Take modified paths stable right now.
    pub fn take_ready(&mut self) -> Vec<PathBuf> {
        self.take_ready_at(Instant::now())
    }

    /// Drain the whole burst once every entry of both flavors is
    /// stable: `(removed, modified)`. `None` while anything is still
    /// inside its window, or when no removal is pending (pure
    /// modifications take the per-path lane). Waiting for both sides
    /// is what keeps a rename from landing as a lone delete.
    pub fn take_settled_burst_at(&mut self, now: Instant) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
        if self.removals.is_empty() {
            return None;
        }
        let stable = |pending: &BTreeMap<PathBuf, Instant>| {
            pending
                .values()
                .all(|last| now.duration_since(*last) >= self.duration)
        };
        if !stable(&self.pending) || !stable(&self.removals) {
            return None;
        }
        let removed: Vec<PathBuf> = std::mem::take(&mut self.removals).into_keys().collect();
        let modified: Vec<PathBuf> = std::mem::take(&mut self.pending).into_keys().collect();
        Some((removed, modified))
    }

    /// Drain the settled burst right now.
    pub fn take_settled_burst(&mut self) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
        self.take_settled_burst_at(Instant::now())
    }

    /// Pending observation count (both flavors), for tests and logs.
    #[must_use]
    pub fn pending_len(&self) -> usize {
        self.pending.len() + self.removals.len()
    }
}

/// Take entries stable for `duration` at `now`, in path order.
fn take_stable(
    pending: &mut BTreeMap<PathBuf, Instant>,
    duration: Duration,
    now: Instant,
) -> Vec<PathBuf> {
    let ready: Vec<PathBuf> = pending
        .iter()
        .filter(|(_, last)| now.duration_since(**last) >= duration)
        .map(|(path, _)| path.clone())
        .collect();
    for path in &ready {
        pending.remove(path);
    }
    ready
}
