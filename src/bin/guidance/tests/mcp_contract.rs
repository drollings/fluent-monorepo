//! P5 `mcp-contract` port: toolsets, background (eventual) default, input
//! bounds, elicitation-free local operation, and the freshness/coverage
//! contract — driven against the built binary over stdio.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command};

#[path = "common.rs"]
#[allow(dead_code)]
mod common;

use common::{run, stdout, sync};

fn guidance_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_guidance"))
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(workspace: &std::path::Path, toolset: &str) -> Self {
        let db = workspace.join("mcp.db");
        let mut child = Command::new(guidance_bin())
            .args([
                "mcp",
                "--db",
                db.to_str().unwrap(),
                "--workspace",
                workspace.to_str().unwrap(),
                "--toolset",
                toolset,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        }
    }

    fn call(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let id = self.next_id;
        self.next_id += 1;
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "id": id,
            "params": params,
        });
        writeln!(self.stdin, "{}", serde_json::to_string(&request).unwrap()).expect("write");
        self.stdin.flush().expect("flush");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read");
        serde_json::from_str(&line).expect("parse response")
    }

    fn tool_names(&mut self) -> Vec<String> {
        let response = self.call("tools/list", serde_json::json!({}));
        response["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_string))
            .collect()
    }

    fn explain(&mut self, arguments: serde_json::Value) -> serde_json::Value {
        self.call(
            "tools/call",
            serde_json::json!({"name": "guidance_explain", "arguments": arguments}),
        )
    }

    /// Write a raw stdio line, read exactly one raw response line.
    fn raw(&mut self, line: &str) -> String {
        writeln!(self.stdin, "{line}").expect("write");
        self.stdin.flush().expect("flush");
        let mut out = String::new();
        self.stdout.read_line(&mut out).expect("read");
        out
    }
}

/// Every server stdout line is a JSON-RPC 2.0 response: versioned
/// envelope, exactly one of `result`/`error`, and never a
/// server-initiated request (no `method` member — the server cannot
/// elicit, prompt, or expect a client reply).
fn assert_response_envelope(value: &serde_json::Value, context: &str) {
    assert_eq!(value["jsonrpc"], "2.0", "{context}");
    assert!(
        value.get("method").is_none(),
        "server-initiated request: {context}"
    );
    let has_result = value.get("result").is_some();
    let has_error = value.get("error").is_some_and(serde_json::Value::is_object);
    assert!(
        has_result ^ has_error,
        "result/error exclusivity: {context}"
    );
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("lib.rs"), "pub fn mcp_anchor_fn() {}\n").expect("write");
    dir
}

fn content_text(response: &serde_json::Value) -> String {
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

#[test]
fn full_toolset_lists_explain_and_status() {
    let dir = workspace();
    let mut client = McpClient::spawn(dir.path(), "full");
    let names = client.tool_names();
    assert!(names.contains(&"guidance_explain".to_string()), "{names:?}");
    assert!(names.contains(&"guidance_status".to_string()), "{names:?}");
}

#[test]
fn agent_toolset_is_search_only() {
    let dir = workspace();
    let mut client = McpClient::spawn(dir.path(), "agent");
    let names = client.tool_names();
    assert!(names.contains(&"guidance_explain".to_string()), "{names:?}");
    assert!(!names.contains(&"guidance_status".to_string()), "{names:?}");
    // Status calls are rejected under the agent toolset.
    let response = client.call(
        "tools/call",
        serde_json::json!({"name": "guidance_status", "arguments": {}}),
    );
    assert!(response["error"].is_object(), "{response}");
}

#[test]
fn explain_reports_freshness_and_coverage_with_empty_results() {
    let dir = workspace();
    let mut client = McpClient::spawn(dir.path(), "full");
    let response = client.explain(serde_json::json!({"query": "mcp_anchor_fn"}));
    let text = content_text(&response);
    assert!(text.contains("freshness: "), "{text}");
    assert!(text.contains("coverage: ranked_sample"), "{text}");
    assert!(text.contains("No results found."), "{text}");
}

#[test]
fn explain_enforces_input_bounds() {
    let dir = workspace();
    let mut client = McpClient::spawn(dir.path(), "full");
    // Limit clamps (no error); oversize query errors.
    let response = client.explain(serde_json::json!({"query": "a", "limit": 500}));
    assert!(response["result"].is_object(), "{response}");
    let long = "x".repeat(4001);
    let response = client.explain(serde_json::json!({"query": long}));
    assert_eq!(response["error"]["code"], -32602, "{response}");
    // Conflicting routes error; bad freshness errors.
    let response = client.explain(serde_json::json!({"query": "a", "fts": true, "vector": true}));
    assert!(response["error"].is_object(), "{response}");
    let response = client.explain(serde_json::json!({"query": "a", "freshness": "soon"}));
    assert!(response["error"].is_object(), "{response}");
    // Missing query errors.
    let response = client.explain(serde_json::json!({}));
    assert_eq!(response["error"]["code"], -32602, "{response}");
}

#[test]
fn explain_hybrid_routes_accepted() {
    let dir = workspace();
    let mut client = McpClient::spawn(dir.path(), "full");
    for arguments in [
        serde_json::json!({"query": "mcp_anchor_fn", "fuse": true}),
        serde_json::json!({"query": "mcp_anchor_fn", "fts": true}),
        // `vector: true` without a configured embedder is a named
        // decline, not a result (covered by
        // `vector_without_backend_declines_on_both_surfaces`).
        serde_json::json!({"queries": ["mcp_anchor_fn", "other"], "limit": 5}),
        serde_json::json!({"query": "mcp_anchor_fn", "freshness": "wait_for_fresh"}),
        serde_json::json!({"query": "mcp_anchor_fn", "globs": ["src/**"], "preferSymbol": true}),
    ] {
        let response = client.explain(arguments);
        assert!(response["result"].is_object(), "{response}");
        assert!(
            content_text(&response).contains("freshness: "),
            "{response}"
        );
    }
}

/// Two-file import fixture: `a_main` depends on `b_mod`, so an
/// explain for `foo` carries exactly one uncovered context line.
fn graph_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("b_mod.rs"),
        "pub fn b_helper() -> u64 {\n    1\n}\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("a_main.rs"),
        "mod b_mod;\nuse b_mod::b_helper;\npub fn foo() -> u64 {\n    b_helper()\n}\n",
    )
    .expect("write");
    dir
}

#[test]
fn explain_cli_has_no_context_section_mcp_flag_still_serves_it() {
    // CLI contract: no `### Context` section (citations carry the live
    // lines now). MCP keeps serving context through its flag: flag-off
    // stays byte-identical with no `context` key, flag-on adds the
    // array beside — never inside — the hits payload.
    let dir = graph_workspace();
    let dir_path = dir.path();
    sync(dir_path, "mcp.db", false);
    let root = dir_path.to_str().unwrap().to_string();
    let json_dir = dir_path.join(".guidance").to_str().unwrap().to_string();
    let db = dir_path.join("mcp.db").to_str().unwrap().to_string();
    let out = run(
        dir_path,
        &[
            "explain",
            "where is foo defined",
            "--workspace",
            &root,
            "--guidance",
            &json_dir,
            "--db",
            &db,
            "--limit",
            "10",
        ],
    );
    assert!(out.status.success(), "cli explain failed: {out:?}");
    let text = stdout(&out);
    assert!(
        !text.contains("### Context"),
        "CLI no longer renders a Context section:\n{text}"
    );
    let mut client = McpClient::spawn(dir_path, "full");
    let unset = client.explain(serde_json::json!({"query": "where is foo defined"}));
    let off =
        client.explain(serde_json::json!({"query": "where is foo defined", "context": false}));
    // Flag-off is byte-identical to today: same result object, no
    // `context` key either way.
    assert_eq!(unset["result"], off["result"], "{unset} vs {off}");
    assert!(unset["result"].get("context").is_none(), "{unset}");
    let on = client.explain(serde_json::json!({"query": "where is foo defined", "context": true}));
    // Hits text untouched by the flag; context arrives as a separate
    // array beside — never inside — the hits payload.
    assert_eq!(
        on["result"]["content"], unset["result"]["content"],
        "{on} vs {unset}"
    );
    let context: Vec<String> = on["result"]["context"]
        .as_array()
        .expect("context array")
        .iter()
        .map(|value| value.as_str().expect("line").to_string())
        .collect();
    assert!(!context.is_empty(), "MCP flag still serves context");
}

#[test]
fn stdio_transport_frames_one_response_per_line_with_id_echo() {
    let dir = workspace();
    let mut client = McpClient::spawn(dir.path(), "full");
    // Distinct id shapes echo back on their own single lines.
    let line = client.raw(r#"{"jsonrpc":"2.0","method":"initialize","id":7,"params":{}}"#);
    assert_eq!(line.trim().lines().count(), 1, "one line");
    let first: serde_json::Value = serde_json::from_str(line.trim()).expect("valid JSON");
    assert_response_envelope(&first, "initialize");
    assert_eq!(first["id"], 7, "numeric id echoes");
    let line = client.raw(r#"{"jsonrpc":"2.0","method":"tools/list","id":"abc","params":{}}"#);
    let second: serde_json::Value = serde_json::from_str(line.trim()).expect("valid JSON");
    assert_response_envelope(&second, "tools/list");
    assert_eq!(second["id"], "abc", "string id echoes");
    // Blank lines earn silence: blank, then two valid requests, must
    // read back exactly those two responses in order (a phantom blank
    // response would shift every subsequent read).
    writeln!(client.stdin).expect("blank line");
    client.stdin.flush().expect("flush");
    let line = client.raw(
        r#"{"jsonrpc":"2.0","method":"tools/call","id":21,"params":{"name":"guidance_status","arguments":{}}}"#,
    );
    let third: serde_json::Value = serde_json::from_str(line.trim()).expect("valid JSON");
    assert_response_envelope(&third, "post-blank status");
    assert_eq!(third["id"], 21);
    let line = client.raw(
        r#"{"jsonrpc":"2.0","method":"tools/call","id":22,"params":{"name":"guidance_status","arguments":{}}}"#,
    );
    let fourth: serde_json::Value = serde_json::from_str(line.trim()).expect("valid JSON");
    assert_eq!(fourth["id"], 22);
    // Malformed JSON earns a structured error with null id — still
    // exactly one framed line, still an envelope.
    let line = client.raw("{not json");
    assert_eq!(line.trim().lines().count(), 1, "one line");
    let bad: serde_json::Value = serde_json::from_str(line.trim()).expect("valid JSON");
    assert_response_envelope(&bad, "malformed");
    assert!(bad["id"].is_null(), "unparseable id is null: {bad}");
    assert!(bad["error"].is_object(), "{bad}");
}

#[test]
fn server_never_initiates_requests_or_elicitations() {
    // A session across every response shape — valid result, tool
    // argument error, unknown method, malformed frame. No server line
    // may carry `method`: the server answers, never asks (no
    // elicitation, no prompt, no server-to-client notification).
    let dir = workspace();
    let mut client = McpClient::spawn(dir.path(), "full");
    let frames = [
        r#"{"jsonrpc":"2.0","method":"initialize","id":31,"params":{}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"tools/call","id":32,"params":{"name":"guidance_explain","arguments":{"query":"mcp_anchor_fn"}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"tools/call","id":33,"params":{"name":"guidance_explain","arguments":{}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"no_such_tool","id":34}"#.to_string(),
        "{broken".to_string(),
    ];
    for frame in &frames {
        let line = client.raw(frame);
        let value: serde_json::Value = serde_json::from_str(line.trim()).expect("framed JSON");
        assert_response_envelope(&value, frame);
    }
}

#[test]
fn status_reports_counts() {
    let dir = workspace();
    let mut client = McpClient::spawn(dir.path(), "full");
    let response = client.call(
        "tools/call",
        serde_json::json!({"name": "guidance_status", "arguments": {}}),
    );
    let text = content_text(&response);
    assert!(text.contains("node_count"), "{text}");
}

/// Parity fixture: two files with disjoint distinctive symbols, so a
/// single-symbol query has an unambiguous rank-1 on both surfaces.
fn parity_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("lib.rs"),
        "/// Adds one.\npub fn parity_alpha_fn() -> u64 {\n    1\n}\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("other.rs"),
        "/// Subtracts one.\npub fn parity_beta_fn() -> u64 {\n    2\n}\n",
    )
    .expect("write");
    dir
}

/// Ordered workspace-relative paths from CLI `### Citations` rows
/// (`rel:start-end @ b3:hash`, rank order).
fn cli_citation_paths(text: &str) -> Vec<String> {
    let mut in_section = false;
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim() == "### Citations" {
            in_section = true;
            continue;
        }
        if !in_section {
            continue;
        }
        if line.trim().starts_with("### ") {
            break;
        }
        let row = line.trim_start_matches("- ").trim();
        if row.is_empty() || row == "unverified" {
            continue;
        }
        let rel = row.split(" @").next().unwrap_or(row);
        if let Some((path, _)) = rel.rsplit_once(':') {
            out.push(path.to_string());
        }
    }
    out
}

/// Ordered workspace-relative paths from the MCP envelope
/// `citations` (`source:line`, rank order).
fn mcp_citation_paths(response: &serde_json::Value) -> Vec<String> {
    response["result"]["envelope"]["citations"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|c| c.as_str())
        .filter_map(|c| c.rsplit_once(':').map(|(path, _)| path.to_string()))
        .collect()
}

#[test]
fn explain_matches_cli_search_ordering_and_abstention() {
    // M1 parity: one recall core + one policy mapping ⇒ identical
    // fused top-10 order and identical abstention on both surfaces.
    let dir = parity_workspace();
    let dir_path = dir.path();
    sync(dir_path, "mcp.db", false);
    let root = dir_path.to_str().unwrap().to_string();
    let db = dir_path.join("mcp.db").to_str().unwrap().to_string();
    // Grounded identifier query, prefer-symbol on both shells so the
    // plans agree exactly.
    let out = run(
        dir_path,
        &[
            "search",
            "parity_alpha_fn",
            "--workspace",
            &root,
            "--db",
            &db,
            "--prefer-symbol",
        ],
    );
    assert!(out.status.success(), "cli search: {out:?}");
    let cli_paths = cli_citation_paths(&stdout(&out));
    assert!(!cli_paths.is_empty(), "cli cites: {}", stdout(&out));
    let mut client = McpClient::spawn(dir_path, "agent");
    let response =
        client.explain(serde_json::json!({"query": "parity_alpha_fn", "preferSymbol": true}));
    assert!(response["result"].is_object(), "{response}");
    assert_eq!(
        cli_citation_paths(&stdout(&out)),
        mcp_citation_paths(&response),
        "identical ordering: cli vs {response}"
    );
    // Nonsense abstains on both surfaces, never confabulates.
    let out = run(
        dir_path,
        &[
            "search",
            "xyzzy-nonexistent-symbol-qqq",
            "--workspace",
            &root,
            "--db",
            &db,
        ],
    );
    assert!(out.status.success(), "cli abstains zero-exit: {out:?}");
    assert!(
        stdout(&out).contains("No results found."),
        "cli abstains: {}",
        stdout(&out)
    );
    let response = client.explain(serde_json::json!({"query": "xyzzy-nonexistent-symbol-qqq"}));
    assert!(response["result"].is_object(), "{response}");
    assert!(
        content_text(&response).contains("No results found."),
        "mcp abstains: {response}"
    );
    assert!(
        mcp_citation_paths(&response).is_empty(),
        "abstention cites nothing: {response}"
    );
}

#[test]
fn vector_without_backend_declines_on_both_surfaces() {
    // No embedder configured: explicit `vector` is a named decline on
    // both surfaces (never a silent lemma fallback on MCP, never raw
    // junk on CLI).
    let dir = parity_workspace();
    let dir_path = dir.path();
    sync(dir_path, "mcp.db", false);
    let mut client = McpClient::spawn(dir_path, "agent");
    let response = client.explain(serde_json::json!({"query": "parity_alpha_fn", "vector": true}));
    assert!(response["error"].is_object(), "{response}");
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("needs an embedding backend"),
        "{response}"
    );
    let root = dir_path.to_str().unwrap().to_string();
    let db = dir_path.join("mcp.db").to_str().unwrap().to_string();
    let out = run(
        dir_path,
        &[
            "search",
            "parity_alpha_fn",
            "--workspace",
            &root,
            "--db",
            &db,
            "--vector",
        ],
    );
    assert!(!out.status.success(), "cli declines nonzero-exit: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.contains("needs an embedding backend"),
        "cli declines named: {stderr}"
    );
}
