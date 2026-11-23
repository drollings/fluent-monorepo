//! Live-AI integration test crate for fluent-llm.
//!
//! Compiled ONLY when the `live-ai` feature is enabled. Tests perform real
//! model calls and are `#[ignore]`d; they run exclusively via
//! `make test-live` / `make llm-test-live`. See `tests/live/README.md` for the
//! env contract and skip-not-fail policy.

#![cfg(feature = "live-ai")]

#[path = "live/smoke_live.rs"]
mod smoke_live;

#[path = "live/p4b_live.rs"]
mod p4b_live;

#[path = "live/embed_live.rs"]
mod embed_live;

#[path = "live/decision_spike.rs"]
mod decision_spike;

#[path = "live/decision_prompts_live.rs"]
mod decision_prompts_live;
