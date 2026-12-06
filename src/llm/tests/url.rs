use super::*;

#[test]
fn is_local_host_variants() {
    assert!(is_local_host("localhost"));
    assert!(is_local_host("127.0.0.1"));
    assert!(is_local_host("::1"));
    assert!(!is_local_host("example.com"));
}

#[test]
fn local_host_case_whitespace_and_loopback_range() {
    // Characterization (M5): the llm equivalence class — case-folded,
    // whitespace-trimmed, full 127/8 range. The 127.0.0.2 case DIVERGES
    // from the router's hosts_equivalent (locked on both sides).
    assert!(is_local_host("LocalHost"));
    assert!(is_local_host("  LOCALHOST  "));
    assert!(is_local_host("127.0.0.2"));
    assert!(is_local_host("127.255.0.1"));
    assert!(!is_local_host("128.0.0.1"));
    assert!(!is_local_host("localhost.example.com"));
    assert!(!is_local_host(""));
}

#[test]
fn extract_host_shapes() {
    // Bracket-aware host extraction: `scheme://host[:port][/path]` → host,
    // with `[v6]` brackets stripped. Previously the cut at the first ':'
    // returned "[" for "[::1]" (documented as locked); no caller depended
    // on that output — the decision transport already bracket-handled its
    // own path and the router's host:port parsing never composed this
    // helper — so the helper now parses brackets itself. The router keeps
    // its own shape only because it also needs the port.
    assert_eq!(extract_host("http://localhost:11434/v1"), "localhost");
    assert_eq!(
        extract_host("https://api.example.com/v1"),
        "api.example.com"
    );
    assert_eq!(extract_host("http://127.0.0.1:8079/x"), "127.0.0.1");
    assert_eq!(extract_host("bare-host"), "bare-host");
    assert_eq!(extract_host("http://[::1]:8079/x"), "::1");
    assert_eq!(extract_host("http://[::1]/x"), "::1");
    assert_eq!(extract_host("http://[2001:db8::1]:11434/v1"), "2001:db8::1");
}

#[test]
fn hosts_equivalent_with_preserves_both_classes() {
    // The parameterized primitive reproduces each side's class exactly.
    let llm = HostEquivalence {
        fold_case: true,
        loopback_range_127: true,
    };
    assert!(hosts_equivalent_with("LocalHost", "127.0.0.2", llm));
    assert!(hosts_equivalent_with("::1", "localhost", llm));
    assert!(!hosts_equivalent_with("example.com", "127.0.0.1", llm));
    assert!(hosts_equivalent_with("Example.COM", "example.com", llm));
    let router = HostEquivalence {
        fold_case: false,
        loopback_range_127: false,
    };
    assert!(hosts_equivalent_with("localhost", "127.0.0.1", router));
    assert!(hosts_equivalent_with("::1", "127.0.0.1", router));
    assert!(!hosts_equivalent_with("LocalHost", "localhost", router));
    assert!(!hosts_equivalent_with("127.0.0.2", "127.0.0.1", router));
    assert!(!hosts_equivalent_with("[::1]", "::1", router));
}

#[test]
fn is_local_host_matches_wrapper_over_table() {
    // `is_local_host` is a thin wrapper: local(h) == equivalent(h, 127.0.0.1).
    let llm = HostEquivalence {
        fold_case: true,
        loopback_range_127: true,
    };
    for h in [
        "localhost",
        "LocalHost",
        "  localhost  ",
        "127.0.0.1",
        "127.0.0.2",
        "::1",
        "example.com",
        "Example.COM",
        "",
        "0.0.0.0",
        "10.0.0.1",
    ] {
        assert_eq!(
            is_local_host(h),
            hosts_equivalent_with(h, "127.0.0.1", llm),
            "wrapper parity for {h:?}"
        );
    }
}

#[test]
fn is_private_ip_ranges() {
    assert!(is_private_ip("10.0.0.1"));
    assert!(is_private_ip("192.168.1.1"));
    assert!(is_private_ip("172.16.0.1"));
    assert!(!is_private_ip("8.8.8.8"));
}

#[test]
fn validate_local_http_accepts() {
    assert!(validate_https_or_local_http("http://localhost:11434").is_ok());
    // Fixed-parse regression: bracketed loopback validates as local (the
    // naive extractor returned "[" and rejected it).
    assert!(validate_https_or_local_http("http://[::1]:8079/x").is_ok());
}

#[test]
fn validate_rejects_bare_hostname() {
    assert!(validate_https_or_local_http("localhost").is_err());
}

#[test]
fn validate_rejects_empty() {
    assert!(validate_https_or_local_http("").is_err());
}

#[test]
fn allows_localhost_http() {
    assert!(validate_https_or_local_http("http://localhost:11434/api/embed").is_ok());
}

#[test]
fn chat_completions_url_bare_host_gains_versioned_path() {
    assert_eq!(
        chat_completions_url("http://localhost:8080"),
        "http://localhost:8080/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_url("http://localhost:8080/"),
        "http://localhost:8080/v1/chat/completions"
    );
}

#[test]
fn chat_completions_url_path_carrying_base() {
    assert_eq!(
        chat_completions_url("http://localhost:8080/v1"),
        "http://localhost:8080/v1/chat/completions"
    );
    assert_eq!(
        chat_completions_url("https://api.example.com/openai"),
        "https://api.example.com/openai/chat/completions"
    );
}

#[test]
fn systemone_url_single_home() {
    assert_eq!(
        systemone_url("http://localhost:8080"),
        "http://localhost:8080/v1/systemone"
    );
    assert_eq!(
        systemone_url("http://localhost:8080/v1"),
        "http://localhost:8080/v1/systemone"
    );
    assert_eq!(
        systemone_url("http://localhost:8080/v1/systemone"),
        "http://localhost:8080/v1/systemone"
    );
    assert_eq!(
        systemone_url("http://localhost:8080/v1/systemone/"),
        "http://localhost:8080/v1/systemone"
    );
}

#[test]
fn chat_completions_url_already_suffixed() {
    assert_eq!(
        chat_completions_url("http://localhost:11434/v1/chat/completions"),
        "http://localhost:11434/v1/chat/completions"
    );
}

#[test]
fn chat_completions_url_appends() {
    assert_eq!(
        chat_completions_url("http://localhost:11434/v1"),
        "http://localhost:11434/v1/chat/completions"
    );
}

#[test]
fn chat_completions_url_trims_trailing_slash() {
    assert_eq!(
        chat_completions_url("http://localhost:11434/v1/"),
        "http://localhost:11434/v1/chat/completions"
    );
}

#[test]
fn derive_embeddings_url_v1_chat() {
    assert_eq!(
        derive_embeddings_url("http://host:port/v1/chat/completions"),
        "http://host:port/v1"
    );
}

#[test]
fn derive_embeddings_url_plain_chat() {
    assert_eq!(
        derive_embeddings_url("http://host:port/chat/completions"),
        "http://host:port/v1"
    );
}

#[test]
fn derive_embeddings_url_passthrough() {
    assert_eq!(
        derive_embeddings_url("http://host:port/v1"),
        "http://host:port/v1"
    );
}

#[test]
fn embeddings_url_single_home() {
    // Bare hosts gain `/v1/embeddings`; a carried path gains
    // `/embeddings`; a suffixed base passes through as-is.
    assert_eq!(
        embeddings_url("http://localhost:11434"),
        "http://localhost:11434/v1/embeddings"
    );
    assert_eq!(
        embeddings_url("http://localhost:11434/v1"),
        "http://localhost:11434/v1/embeddings"
    );
    assert_eq!(
        embeddings_url("https://api.openai.com/v1"),
        "https://api.openai.com/v1/embeddings"
    );
    assert_eq!(
        embeddings_url("http://h/v1/embeddings"),
        "http://h/v1/embeddings"
    );
    assert_eq!(
        embeddings_url("http://h/v1/embeddings/"),
        "http://h/v1/embeddings"
    );
    // Short or scheme-less inputs never panic (no byte indexing).
    assert_eq!(embeddings_url(""), "/v1/embeddings");
    assert_eq!(embeddings_url("x"), "x/v1/embeddings");
    assert_eq!(embeddings_url("http://"), "http:/v1/embeddings");
}

#[test]
fn extract_host_and_port_shapes() {
    assert_eq!(
        extract_host_and_port("http://localhost:11434/v1"),
        ("localhost", Some("11434"))
    );
    assert_eq!(
        extract_host_and_port("https://api.example.com/v1"),
        ("api.example.com", None)
    );
    assert_eq!(
        extract_host_and_port("http://127.0.0.1:8079/x"),
        ("127.0.0.1", Some("8079"))
    );
    assert_eq!(extract_host_and_port("bare-host"), ("bare-host", None));
    assert_eq!(
        extract_host_and_port("http://[::1]:8079/x"),
        ("::1", Some("8079"))
    );
    assert_eq!(extract_host_and_port("http://[::1]/x"), ("::1", None));
    assert_eq!(
        extract_host_and_port("http://[2001:db8::1]:11434/v1"),
        ("2001:db8::1", Some("11434"))
    );
    // The host-only helper delegates: it always agrees with the pair.
    for url in [
        "http://localhost:11434/v1",
        "https://api.example.com/v1",
        "http://127.0.0.1:8079/x",
        "bare-host",
        "http://[::1]:8079/x",
        "http://[::1]/x",
        "http://[2001:db8::1]:11434/v1",
    ] {
        assert_eq!(extract_host(url), extract_host_and_port(url).0);
    }
}

#[test]
fn loopback_spoof_is_not_local() {
    // DNS-spoof regression: a public suffix under a 127-looking prefix
    // must never canonicalize to loopback in either equivalence class.
    assert!(!is_local_host("127.0.0.1.evil.example"));
    assert!(!is_local_host("127.0.0.1.evil.example."));
    assert!(!is_local_host("127.foo.0.1"));
    assert!(!is_local_host("127.0.0.256"));
    assert!(validate_https_or_local_http("http://127.0.0.1.evil.example/").is_err());
    assert!(!hosts_equivalent_with(
        "127.0.0.1.evil.example",
        "127.0.0.1",
        HostEquivalence::LOCAL_SSRF
    ));
    assert!(!hosts_equivalent_with(
        "127.0.0.1.evil.example",
        "127.0.0.1",
        HostEquivalence::EXACT_LOOPBACK
    ));
    // The genuine 127/8 range still maps — LOCAL_SSRF only.
    assert!(hosts_equivalent_with(
        "127.0.0.2",
        "127.0.0.1",
        HostEquivalence::LOCAL_SSRF
    ));
    assert!(!hosts_equivalent_with(
        "127.0.0.2",
        "127.0.0.1",
        HostEquivalence::EXACT_LOOPBACK
    ));
}

#[test]
fn endpoint_derivation_strips_query_and_fragment() {
    assert_eq!(
        chat_completions_url("http://h:8080?x=1"),
        "http://h:8080/v1/chat/completions"
    );
    assert_eq!(
        systemone_url("http://h:8080/v1?x=1"),
        "http://h:8080/v1/systemone"
    );
    assert_eq!(
        embeddings_url("http://h:8080/v1#frag"),
        "http://h:8080/v1/embeddings"
    );
    assert_eq!(
        derive_embeddings_url("http://h:8080/v1/chat/completions?x=1"),
        "http://h:8080/v1"
    );
}

#[test]
fn derive_embeddings_url_keeps_custom_prefix_without_invented_v1() {
    assert_eq!(
        chat_completions_url("https://api.example.com/openai"),
        "https://api.example.com/openai/chat/completions"
    );
    assert_eq!(
        derive_embeddings_url("https://api.example.com/openai/chat/completions"),
        "https://api.example.com/openai"
    );
    assert_eq!(
        derive_embeddings_url("http://host:port/chat/completions"),
        "http://host:port/v1"
    );
}

#[test]
fn authority_delimits_before_path_query_fragment() {
    // An `@` outside the authority must never change the host.
    assert_eq!(
        extract_host("http://evil.com/path@127.0.0.1"),
        "evil.com"
    );
    assert_eq!(
        extract_host("http://evil.com/?q=@localhost"),
        "evil.com"
    );
    assert_eq!(
        extract_host("https://169.254.169.254/latest/@example.com"),
        "169.254.169.254"
    );
    assert_eq!(
        extract_host("http://[::1]:8080/x@evil.com"),
        "::1"
    );
    assert!(validate_https_or_local_http("http://evil.com/x@127.0.0.1").is_err());
    assert!(validate_https_or_local_http("http://evil.com/?q=@localhost").is_err());
    assert!(validate_https_or_local_http("https://169.254.169.254/latest/@example.com").is_err());
}

#[test]
fn userinfo_inside_authority_still_strips() {
    assert_eq!(
        extract_host_and_port("http://user@127.0.0.1:8080/v1"),
        ("127.0.0.1", Some("8080"))
    );
    assert_eq!(extract_host("http://user@127.0.0.1:8080/v1"), "127.0.0.1");
    assert!(validate_https_or_local_http("http://user@127.0.0.1:8080/v1").is_ok());
}

#[test]
fn unspecified_ipv6_is_ssrf_blocked() {
    assert!(is_private_ip("::"));
    assert!(is_private_ip("0.0.0.0"));
    assert!(!is_private_ip("::1"));
    assert!(!is_private_ip("127.0.0.1"));
    assert!(validate_https_or_local_http("https://[::]/v1").is_err());
}

#[test]
fn decision_boundary_folds_case_and_loopback_range() {
    assert!(HostPolicy::DecisionBoundary.is_local("LOCALHOST"));
    assert!(HostPolicy::DecisionBoundary.is_local("localhost"));
    assert!(HostPolicy::DecisionBoundary.is_local("127.0.0.1"));
    assert!(HostPolicy::DecisionBoundary.is_local("127.99.99.99"));
    assert!(HostPolicy::DecisionBoundary.is_local("::1"));
    assert!(!HostPolicy::DecisionBoundary.is_local("evil.com"));
    assert!(!HostPolicy::DecisionBoundary.is_local(""));
}

#[test]
fn malformed_brackets_fail_closed() {
    assert_eq!(extract_host_and_port("http://[::1/v1"), ("", None));
    assert_eq!(extract_host("http://[::1/v1"), "");
    assert!(!is_local_host(""));
    assert!(validate_https_or_local_http("http://[::1/v1").is_err());
}

#[test]
fn extract_host_never_reads_past_delimiter() {
    // Exhaustive table: the host must equal the authority slice before
    // the first `/`, `?`, or `#`, with userinfo stripped inside it.
    let cases = [
        ("http://evil.com/x@127.0.0.1", "evil.com"),
        ("http://evil.com?q=@localhost", "evil.com"),
        ("http://evil.com#@localhost", "evil.com"),
        ("http://a@evil.com/x", "evil.com"),
        ("http://user:pass@h:1/x?y#z", "h"),
        ("http://[::1]:8080/x@evil.com", "::1"),
        ("http://LOCALHOST:8080/v1", "LOCALHOST"),
    ];
    for (url, want) in cases {
        assert_eq!(extract_host(url), want, "url {url:?}");
    }
}
