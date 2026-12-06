//! Breaker trial ownership: a panicking half-open trial releases via
//! `TrialGuard::drop` so the next caller gets a fresh trial, and
//! `SyncJudge::shutdown_blocking` dispatches on the ambient runtime.

use fluent_llm::decision::DecisionBreaker;

#[tokio::test(start_paused = true)]
async fn panic_in_half_open_trial_releases_for_next_caller() {
    use fluent_concurrency::runtime::test::TestRuntime;
    let clock = std::sync::Arc::new(TestRuntime::new(tokio::runtime::Handle::current(), 1));
    let breaker = DecisionBreaker::with_runtime(1, 60_000, clock).expect("breaker");
    breaker.record_transport_failure();
    assert!(breaker.is_open());
    tokio::time::advance(std::time::Duration::from_secs(61)).await;
    // Panic while holding the single post-cooldown trial: unwinding runs
    // `TrialGuard::drop`, which must release the trial instead of wedging.
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _trial = breaker.acquire_trial().expect("trial admitted");
        panic!("boom in trial");
    }));
    assert!(outcome.is_err());
    assert!(
        breaker.acquire_trial().is_ok(),
        "dropped trial releases the next admission"
    );
}

#[test]
fn successful_trial_resets_and_closes() {
    let breaker = DecisionBreaker::new(1, 60_000).expect("breaker");
    assert!(breaker.check().is_ok());
    {
        let trial = breaker.acquire_trial().expect("closed admits");
        trial.record_success();
    }
    assert!(!breaker.is_open());
    assert!(breaker.check().is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_judge_shutdown_blocking_completes_on_runtime() {
    use fluent_llm::client::LlmClient;
    use fluent_llm::decision::SyncJudge;
    let judge = SyncJudge::new(LlmClient::new("http://127.0.0.1:9", "stub"), 1, 2);
    judge.shutdown_blocking();
}

/// A cancelled pre-trip send never clears a live half-open trial: the
/// pre-trip guard owns no token, so only the trial owner's cancel
/// releases the lock — and then exactly one new trial admits.
#[test]
fn pretrip_cancel_keeps_half_open_trial_exclusive() {
    let breaker = DecisionBreaker::new(2, 0).expect("breaker");
    // Pre-trip send: admitted while closed (tokenless), hangs in flight.
    let pretrip = breaker.acquire_trial().expect("admitted while closed");
    // Trip while the pre-trip send is parked. (Cooldown 0 never reads
    // open on the clock; the trip-level count is what keeps the next
    // admission exclusive.)
    breaker.record_transport_failure();
    breaker.record_transport_failure();
    // Half-open trial: holding the single-probe lock.
    let trial = breaker.acquire_trial().expect("half-open probe admits");
    assert!(breaker.is_open(), "trial in flight reads open");
    // Cancel the pre-trip send: the live trial must stay exclusive.
    drop(pretrip);
    assert!(
        breaker.is_open(),
        "pre-trip cancel must not release the trial"
    );
    assert!(
        breaker.check().is_err(),
        "no concurrent probe while trial lives"
    );
    // Cancel the actual trial: exactly one new trial admits.
    drop(trial);
    assert!(
        breaker.check().is_ok(),
        "released trial admits one successor"
    );
    assert!(breaker.check().is_err(), "successor trial is exclusive");
}
