//! Sync→async runtime bridge: run a future to completion from a possibly-sync
//! context.
//!
//! This is the workspace's canonical home for sync→async bridging. `fluent-db` and
//! `fluent-llm` delegate their own `block_on` entry points here (module paths
//! preserved for callers), and `fluent-concurrency` composes [`block_on_shared`]
//! rather than building its own fallback runtime, so the bridging semantics live
//! in exactly one zero-domain place instead of duplicated copies that diverge.
//!
//! Zero-domain rationale: bridging between synchronous and asynchronous
//! execution is generic tokio plumbing — it knows nothing about nodes, LLMs,
//! or databases — so it belongs in `common-core`, the workspace's only
//! zero-domain crate.
//!
//! Two bridges live here because they differ in one property that callers must
//! choose deliberately:
//!
//! | | [`block_on`] | [`block_on_shared`] |
//! |---|---|---|
//! | concurrent sync callers | serialize (one drives at a time) | run in parallel |
//! | survives past the call | yes | yes |
//!
//! Reach for [`block_on`] when one future is being run and nothing else is
//! competing for the thread; reach for [`block_on_shared`] when several
//! threads bridge at once (a limiter, a worker pool, a CLI fanning out).
//!
//! A current-thread runtime is ambiguous: [`block_on`] cannot tell an async
//! driver task (where bridging panics) from a blocking-pool thread carrying
//! the same handle (where `handle.block_on` is safe). [`block_on_checked`]
//! refuses that context with a typed [`BridgeError`] instead of panicking,
//! and [`block_on_blocking_thread`] is the explicit boundary for call sites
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
/// - With **no active runtime** (e.g. a `spawn_blocking` thread, a scoped OS
///   thread, or a non-tokio thread): the process-wide fallback runtime.
pub fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread {
                handle.block_on(fut)
            } else {
                tokio::task::block_in_place(move || handle.block_on(fut))
            }
        }
        Err(_) => fallback_runtime().block_on(fut),
    }
}

/// Run a future to completion from a thread that has no active runtime, on a
/// process-wide runtime that supports **concurrent** sync callers.
///
/// Use this — not [`block_on`] — when several threads may bridge at once (a
/// limiter's sync entry point, a worker pool handler, a CLI fanning out).
/// [`block_on`]'s fallback runtime is single-threaded, so concurrent callers
/// serialize on it, which defeats the point of whatever is limiting them.
///
/// Two properties this buys, both load-bearing:
///
/// - **The runtime outlives the call.** Never bridge on a runtime built for a
///   single call: dropping a per-call runtime also drops everything the bridged
///   future spawned onto it. For a pooled HTTP connection that continuation is
///   the handoff that returns the connection to its client's pool — drop it
///   mid-flight and the connection is stranded with a waker whose runtime is
///   gone, so the next caller that checks it out waits forever. That is a
///   lost wakeup with no error and no recovery, and it is invisible until the
///   affected caller hits its timeout.
/// - **Callers do not serialize.** A multi-thread runtime's `Handle::block_on`
///   runs each caller's future on that caller's own thread while one shared
///   worker pool services everything they spawn, so N concurrent bridges make
///   progress together instead of queueing.
///
/// Calling this inside an active Tokio runtime panics (the shared handle
/// cannot block an async driver); new call sites that may run in async
/// context must use [`block_on_checked`] instead.
///
/// The worker pool is sized for servicing spawned continuations, not for CPU
/// parallelism — concurrency of the work itself is the caller's limiter's job.
pub fn block_on_shared<F: std::future::Future>(fut: F) -> F::Output {
    shared_runtime().handle().block_on(fut)
}

/// Fallible bridge for supported sync uses: the same dispatch as [`block_on`]
/// except the ambiguous current-thread context is a typed refusal instead of
/// a `block_on` panic.
///
/// - No active runtime: run on the long-lived shared runtime ([`block_on_shared`]).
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

/// Process-wide fallback runtime, used only when no tokio runtime is active on
/// the calling thread (plain `fn main()`, scoped OS threads, blocking threads).
fn fallback_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build common-core fallback runtime")
    })
}

/// Process-wide runtime backing [`block_on_shared`]. Built once and kept for
/// the life of the process so it outlives every bridge performed on it.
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
