//! Sync→async runtime bridge: run a future to completion from a possibly-sync
//! context.
//!
//! This is the workspace's canonical home for sync→async bridging. `fluent-db` and
//! `fluent-llm` delegate their own `block_on` entry points here (module paths
//! preserved for callers), and `fluent-concurrency` composes [`block_on`]
//! rather than building its own fallback runtime, so the bridging semantics live
//! in exactly one zero-domain place instead of duplicated copies that diverge.
//!
//! Zero-domain rationale: bridging between synchronous and asynchronous
//! execution is generic tokio plumbing — it knows nothing about nodes, LLMs,
//! or databases — so it belongs in `common-core`, the workspace's only
//! zero-domain crate.
//!
//! One bridge, three checked variants. [`block_on`] is the default: with no
//! active runtime it bridges on the process-wide shared multi-thread runtime
//! (concurrent sync callers make progress together); inside a multi-threaded
//! runtime it drives via `block_in_place`; inside a current-thread runtime it
//! drives directly. [`block_on_checked`] refuses the ambiguous current-thread
//! context with a typed [`BridgeError`] instead of panicking, and
//! [`block_on_blocking_thread`] is the explicit boundary for call sites
//! the caller knows may block.

use std::sync::OnceLock;

use thiserror::Error;

/// Why a checked bridge refused to run a future.
///
/// Returned by [`block_on_checked`] and [`block_on_blocking_thread`]; the
/// legacy [`block_on`] keeps panicking in these contexts for its existing
/// callers.
#[derive(Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeError {
    /// A current-thread runtime handle is active, but the thread cannot be
    /// proven safe to block: it may be the runtime's async driver (where
    /// bridging panics) or a blocking-pool thread (where it is safe), and
    /// Tokio offers no reliable way to tell them apart. Use
    /// [`block_on_blocking_thread`] at a site the caller knows may block.
    #[error("current-thread runtime is active but the thread cannot be proven safe to block")]
    AmbiguousCurrentThread,
    /// The explicit blocking-thread boundary requires an active runtime
    /// handle. Use [`block_on_checked`] where no runtime may be active.
    #[error("the blocking-thread boundary requires an active runtime handle")]
    NoRuntime,
}

/// Run a future to completion synchronously from a possibly-sync context.
///
/// - Inside a **multi-threaded** tokio runtime worker: drive via
///   `tokio::task::block_in_place(|| handle.block_on(fut))` so the worker is
///   not starved and a bare `handle.block_on` never panics.
/// - Inside a **current-thread** runtime (where `block_in_place` panics):
///   `handle.block_on(fut)`.
/// - With **no active runtime** (a `spawn_blocking` thread, a scoped OS
///   thread, or a non-tokio thread): the process-wide shared multi-thread
///   runtime, which drives `!Send` futures on the calling thread while
///   servicing spawned work on its worker pool.
pub fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread {
                handle.block_on(fut)
            } else {
                tokio::task::block_in_place(move || handle.block_on(fut))
            }
        }
        Err(_) => shared_runtime().handle().block_on(fut),
    }
}

/// Deprecated alias for [`block_on`], kept for existing callers.
///
/// [`block_on`] is now backed by the shared multi-thread runtime, so this
/// forwards to it — including the in-runtime relaxation (callers inside an
/// active multi-threaded runtime drive via `block_in_place` instead of
/// panicking on the shared handle).
#[deprecated(
    note = "use `block_on` (now backed by the shared multi-thread runtime) or `block_on_checked`"
)]
pub fn block_on_shared<F: std::future::Future>(fut: F) -> F::Output {
    block_on(fut)
}

/// Fallible bridge for supported sync uses: the same dispatch as [`block_on`]
/// except the ambiguous current-thread context is a typed refusal instead of
/// a `block_on` panic.
///
/// - No active runtime: run on the long-lived shared runtime.
/// - Multi-threaded runtime: `block_in_place` + `handle.block_on` (unchanged).
/// - Current-thread runtime: `Err(BridgeError::AmbiguousCurrentThread)` — the
///   handle is present both in the async driver (bridging panics) and in a
///   blocking-pool thread (bridging is safe), with no reliable way to tell
///   them apart. The future is returned unpolled. Use
///   [`block_on_blocking_thread`] where the caller knows the thread may block.
///
/// The legacy [`block_on`] keeps its behavior for its existing callers.
pub fn block_on_checked<F: std::future::Future>(fut: F) -> Result<F::Output, BridgeError> {
    match tokio::runtime::Handle::try_current() {
        Err(_) => Ok(shared_runtime().handle().block_on(fut)),
        Ok(handle) => {
            if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
                Ok(tokio::task::block_in_place(move || handle.block_on(fut)))
            } else {
                Err(BridgeError::AmbiguousCurrentThread)
            }
        }
    }
}

/// Explicit boundary for threads the caller knows may block (a
/// `spawn_blocking` worker, or a thread already driving a runtime via an
/// outer `block_on`).
///
/// Unlike [`block_on_checked`], this entry accepts a current-thread handle
/// and drives it with `handle.block_on` — which is sound exactly because the
/// caller declared the context. Calling it from an async driver task panics;
/// that misuse is a programming error, so ambiguous call sites must use
/// [`block_on_checked`] instead. Without any runtime handle there is nothing
/// to drive: the refusal names the checked bridge that covers that case.
pub fn block_on_blocking_thread<F: std::future::Future>(fut: F) -> Result<F::Output, BridgeError> {
    let handle = tokio::runtime::Handle::try_current().map_err(|_| BridgeError::NoRuntime)?;
    if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
        Ok(tokio::task::block_in_place(move || handle.block_on(fut)))
    } else {
        Ok(handle.block_on(fut))
    }
}

/// Process-wide runtime backing [`block_on`]. Built once and kept for
/// the life of the process so it outlives every bridge performed on it.
/// The pool is sized for servicing spawned continuations, not for CPU
/// parallelism — concurrency of the work itself is the caller's job.
fn shared_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("common-shared")
            .enable_all()
            .build()
            .expect("build common-core shared runtime")
    })
}
