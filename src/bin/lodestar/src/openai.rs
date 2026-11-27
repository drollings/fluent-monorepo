//! OpenAI-compatible scoring call: prompt in, raw model text out.
//! The only inference path in the project. No caching, no verdict
//! logic here — the core parser decides what counts, and any fault
//! degrades to Unjudged at the call site.

use lodestar_core::scoring::ScoreRunner;

/// System instruction: JSON only, closed verdict set.
// Shadow-only: owned by the ignored live test until calibration
// earns a caller, so normal builds see no production caller yet.
#[allow(dead_code)]
const SYSTEM: &str = "You judge whether a code comment matches its code. \
    Reply with JSON only.";

/// Build a runner over any OpenAI-compatible chat endpoint. Each
/// call blocks a fresh current-thread runtime — shadow traffic only,
/// never a serving hot path. Ignored-live-test-owned until
/// calibration earns a caller.
#[allow(dead_code)]
#[must_use]
pub fn openai_runner(base_url: &str, model: &str, api_key: &str) -> ScoreRunner {
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let model = model.to_string();
    let api_key = api_key.to_string();
    std::sync::Arc::new(move |prompt: &str| {
        let body = serde_json::json!({
            "model": model,
            "messages": [
                {"role": "system", "content": SYSTEM},
                {"role": "user", "content": prompt},
            ],
            "temperature": 0,
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        runtime.block_on(async {
            let response = common_core::http::shared_http_client()
                .post(url.clone())
                .bearer_auth(api_key.clone())
                .json(&body)
                .send()
                .await
                .map_err(|error| error.to_string())?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("endpoint status {status}"));
            }
            let value: serde_json::Value =
                response.json().await.map_err(|error| error.to_string())?;
            value
                .pointer("/choices/0/message/content")
                .and_then(|content| content.as_str())
                .map(str::to_string)
                .ok_or_else(|| "endpoint returned no message content".to_string())
        })
    })
}

#[cfg(test)]
mod live_tests {
    /// Live round trip: transport plus credentials, nothing more.
    /// Ignored by default; run with the endpoint vars set.
    #[test]
    #[ignore = "dials a real endpoint; never runs in hermetic gates"]
    fn live_openai_answers_a_comment() {
        let base = std::env::var("LODESTAR_OPENAI_BASE_URL").expect("set to run live");
        let model = std::env::var("LODESTAR_OPENAI_MODEL").unwrap_or_else(|_| "test".to_string());
        let key = std::env::var("LODESTAR_OPENAI_API_KEY").unwrap_or_default();
        let runner = super::openai_runner(&base, &model, &key);
        let prompt = lodestar_core::scoring::scoring_prompt("Loads the file.");
        let raw = runner(&prompt).expect("live endpoint answers");
        assert!(!raw.trim().is_empty(), "endpoint answered empty");
    }

    /// Verbosity-preserving reword check: the same three-part
    /// redundancy in different words must still read Verbose.
    /// Single-shot check for the stability bar; ignored, live-only.
    #[test]
    #[ignore = "dials a real endpoint; never runs in hermetic gates"]
    fn live_stability_reword_verbose() {
        let base = std::env::var("LODESTAR_OPENAI_BASE_URL").expect("set to run live");
        let model = std::env::var("LODESTAR_OPENAI_MODEL").unwrap_or_else(|_| "chat".to_string());
        let key = std::env::var("LODESTAR_OPENAI_API_KEY").unwrap_or_default();
        let runner = super::openai_runner(&base, &model, &key);
        let doc = "Reads the file from disk, returning its contents. The returned value is the file contents as a string. Callers get the string contents of the read file.";
        let empty: Vec<String> = Vec::new();
        let prompt = lodestar_core::scoring::scoring_prompt_with_context(doc, &empty);
        let outcome = match runner(&prompt) {
            Err(fault) => format!("transport: {fault}"),
            Ok(raw) => match lodestar_core::scoring::parse_model_response(&raw) {
                Ok(score) => format!("{score:?}"),
                Err(reason) => format!("schema: {reason}"),
            },
        };
        eprintln!("STAB {outcome}");
        assert!(outcome.contains("Verbose"), "reword stays verbose: {outcome}");
    }

    #[test]
    #[ignore = "dials a real endpoint; never runs in hermetic gates"]
    fn live_calibration_scores_corpus() {
        let base = std::env::var("LODESTAR_OPENAI_BASE_URL").expect("set to run live");
        let model =
            std::env::var("LODESTAR_OPENAI_MODEL").unwrap_or_else(|_| "chat".to_string());
        let key = std::env::var("LODESTAR_OPENAI_API_KEY").unwrap_or_default();
        let runner = super::openai_runner(&base, &model, &key);
        let mut rows: Vec<(String, String, Vec<String>)> = lodestar_core::detectors::comment_corpus()
            .into_iter()
            .map(|case| {
                (
                    case.id.to_string(),
                    case.doc.to_string(),
                    case.known.iter().cloned().collect(),
                )
            })
            .collect();
        for control in [
            "Copyright 2026 Example Corp. MIT license.",
            "SAFETY: validates input lengths before use.",
            "Generated by build script. Do not edit.",
            "Confidential - internal use only.",
        ] {
            rows.push((
                format!("control-{control}"),
                control.to_string(),
                Vec::new(),
            ));
        }
        for (id, doc, known) in [
            (
                "reword-dead-ref",
                "Calls `parse_header` and then `emit_rogue`.",
                vec!["parse_header".to_string()],
            ),
            (
                "reword-placeholder",
                "TODO: write documentation for this function",
                vec![],
            ),
            (
                "reword-todo",
                "FIXME(2021-03-04): remove the legacy code path",
                vec![],
            ),
            (
                "reword-verbose",
                "Loads the file from disk and returns its contents. The contents that are returned are a string.",
                vec![],
            ),
            ("reword-ok", "Loads the file from disk.", vec![]),
        ] {
            rows.push((id.to_string(), doc.to_string(), known));
        }
        for (id, doc, known) in &rows {
            let outcome = lodestar_core::scoring::score_comment_with_context(doc, known, &runner);
            let row = serde_json::json!({"id": id, "outcome": format!("{outcome:?}")});
            eprintln!("CALIB {row}");
        }
    }
}
