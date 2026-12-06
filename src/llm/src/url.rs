use thiserror::Error;

#[derive(Debug, Error)]
pub enum UrlError {
    #[error("invalid API URL: no scheme")]
    InvalidApiUrl,
    #[error("insecure API URL: non-local HTTP")]
    InsecureApiUrl,
    #[error("SSRF blocked URL: private IP over HTTPS")]
    SsrfBlockedUrl,
}

pub fn is_local_host(host: &str) -> bool {
    hosts_equivalent_with(host, "127.0.0.1", HostEquivalence::LOCAL_SSRF)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Options for the parameterized host-equivalence primitive (P5).
///
/// The two call sites keep DIFFERENT equivalence classes (different threat
/// models — SSRF vs self-routing-loop — so the classes are never unified):
/// - `LOCAL_SSRF` (`fold_case`, full `127/8`): the LLM-transport class that
///   [`is_local_host`] preserves.
/// - `EXACT_LOOPBACK` (trim only, three exact forms): the router's
///   `hosts_equivalent` class (see `router/src/config/addr.rs`).
pub struct HostEquivalence {
    /// Lowercase before comparing (`"LocalHost" == "localhost"`).
    pub fold_case: bool,
    /// Treat the whole `127.*` range as loopback (else only `127.0.0.1`).
    pub loopback_range_127: bool,
}

impl HostEquivalence {
    /// The LLM-transport (SSRF) class: case-folded, full `127/8` loopback.
    pub const LOCAL_SSRF: Self = Self {
        fold_case: true,
        loopback_range_127: true,
    };
    /// The router self-routing class: trim-only, three exact loopback forms.
    pub const EXACT_LOOPBACK: Self = Self {
        fold_case: false,
        loopback_range_127: false,
    };
}

pub(crate) fn is_loopback_ipv4(host: &str) -> bool {
    // Strict 127/8 dotted-quad check. Prefix matching would misclassify
    // DNS names like `127.0.0.1.evil.example` as loopback.
    let mut parts = host.split('.');
    if parts.next() != Some("127") {
        return false;
    }
    let mut count = 1;
    for part in parts {
        count += 1;
        if count > 4 || part.is_empty() || part.len() > 3 {
            return false;
        }
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if part.parse::<u8>().is_err() {
            return false;
        }
    }
    count == 4
}

fn canonical_host(host: &str, opts: HostEquivalence) -> String {
    let trimmed = host.trim();
    if opts.fold_case {
        let lower = trimmed.to_lowercase();
        if lower == "localhost" || lower == "::1" {
            return "127.0.0.1".to_string();
        }
        if is_loopback_ipv4(&lower) && (opts.loopback_range_127 || lower == "127.0.0.1") {
            return "127.0.0.1".to_string();
        }
        return lower;
    }
    match trimmed {
        "localhost" | "::1" => "127.0.0.1".to_string(),
        // The guard keeps the exact-loopback class pinned to one address
        // while still routing through the shared quad parser.
        "127.0.0.1" if is_loopback_ipv4(trimmed) => "127.0.0.1".to_string(),
        _ => trimmed.to_string(),
    }
}

/// Policy-typed host check: one enum, no bool-struct misuse.
/// `DecisionBoundary` is the strict loopback gate for decision sends: exact
/// loopback forms (`localhost` case-folded, `127.0.0.1`, `::1`) plus the
/// documented full `127/8` range. `Transport` is the SSRF-range gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPolicy {
    /// Strict loopback gate for decision sends.
    DecisionBoundary,
    /// SSRF-range gate for general transport.
    Transport,
}

impl HostPolicy {
    fn equivalence(self) -> HostEquivalence {
        match self {
            Self::DecisionBoundary => HostEquivalence::EXACT_LOOPBACK,
            Self::Transport => HostEquivalence::LOCAL_SSRF,
        }
    }

    /// Check `host` is local under this policy.
    #[must_use]
    pub fn is_local(self, host: &str) -> bool {
        match self {
            Self::Transport => hosts_equivalent_with(host, "127.0.0.1", self.equivalence()),
            Self::DecisionBoundary => {
                let trimmed = host.trim();
                let bare = trimmed
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .unwrap_or(trimmed);
                let lower = bare.to_lowercase();
                if lower == "localhost" || lower == "127.0.0.1" || lower == "::1" {
                    return true;
                }
                is_loopback_ipv4(&lower)
            }
        }
    }
}

/// Parameterized host equivalence: compare canonical forms under `opts`.
/// Prefer `HostPolicy::is_local`; this stays for compat.
pub fn hosts_equivalent_with(a: &str, b: &str, opts: HostEquivalence) -> bool {
    canonical_host(a, opts) == canonical_host(b, opts)
}

pub fn is_private_ip(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.');
    let h = h.strip_prefix('[').unwrap_or(h);
    let h = h.strip_suffix(']').unwrap_or(h);
    let h = h.trim_end_matches('.');
    if h.is_empty() {
        return false;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        match ip {
            std::net::IpAddr::V4(v4) => {
                if v4.is_loopback() {
                    return false;
                }
                if v4.is_private() || v4.is_link_local() || v4.is_unspecified() {
                    return true;
                }
                return v4.octets()[0] == 0;
            }
            std::net::IpAddr::V6(v6) => {
                if v6.is_loopback() {
                    return false;
                }
                if v6.is_unspecified() {
                    return true;
                }
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    if mapped.is_loopback() {
                        return false;
                    }
                    if mapped.is_private() || mapped.is_link_local() {
                        return true;
                    }
                }
                let seg = v6.segments();
                if (seg[0] & 0xfe00) == 0xfc00 {
                    return true;
                }
                return (seg[0] & 0xffc0) == 0xfe80;
            }
        }
    }
    // Failed to parse but looks numeric (hex/decimal/octal bypass forms):
    // block rather than allow.
    let lower = h.to_lowercase();
    lower.chars().all(|c| {
        c.is_ascii_hexdigit()
            || c == '.'
            || c == ':'
            || c == 'x'
            || c == 'X'
            || c == 'o'
            || c == 'O'
    })
}

/// Extract the host and optional port from a URL
/// (`scheme://host[:port][/path]` → `(host, port)`).
/// Scheme-less inputs pass through as `(input, None)`; bracket-aware: an
/// IPv6 literal `[::1]` yields the inside (`::1`) plus its port. The
/// authority is delimited before the first `/`, `?`, or `#`, and userinfo
/// is stripped only inside that authority, so `@` in a path or query never
/// changes the host. Unclosed brackets fail closed as `("", None)`.
pub fn extract_host_and_port(url: &str) -> (&str, Option<&str>) {
    let Some(rest) = url.split("://").nth(1) else {
        return (url, None);
    };
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    // Strip userinfo (`user:pass@host`): the host follows the last `@`
    // strictly inside the authority slice.
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    if let Some(after) = hostport.strip_prefix('[') {
        let Some(end) = after.find(']') else {
            return ("", None);
        };
        let host = &after[..end];
        if host.is_empty() {
            return ("", None);
        }
        let remainder = &after[end + 1..];
        if let Some(port) = remainder.strip_prefix(':') {
            if port.is_empty() {
                return (host, None);
            }
            return (host, Some(port));
        }
        if remainder.is_empty() {
            return (host, None);
        }
        return ("", None);
    }
    let end = hostport.find(':').unwrap_or(hostport.len());
    let host = &hostport[..end];
    if host.is_empty() {
        return ("", None);
    }
    if let Some(port) = hostport[end..].strip_prefix(':') {
        if port.is_empty() {
            return (host, None);
        }
        return (host, Some(port));
    }
    (host, None)
}

/// Extract the host from a URL (`scheme://host[:port][/path]` → `host`).
/// Scheme-less inputs pass through unchanged. Bracket-aware: an IPv6
/// literal `[::1]` yields the inside (`::1`), matching the router's
/// `parse_bind_addr` host shape (which also needs the port, so it keeps
/// its own parser rather than composing this host-only helper).
pub fn extract_host(url: &str) -> &str {
    extract_host_and_port(url).0
}

pub fn validate_https_or_local_http(url: &str) -> Result<(), UrlError> {
    if url.is_empty() || !url.contains("://") {
        return Err(UrlError::InvalidApiUrl);
    }
    let is_https = url.starts_with("https://");
    let is_http = url.starts_with("http://");
    if !is_https && !is_http {
        return Err(UrlError::InvalidApiUrl);
    }
    let host = extract_host(url);
    if is_http && !is_local_host(host) {
        return Err(UrlError::InsecureApiUrl);
    }
    if is_https && is_private_ip(host) {
        return Err(UrlError::SsrfBlockedUrl);
    }
    Ok(())
}

/// Shared base normalizer: trim slashes and cut `?query`/`#fragment`
/// so endpoint derivation never appends under a query string. Empty
/// inputs pass through as empty; scheme-less short inputs never panic.
fn normalize_base(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    let end = trimmed.find(['?', '#']).unwrap_or(trimmed.len());
    trimmed[..end].trim_end_matches('/').to_string()
}

/// Derive the chat-completions endpoint URL from a base URL.
///
/// Bare `scheme://host[:port]` bases gain the versioned path
/// (`/v1/chat/completions`), matching the embeddings and systemone
/// single homes; a base already carrying a path gains
/// `/chat/completions`; a suffixed base passes through as-is.
pub fn chat_completions_url(base: &str) -> String {
    let trimmed = normalize_base(base);
    if trimmed.ends_with("/chat/completions") {
        return trimmed;
    }
    let after_scheme = trimmed.split("://").nth(1).unwrap_or(trimmed.as_str());
    if after_scheme.contains('/') {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

/// Derive the native decision endpoint URL from a base URL: the single
/// home for systemone-URL construction.
///
/// A base already ending in `/systemone` passes through; a base ending
/// in `/v1` gains `/systemone`; anything else gains `/v1/systemone`.
/// Short or scheme-less inputs never panic.
pub fn systemone_url(base: &str) -> String {
    let trimmed = normalize_base(base);
    if trimmed.ends_with("/systemone") {
        return trimmed;
    }
    if trimmed.ends_with("/v1") {
        format!("{trimmed}/systemone")
    } else {
        format!("{trimmed}/v1/systemone")
    }
}

/// Derive the embeddings endpoint URL from a base URL: the single home
/// for embeddings-URL construction (the OpenAI provider delegates here).
///
/// A base already ending in `/embeddings` is returned as-is (after
/// trimming trailing slashes); otherwise `/embeddings` is appended when
/// the URL carries a path after the scheme, or `/v1/embeddings` for a
/// bare scheme://host with optional port. Short or scheme-less inputs are handled via
/// scheme split (never byte-indexed), so they cannot panic.
pub fn embeddings_url(base: &str) -> String {
    let trimmed = normalize_base(base);
    if trimmed.ends_with("/embeddings") {
        return trimmed;
    }
    let after_scheme = trimmed.split("://").nth(1).unwrap_or(trimmed.as_str());
    if after_scheme.contains('/') {
        format!("{trimmed}/embeddings")
    } else {
        format!("{trimmed}/v1/embeddings")
    }
}

/// Derive an OpenAI-compatible embeddings base URL from a chat-completions
/// endpoint: `http://host:port/v1/chat/completions` → `http://host:port/v1`
/// (the embeddings client appends `/embeddings`). A custom-prefix chat
/// endpoint strips to its prefix without inventing `/v1`, matching what
/// the embeddings builder derives directly from that prefix.
pub fn derive_embeddings_url(endpoint: &str) -> String {
    let trimmed = normalize_base(endpoint);
    if let Some(base) = trimmed.strip_suffix("/v1/chat/completions") {
        return format!("{base}/v1");
    }
    if let Some(base) = trimmed.strip_suffix("/chat/completions") {
        let after_scheme = base.split("://").nth(1).unwrap_or(base);
        if after_scheme.contains('/') {
            return base.to_string();
        }
        return format!("{base}/v1");
    }
    trimmed
}

#[cfg(test)]
#[path = "../tests/url.rs"]
mod tests;
