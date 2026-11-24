//! Measurement harness for the `guidance` leaderboard.
//!
//! Pure, hermetic, dependency-light: JSON in, JSON out, no model calls.
//! The `xtask bench` CLI owns subprocess/file I/O; this crate owns the
//! math and the contracts so both are unit-testable without a checkout.

pub mod equivalence;
pub mod golden;
pub mod leaderboard;
pub mod metrics;
pub mod stack_spec;

pub use equivalence::{check_equivalence, EquivalenceReport};
pub use golden::{GoldenQuery, RelevantDoc};
pub use leaderboard::{pareto_frontier, render_leaderboard, LeaderboardEntry};
pub use metrics::{rank_metrics, RankMetrics};
pub use stack_spec::{SeamConfig, StackSpec};
