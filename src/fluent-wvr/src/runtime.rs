use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

/// Async runtime abstraction. All async primitives in the workspace accept
/// this trait so that production code uses `tokio` and tests can substitute
/// a deterministic runtime.
///
/// # Examples
///
/// ```no_run
/// use std::sync::Arc;
/// use fluent_wvr::{WvrRuntime, NoopRuntime};
///
/// let rt: Arc<dyn WvrRuntime> = Arc::new(NoopRuntime);
/// rt.spawn(Box::pin(async { /* background work */ }));
/// ```
pub trait WvrRuntime: Send + Sync + 'static {
    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> JoinHandle<()>;
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    fn now(&self) -> Instant;
}

/// A no-op runtime for contexts where `spawn` and `sleep` are never called.
///
/// `spawn` requires a tokio context and spawns the caller's future
/// unchanged (no work is dropped). Outside a tokio runtime it panics with
/// a message directing the caller to provide a real `WvrRuntime`. `sleep`
/// returns immediately. This runtime is intended for testing or
/// initialization code that doesn't actually need async execution.
pub struct NoopRuntime;

/// Share one `NoopRuntime` allocation process-wide.
///
/// `WorkContext::default` and `for_unit` build on this so default contexts
/// never pay a per-call allocation for a zero-sized runtime.
pub fn noop_runtime() -> Arc<dyn WvrRuntime> {
    static SINGLETON: std::sync::OnceLock<Arc<dyn WvrRuntime>> = std::sync::OnceLock::new();
    Arc::clone(SINGLETON.get_or_init(|| Arc::new(NoopRuntime)))
}

impl WvrRuntime for NoopRuntime {
    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> JoinHandle<()> {
        assert!(
            tokio::runtime::Handle::try_current().is_ok(),
            "NoopRuntime::spawn called outside a tokio runtime. \
             Either supply a real Runtime (e.g. via WorkContext with rt: tokio_runtime()) \
             or use NoopRuntime only for dry-run / init code paths."
        );
        tokio::spawn(future)
    }

    fn sleep(&self, _duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}
