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
    let _ = common_core::block_on_blocking_thread
        as fn(std::future::Ready<()>) -> Result<(), common_core::BridgeError>;
}

#[test]
fn block_on_concurrent_runtime_less_callers_share_multi_thread_runtime() {
    // Two runtime-less OS threads bridging at once must land on the shared
    // multi-thread runtime (not a single-threaded fallback): the flavor
    // observed inside each bridged future proves which runtime drove it.
    // A barrier starts both bridges together so they coexist in time.
    use std::sync::Barrier;
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let gate = Arc::clone(&barrier);
            std::thread::spawn(move || {
                gate.wait();
                block_on(async {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    tokio::runtime::Handle::try_current()
                        .expect("bridge must run on a runtime")
                        .runtime_flavor()
                })
            })
        })
        .collect();
    let flavors: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().expect("thread must not panic"))
        .collect();
    assert!(
        flavors
            .iter()
            .all(|f| *f == tokio::runtime::RuntimeFlavor::MultiThread),
        "runtime-less bridges must share the multi-thread runtime, got {flavors:?}"
    );
}

#[test]
fn block_on_supports_not_send_futures() {
    // `Handle::block_on` drives the root future on the calling thread, so
    // `!Send` futures (e.g. holding `Rc`) run under `block_on`.
    let value = std::thread::spawn(|| {
        let cell = std::rc::Rc::new(std::cell::RefCell::new(40));
        block_on(async move { *cell.borrow() + 2 })
    })
    .join()
    .expect("thread must not panic");
    assert_eq!(value, 42);
}

#[test]
fn deprecated_shared_bridge_delegates_to_block_on() {
    // The deprecated alias stays a 1-line delegate: runtime-less callers
    // complete, and multi-thread in-runtime callers drive via
    // `block_in_place` instead of panicking on the shared handle.
    #![allow(deprecated)]
    let value = std::thread::spawn(|| common_core::block_on_shared(async { 40 + 2 }))
        .join()
        .expect("thread must not panic");
    assert_eq!(value, 42);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deprecated_shared_bridge_accepts_multi_thread_worker() {
    #![allow(deprecated)]
    let value = common_core::block_on_shared(async { 40 + 2 });
    assert_eq!(value, 42);
}
