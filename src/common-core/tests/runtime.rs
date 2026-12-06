use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use common_core::runtime::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn block_on_from_multi_thread_worker_completes() {
    // The case a plain `handle.block_on` fails on: a bare async task on a
    // multi-thread worker must not panic ("Cannot start a runtime from
    // within a runtime").
    let value = block_on(async { 40 + 2 });
    assert_eq!(value, 42);
}

#[tokio::test(flavor = "current_thread")]
async fn block_on_from_current_thread_runtime_completes() {
    // `block_in_place` panics on a current-thread runtime; the bridge must
    // use a plain `handle.block_on` instead. From the runtime's driver
    // task neither is legal, so exercise the current-thread branch from a
    // blocking thread, where the runtime handle is present and
    // `handle.block_on` is safe.
    let value = tokio::task::spawn_blocking(|| block_on(async { 40 + 2 }))
        .await
        .expect("blocking task must not panic");
    assert_eq!(value, 42);
}

#[test]
fn block_on_with_no_runtime_uses_fallback() {
    // A dedicated std::thread with no tokio runtime active must complete
    // via the process-wide fallback runtime.
    std::thread::spawn(|| {
        let value = block_on(async { 40 + 2 });
        assert_eq!(value, 42);
    })
    .join()
    .expect("thread must not panic");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_block_in_place_does_not_panic() {
    // `block_on` from inside an outer `tokio::task::block_in_place` nests
    // without panicking.
    let value = tokio::task::block_in_place(|| block_on(async { 40 + 2 }));
    assert_eq!(value, 42);
}

#[tokio::test(flavor = "current_thread")]
async fn checked_bridge_rejects_current_thread_driver_without_polling() {
    // Inside the current-thread driver no bridge is safe: `handle.block_on`
    // would panic and `block_in_place` panics on this flavor. The checked
    // entry must refuse before touching the future — the poll counter proves
    // no work ran.
    let polls = Arc::new(AtomicUsize::new(0));
    let probe = {
        let polls = Arc::clone(&polls);
        std::future::poll_fn(move |_| {
            polls.fetch_add(1, Ordering::SeqCst);
            std::task::Poll::Pending::<()>
        })
    };
    let outcome: Result<(), BridgeError> = block_on_checked(probe);
    assert!(
        matches!(outcome, Err(BridgeError::AmbiguousCurrentThread)),
        "driver context must be refused, got {outcome:?}"
    );
    assert_eq!(
        polls.load(Ordering::SeqCst),
        0,
        "checked rejection must not poll the future"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn checked_bridge_accepts_spawn_blocking_under_current_thread() {
    // A blocking-pool thread carrying the current-thread handle is the
    // explicit supported boundary: blocking there is legal, so the
    // caller-declared entry drives it directly.
    let value = tokio::task::spawn_blocking(|| block_on_blocking_thread(async { 40 + 2 }))
        .await
        .expect("blocking task must not panic")
        .expect("blocking-thread boundary must accept");
    assert_eq!(value, 42);
}

#[test]
fn checked_bridge_accepts_runtime_less_caller() {
    // No runtime at all: independent callers run on the long-lived shared
    // runtime instead of a per-call one.
    let value = std::thread::spawn(|| block_on_checked(async { 40 + 2 }))
        .join()
        .expect("thread must not panic")
        .expect("runtime-less caller must be accepted");
    assert_eq!(value, 42);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checked_bridge_accepts_multi_thread_worker() {
    // The valid multi-thread path is preserved: drive via `block_in_place`
    // so the worker is not starved.
    let value = block_on_checked(async { 40 + 2 }).expect("multi-thread worker must be accepted");
    assert_eq!(value, 42);
}

#[test]
fn explicit_boundary_without_handle_is_rejected() {
    // The caller-declared blocking boundary requires a runtime handle; a
    // bare thread must get a typed refusal, never a panic or a hang.
    let outcome: Result<(), BridgeError> =
        std::thread::spawn(|| block_on_blocking_thread(std::future::ready(())))
            .join()
            .expect("thread must not panic");
    assert!(
        matches!(outcome, Err(BridgeError::NoRuntime)),
        "handle-less boundary use must be refused, got {outcome:?}"
    );
}

#[test]
fn bridge_root_reexports_resolve() {
    let v: usize = common_core::block_on(async { 7 });
    assert_eq!(v, 7);
    let v: usize = std::thread::spawn(|| common_core::block_on_shared(async { 8 }))
        .join()
        .expect("thread");
    assert_eq!(v, 8);
    let v: Result<usize, common_core::BridgeError> =
        std::thread::spawn(|| common_core::block_on_checked(async { 9 }))
            .join()
            .expect("thread");
    assert_eq!(v.expect("checked"), 9);
    let prelude_v: usize = {
        use common_core::prelude::*;
        block_on_checked(async { 10 }).expect("prelude checked")
    };
    assert_eq!(prelude_v, 10);
    let _ = common_core::block_on_blocking_thread as fn(std::future::Ready<()>) -> Result<(), common_core::BridgeError>;
}
