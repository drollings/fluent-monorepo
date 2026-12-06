//! Capability-gated network I/O (TCP connect, HTTP GET/POST, streaming).

use std::time::Duration;

use bytes::Bytes;
use common_core::error::IoError;
use fluent_wvr::WvrCapability;
use futures_util::stream::{Stream, StreamExt};
use tokio::net::{TcpStream, ToSocketAddrs};

use crate::io::check_capability;

/// Capability-gated network operations.
pub struct NetCapability {
    client: reqwest::Client,
}

impl NetCapability {
    /// Capability-gated network I/O with default configuration.
    ///
    /// Panics only when the HTTP client cannot be built (TLS mislink or
    /// similar process-wide misconfiguration). Prefer
    /// [`try_new`](Self::try_new) when the caller can propagate the error.
    pub fn new() -> Self {
        Self::try_new().unwrap_or_else(|e| panic!("failed to build reqwest client: {e}"))
    }

    /// Fallible form of [`new`](Self::new).
    pub fn try_new() -> Result<Self, reqwest::Error> {
        Self::try_with_config(&NetConfig::default())
    }

    /// Capability-gated network I/O with explicit configuration.
    ///
    /// Panics only when the HTTP client cannot be built (see [`new`](Self::new)).
    /// Prefer [`try_with_config`](Self::try_with_config) in production paths.
    pub fn with_config(config: &NetConfig) -> Self {
        Self::try_with_config(config)
            .unwrap_or_else(|e| panic!("failed to build reqwest client: {e}"))
    }

    /// Fallible form of [`with_config`](Self::with_config).
    pub fn try_with_config(config: &NetConfig) -> Result<Self, reqwest::Error> {
        // Capability-gated fetches may target https: install the TLS
        // provider explicitly (`rustls-no-provider` links none).
        common_core::http::ensure_tls_provider();
        let mut builder = reqwest::Client::builder()
            .pool_max_idle_per_host(config.max_idle_per_host)
            .pool_idle_timeout(config.idle_timeout)
            .connect_timeout(config.connect_timeout)
            .timeout(config.request_timeout);

        if let Some(user_agent) = &config.user_agent {
            builder = builder.user_agent(user_agent);
        }

        let client = builder.build()?;

        Ok(Self { client })
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }
}

pub struct NetConfig {
    pub max_idle_per_host: usize,
    pub idle_timeout: Duration,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub user_agent: Option<String>,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            max_idle_per_host: 4,
            idle_timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            user_agent: None,
        }
    }
}

impl Default for NetCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl WvrCapability for NetCapability {
    fn name(&self) -> &'static str {
        "net"
    }
}

impl NetCapability {
    pub async fn tcp_connect(&self, addr: impl ToSocketAddrs) -> Result<TcpStream, IoError> {
        check_capability(self)?;
        Ok(TcpStream::connect(addr).await?)
    }

    pub async fn http_get(&self, url: &str) -> Result<String, IoError> {
        self.http_get_with_headers(url, &[]).await
    }

    pub async fn http_post(&self, url: &str, body: &str) -> Result<String, IoError> {
        self.http_post_with_headers(url, body, &[]).await
    }

    /// GET with caller-supplied headers (e.g. a session `Authorization`
    /// token). The capability gates first, exactly as [`NetCapability::http_get`];
    /// headers add no new effect class beyond the URL and body the
    /// capability already permits.
    pub async fn http_get_with_headers(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<String, IoError> {
        check_capability(self)?;
        let mut request = self.client.get(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.map_err(std::io::Error::other)?;
        let body = response.text().await.map_err(std::io::Error::other)?;
        Ok(body)
    }

    /// POST a JSON body with caller-supplied headers. Same gating and
    /// contract as [`NetCapability::http_post`], plus headers.
    pub async fn http_post_with_headers(
        &self,
        url: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> Result<String, IoError> {
        check_capability(self)?;
        let mut request = self
            .client
            .post(url)
            .header("Content-Type", "application/json")
            .body(body.to_string());
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.map_err(std::io::Error::other)?;
        let response_body = response.text().await.map_err(std::io::Error::other)?;
        Ok(response_body)
    }

    /// POST a JSON body and return a streaming `Stream<Item = Result<Bytes, IoError>>`
    /// of response body chunks. Use this when the caller wants incremental
    /// delivery (e.g. SSE forwarding) rather than buffering the entire response.
    ///
    /// The capability is checked once, before the request is dispatched. The
    /// returned stream surfaces transport errors from `reqwest` as `IoError`
    /// items; the caller is responsible for parsing and idle-timeout
    /// enforcement, because those are domain-specific.
    pub async fn http_post_json_stream(
        &self,
        url: &str,
        body: &str,
    ) -> Result<impl Stream<Item = Result<Bytes, IoError>> + Send + 'static, IoError> {
        check_capability(self)?;
        let response = self
            .client
            .post(url)
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(std::io::Error::other)?;

        let status = response.status();
        if !status.is_success() {
            return Err(IoError(std::io::Error::other(format!(
                "HTTP {status} from {url}"
            ))));
        }

        let mapped = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|e| std::io::Error::other(e).into()));
        Ok(mapped)
    }
}

#[cfg(test)]
#[path = "../../tests/io_net.rs"]
mod tests;
