//! Navigator parity: same bytes, paired model, gated scope.
//! Hermetic: scripted backends only.

use std::sync::Arc;

use fluent_llm::decision::{Decision, DecisionError, ScriptedDecideBackend};

use crate::read::decide::{DocJudge, DocLabel};
use crate::read::navigator::{judge_with_client, paired_client, scope_via_match};

fn strong(label: &str) -> Decision {
    Decision::from_distribution(
        label,
        vec![("strong".to_string(), 0.9), ("considered".to_string(), 0.1)],
        "decision".to_string(),
        1,
        3,
        false,
    )
    .expect("decision")
}

fn backend_of(script: Vec<Result<Decision, DecisionError>>) -> Arc<ScriptedDecideBackend> {
    Arc::new(ScriptedDecideBackend::new(script))
}

#[test]
fn navigator_judge_agrees_with_hand_rolled_judge() {
    let backend = backend_of(vec![Ok(strong("strong")), Ok(strong("strong"))]);
    let judge_ctx = crate::read::engine::JudgeCtx {
        backend: Arc::clone(&backend) as Arc<dyn fluent_llm::decision::DecideBackend>,
        model: "decision".to_string(),
        timeout: std::time::Duration::from_secs(2),
        fingerprint: None,
        endpoint: "http://127.0.0.1".to_string(),
    };
    let judge = DocJudge::new(
        &*judge_ctx.backend,
        "decision".to_string(),
        std::time::Duration::from_secs(2),
    );
    let candidates = vec![("doc/a.md#one".to_string(), "Sync converges.".to_string())];
    let verdicts = judge.judge("how does sync work", &candidates);
    assert_eq!(verdicts.len(), 1);
    assert_eq!(verdicts[0].label, DocLabel::Strong);
    let client = paired_client(&judge_ctx);
    assert_eq!(client.decider.model, "decision");
    let shadowed = fluent_llm::client::block_on(judge_with_client::<DocLabel>(
        &client,
        "how does sync work",
        &candidates,
    ));
    assert_eq!(shadowed.len(), 1);
    assert_eq!(shadowed[0].label, DocLabel::Strong);
    assert_eq!(shadowed[0].id, verdicts[0].id);
}

#[test]
fn scope_via_match_picks_confident_crate() {
    let backend = backend_of(vec![Ok(Decision::from_distribution(
        "alpha",
        vec![("alpha".to_string(), 0.95), ("beta".to_string(), 0.05)],
        "decision".to_string(),
        1,
        0,
        false,
    )
    .expect("decision"))]);
    let judge_ctx = crate::read::engine::JudgeCtx {
        backend: backend as Arc<dyn fluent_llm::decision::DecideBackend>,
        model: "decision".to_string(),
        timeout: std::time::Duration::from_secs(2),
        fingerprint: None,
        endpoint: "http://127.0.0.1".to_string(),
    };
    let client = paired_client(&judge_ctx);
    let got = fluent_llm::client::block_on(scope_via_match(
        &client,
        "where is alpha scope pick",
        &["alpha".to_string()],
        &["alpha".to_string(), "beta".to_string()],
        None,
    ));
    assert_eq!(got.as_deref(), Some("alpha"));
}

#[test]
fn scope_via_match_abstains_below_gate_and_on_degraded() {
    let weak = Decision::from_distribution(
        "alpha",
        vec![("alpha".to_string(), 0.6), ("beta".to_string(), 0.4)],
        "decision".to_string(),
        1,
        0,
        false,
    )
    .expect("decision");
    let backend = backend_of(vec![Ok(weak)]);
    let judge_ctx = crate::read::engine::JudgeCtx {
        backend: backend as Arc<dyn fluent_llm::decision::DecideBackend>,
        model: "decision".to_string(),
        timeout: std::time::Duration::from_secs(2),
        fingerprint: None,
        endpoint: "http://127.0.0.1".to_string(),
    };
    let client = paired_client(&judge_ctx);
    let got = fluent_llm::client::block_on(scope_via_match(
        &client,
        "where is alpha scope weak",
        &["alpha".to_string()],
        &["alpha".to_string(), "beta".to_string()],
        None,
    ));
    assert_eq!(got, None);
    let mut degraded = Decision::from_distribution(
        "alpha",
        vec![("alpha".to_string(), 0.95), ("beta".to_string(), 0.05)],
        "decision".to_string(),
        1,
        0,
        false,
    )
    .expect("decision");
    degraded.degraded = true;
    let backend = backend_of(vec![Ok(degraded)]);
    let judge_ctx = crate::read::engine::JudgeCtx {
        backend: backend as Arc<dyn fluent_llm::decision::DecideBackend>,
        model: "decision".to_string(),
        timeout: std::time::Duration::from_secs(2),
        fingerprint: None,
        endpoint: "http://127.0.0.1".to_string(),
    };
    let client = paired_client(&judge_ctx);
    let got = fluent_llm::client::block_on(scope_via_match(
        &client,
        "where is alpha scope degraded",
        &["alpha".to_string()],
        &["alpha".to_string(), "beta".to_string()],
        None,
    ));
    assert_eq!(got, None);
}

#[test]
fn judge_with_client_cached_serves_second_call_without_send() {
    use crate::read::decide::DocLabel;
    use crate::read::navigator::judge_with_client_cached;
    let backend = backend_of(vec![Ok(strong("strong"))]);
    let judge_ctx = crate::read::engine::JudgeCtx {
        backend: backend as Arc<dyn fluent_llm::decision::DecideBackend>,
        model: "decision".to_string(),
        timeout: std::time::Duration::from_secs(2),
        fingerprint: None,
        endpoint: "http://127.0.0.1".to_string(),
    };
    let client = paired_client(&judge_ctx);
    let cache = fluent_llm::decision::DecisionCache::try_new(16).expect("cache");
    let candidates = vec![("doc/a.md#one".to_string(), "Sync converges.".to_string())];
    let first = fluent_llm::client::block_on(judge_with_client_cached::<DocLabel>(
        &client,
        "how does sync work",
        &candidates,
        &cache,
        None,
    ));
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].label, DocLabel::Strong);
    // Backend script exhausted (single scripted outcome): second call must
    // hit the cache without sending.
    let second = fluent_llm::client::block_on(judge_with_client_cached::<DocLabel>(
        &client,
        "how does sync work",
        &candidates,
        &cache,
        None,
    ));
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].label, DocLabel::Strong);
    assert_eq!(second[0].id, first[0].id);
}

#[test]
fn judge_with_client_cached_never_stores_degraded() {
    use crate::read::decide::DocLabel;
    use crate::read::navigator::judge_with_client_cached;
    let mut degraded = strong("strong");
    degraded.degraded = true;
    let backend = backend_of(vec![Ok(degraded)]);
    let judge_ctx = crate::read::engine::JudgeCtx {
        backend: backend as Arc<dyn fluent_llm::decision::DecideBackend>,
        model: "decision".to_string(),
        timeout: std::time::Duration::from_secs(2),
        fingerprint: None,
        endpoint: "http://127.0.0.1".to_string(),
    };
    let client = paired_client(&judge_ctx);
    let cache = fluent_llm::decision::DecisionCache::try_new(16).expect("cache");
    let candidates = vec![("doc/a.md#one".to_string(), "Sync converges.".to_string())];
    let first = fluent_llm::client::block_on(judge_with_client_cached::<DocLabel>(
        &client,
        "how does sync work",
        &candidates,
        &cache,
        None,
    ));
    assert_eq!(first.len(), 1);
    assert_eq!(cache.len(), 0, "degraded verdicts never populate the cache");
}
