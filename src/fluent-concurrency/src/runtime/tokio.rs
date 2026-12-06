//! Production `WvrRuntime` implementation backed by `tokio::spawn` / `tokio::time::sleep`.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use fluent_wvr::WvrRuntime;
use tokio::task::JoinHandle;

/// Parallelism available to blocking work: stable core count, never zero.
#[must_use]
pub fn cpu_parallelism() -> usize {
    std::thread::available_parallelism().map_or(4, std::num::NonZero::get)
}

/// Multi-thread runtime sized for full CPU use: workers match cores.
///
/// Binaries fanning blocking work (`index`, `watch`, `serve`) build this
/// once; libraries compose `crate::tokio_runtime` instead so tests can
/// substitute fakes. Keep `current_thread` for hermetic tests.
#[must_use]
pub fn default_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cpu_parallelism())
        .thread_name("fluent-worker")
        .enable_all()
        .build()
        .expect("build fluent multi-thread runtime")
}

/// Production runtime that delegates to `tokio::spawn`, `tokio::time::sleep`, and `Instant::now()`.
#[derive(Clone)]
pub struct TokioRuntime;

impl TokioRuntime {
    /// Non-boxing spawn for callers who hold `TokioRuntime` concretely.
    ///
    /// The future is inlined into tokio's task allocation instead of boxed
    /// through [`WvrRuntime::spawn`]'s `Pin<Box<dyn Future>>`. Use this on hot
    /// spawn paths; `Arc<dyn WvrRuntime>` callers still go through the trait.
    /// This is the hot-path seam; the trait stays the `Arc<dyn WvrRuntime>`
    /// abstraction.
    #[inline]
    pub fn spawn<F>(&self, future: F) -> JoinHandle<()>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        tokio::spawn(future)
    }
}

impl WvrRuntime for TokioRuntime {
    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> JoinHandle<()> {
        // Delegate to the inherent method (DRY: one body, two entry points).
        // `Pin<Box<dyn Future<Output = ()> + Send>>` implements `Future`, so
        // the generic inherent `spawn` accepts the boxed future too.
        self.spawn(future)
    }

    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(tokio::time::sleep(duration))
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}
