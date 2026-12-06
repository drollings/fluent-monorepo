//! Process-wide shared HTTP client (and test variants).
//!
//! Use `shared_http_client()` in production code to amortize TLS handshakes
//! and connection pool setup. Use `test_http_client()` in tests to get a
//! client with a consistent User-Agent for log filtering.

use std::sync::OnceLock;
use std::time::Duration;

static SHARED: OnceLock<reqwest::Client> = OnceLock::new();

/// Install the process-wide rustls crypto provider (ring) unless one is
/// already installed. reqwest is built with `rustls-no-provider`, so TLS
/// connections fail without this; plaintext loopback and mock servers
/// never touch it. Idempotent: safe to call from every client factory
/// and binary entry point.
pub fn ensure_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

fn base_client_builder() -> reqwest::ClientBuilder {
    ensure_tls_provider();
    reqwest::Client::builder()
        .user_agent(concat!("common-core/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
}

/// Returns a process-wide shared `reqwest::Client` with sensible defaults.
/// Amortizes TLS handshakes and connection pool setup across all callers.
/// Proxy env is ignored (local inference never proxies) and redirects
/// are not followed automatically — callers that need them (WebFetch)
/// follow manually with a per-hop SSRF re-check.
pub fn shared_http_client() -> &'static reqwest::Client {
    SHARED.get_or_init(|| {
        base_client_builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build shared reqwest client")
    })
}

/// Shared client without a client-level total timeout, for callers that
/// enforce their own per-request `.timeout()` plus an outer
/// `tokio::time::timeout` guard. Shares every other default with
/// [`shared_http_client`]; only the 30s cap is omitted so long timeouts
/// are honored instead of silently clipped.
pub fn shared_http_client_no_timeout() -> &'static reqwest::Client {
    static NO_TIMEOUT: OnceLock<reqwest::Client> = OnceLock::new();
    NO_TIMEOUT.get_or_init(|| {
        base_client_builder()
            .build()
            .expect("build shared no-timeout reqwest client")
    })
}

#[cfg(any(test, feature = "test-util"))]
static TEST: OnceLock<reqwest::Client> = OnceLock::new();

#[cfg(any(test, feature = "test-util"))]
/// Returns a shared `reqwest::Client` for test code.
///
/// Two deliberate departures from `shared_http_client()`'s production
/// settings, both because mock tests are their own worst-case caller:
///
/// - **Connection pooling is off** (`pool_max_idle_per_host(0)`). In
///   hyper-util that does not merely stop idle sockets accumulating, it sets
///   `Pool::is_enabled()` to false, so `Client::one_connection_for` skips the
///   `future::select(pool.checkout(key), connect)` race entirely and goes
///   straight to `connect`. That race is unsound across the short-lived
///   per-test runtimes that mock suites are made of: an idle connection
///   parked in a process-wide pool is handed to whichever test asks next, and
///   hyper-util's handoff of a not-yet-ready connection is a `tokio::spawn`
///   on *whatever runtime is current* — in a mock suite, a `#[tokio::test]`
///   runtime that is torn down microseconds later. The next test then parks
///   in `Pooled::poll_ready` with no socket, no connect timer, and a waker
///   owned by a dead runtime: never woken, never recovered. Each mocked
///   request to a loopback server gains nothing from keep-alive, so turning
///   pooling off is free.
/// - **A generous total timeout.** Loopback mocks answer in milliseconds, so
///   a minute without a byte means wedged test plumbing, not a slow server.
///   The bound turns any residual stall into a loud failure instead of
///   hanging the whole suite.
pub fn test_http_client() -> &'static reqwest::Client {
    TEST.get_or_init(|| {
        ensure_tls_provider();
        reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(60))
            .build()
            .expect("build test reqwest client")
    })
}

// The CORS contract and error envelope moved to their owners; what stays
// here is the generic client + body helpers below.

/// JSON body string for `value`.
pub fn json_body(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}
