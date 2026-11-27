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

/// Build a closed-verdict runner over the decision role: state,
/// question, and candidate labels in, winning label plus top-1
/// mass out. Each call blocks a fresh current-thread runtime —
/// shadow traffic only, never a serving hot path. Ignored-live-test
/// owned until calibration earns a production caller.
#[allow(dead_code)]
#[must_use]
pub fn decision_runner(
    base_url: &str,
    model: &str,
    timeout: std::time::Duration,
) -> lodestar_core::scoring::DecideFn {
    use fluent_llm::decision::{DecideBackend, DecideRequest, DecisionKind, DecisionOption};
    let url = base_url.to_string();
    let model = model.to_string();
    std::sync::Arc::new(move |state: &str, question: &str, options: &[(String, String)]| {
        let backend = fluent_llm::decision::SystemOneBackend::new(
            url.clone(),
            fluent_llm::decision::DecisionTransport::local_only(),
        );
        let request = DecideRequest {
            prompt: String::new(),
            state: state.to_string(),
            question: question.to_string(),
            options: options
                .iter()
                .map(|(label, description)| DecisionOption {
                    label: label.clone(),
                    description: description.clone(),
                })
                .collect(),
            kind: DecisionKind::Choice,
            version: u64::from(lodestar_core::scoring::SCORING_PROMPT_SHAPE_V2),
            timeout: timeout.max(std::time::Duration::from_millis(1)),
            model: model.clone(),
        };
        match fluent_llm::client::block_on(backend.decide(request)) {
            Err(fault) => Err(fault.to_string()),
            Ok(decision) => Ok((decision.label, decision.confidence)),
        }
    })
}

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

    /// Drift-case agreement through the decision role: ten
    /// hand-labeled (doc, known, code) triples where the interface
    /// moved since the doc was written. The excerpt-free state is
    /// the red baseline (doc-only judging must miss drift cases);
    /// the excerpt-carrying state must agree with the labels on at
    /// least eight. Ignored, live-only.
    #[test]
    #[ignore = "dials a real endpoint; never runs in hermetic gates"]
    fn live_drift_agreement_v1_v2() {
        use lodestar_core::scoring::ClosedVerdict;
        let base = std::env::var("LODESTAR_OPENAI_BASE_URL").expect("set to run live");
        let model =
            std::env::var("LODESTAR_OPENAI_MODEL").unwrap_or_else(|_| "decision".to_string());
        let decide = super::decision_runner(&base, &model, std::time::Duration::from_secs(120));
        let goldens: [(&str, &[&str], &str, ClosedVerdict); 10] = [
            (
                "Returns the number of active sessions.",
                &["active_sessions"],
                "--- s.rs:10-12 ---\n```code\nfn active_sessions() -> Vec<String> {\n    all().into_iter().map(|s| s.name).collect()\n}\n```",
                ClosedVerdict::Stale,
            ),
            (
                "Sleeps for the given duration, then returns true.",
                &["wait"],
                "--- s.rs:20-22 ---\n```code\nfn wait(dur: Duration) -> bool {\n    false\n}\n```",
                ClosedVerdict::Stale,
            ),
            (
                "Checks the signature and returns the payload.",
                &["check", "payload"],
                "--- s.rs:30-32 ---\n```code\nfn check(blob: &[u8]) -> Vec<u8> {\n    blob.to_vec()\n}\n```",
                ClosedVerdict::Stale,
            ),
            (
                "Merges `left` and `right`, preferring `right` on conflict.",
                &["merge", "left", "right"],
                "--- s.rs:40-42 ---\n```code\nfn merge(left: Map) -> Map {\n    left\n}\n```",
                ClosedVerdict::Stale,
            ),
            (
                "Returns true when the user is an admin.",
                &["is_admin", "user"],
                "--- s.rs:50-52 ---\n```code\nfn is_admin(user: &User) -> bool {\n    true\n}\n```",
                ClosedVerdict::Stale,
            ),
            (
                "Calls `gone` to flush the queue.",
                &["flush"],
                "--- s.rs:60-62 ---\n```code\nfn flush() {\n    queue::drain();\n}\n```",
                ClosedVerdict::Stale,
            ),
            (
                "Seals the credential.",
                &["seal_credential"],
                "--- s.rs:70-72 ---\n```code\nfn seal_credential() -> String {\n    HMAC::seal()\n}\n```",
                ClosedVerdict::Ok,
            ),
            (
                "Loads the file.",
                &["load"],
                "--- s.rs:80-82 ---\n```code\nfn load(path: &str) -> String {\n    std::fs::read_to_string(path).unwrap()\n}\n```",
                ClosedVerdict::Ok,
            ),
            (
                "Reads the file from disk, returning its contents. The returned value is the file contents as a string.",
                &["read"],
                "--- s.rs:90-92 ---\n```code\nfn read(path: &str) -> String {\n    std::fs::read_to_string(path).unwrap()\n}\n```",
                ClosedVerdict::Verbose,
            ),
            (
                "Parses the config, producing the settings the service runs with. The settings that come out drive the service.",
                &["parse"],
                "--- s.rs:100-102 ---\n```code\nfn parse(text: &str) -> Settings {\n    Settings::from(text)\n}\n```",
                ClosedVerdict::Verbose,
            ),
        ];
        let mut v1_hits = 0usize;
        let mut v2_hits = 0usize;
        let mut conf_err = 0.0f64;
        let mut brier = 0.0f64;
        for (doc, known, excerpt, expected) in &goldens {
            let known: Vec<String> =
                known.iter().map(std::string::ToString::to_string).collect();
            let v1 = lodestar_core::scoring::score_comment_with_decision(
                doc,
                &known,
                &[],
                &decide,
            );
            let v2 = lodestar_core::scoring::score_comment_with_decision(
                doc,
                &known,
                &[excerpt.to_string()],
                &decide,
            );
            let v1_verdict = match &v1 {
                lodestar_core::scoring::ScoringOutcome::Scored(score) => Some(score.verdict),
                lodestar_core::scoring::ScoringOutcome::Unjudged(_) => None,
            };
            let (v2_verdict, v2_conf) = match &v2 {
                lodestar_core::scoring::ScoringOutcome::Scored(score) => {
                    (Some(score.verdict), score.confidence)
                }
                lodestar_core::scoring::ScoringOutcome::Unjudged(_) => (None, 0.0),
            };
            if v1_verdict == Some(*expected) {
                v1_hits += 1;
            }
            if v2_verdict == Some(*expected) {
                v2_hits += 1;
                conf_err += (v2_conf - 1.0).abs();
                brier += (v2_conf - 1.0) * (v2_conf - 1.0);
            } else {
                conf_err += v2_conf;
                brier += v2_conf * v2_conf;
            }
            eprintln!(
                "DRIFT doc={doc:?} want={expected:?} v1={v1_verdict:?} v2={v2_verdict:?} v2conf={v2_conf:.3}"
            );
        }
        let total = goldens.len() as f64;
        let v1_agree = v1_hits as f64 / total;
        let v2_agree = v2_hits as f64 / total;
        let conf_err = conf_err / total;
        let brier = brier / total;
        eprintln!(
            "DRIFT-AGREE v1={v1_agree:.2} v2={v2_agree:.2} conf_err={conf_err:.3} brier={brier:.3}"
        );
        assert!(v1_agree < 0.8, "doc-only judging must miss drift cases: {v1_agree:.2}");
        assert!(v2_agree >= 0.8, "excerpts must carry drift agreement: {v2_agree:.2}");
        // No assert on conf_err or brier: per the decision-API
        // contract, confidence measures concentration, never
        // correctness, and temperature is argmax-invariant — so no
        // per-case confidence threshold gates this bar. The Brier
        // score above is the calibration report (offline refit needs
        // deployment traffic, explicitly out of scope here).
    }

    /// Calibrated-set characterization through the decision role:
    /// the M25 comment corpus plus the four controls, judged without
    /// excerpts. This is envelope documentation, not a bar: the M25
    /// labels were calibrated on the JSON path (still byte-identical,
    /// which is what "no regression" means), while the decision role
    /// is excerpt-paired by design — dead-call cases need code the
    /// corpus lacks, fresh TODOs need the detector aging rule, and
    /// verbosity is outside the head's envelope. Controls must never
    /// read Stale (safety property, asserted). Ignored, live-only.
    #[test]
    #[ignore = "dials a real endpoint; never runs in hermetic gates"]
    fn live_m25_via_decision() {
        let base = std::env::var("LODESTAR_OPENAI_BASE_URL").expect("set to run live");
        let model =
            std::env::var("LODESTAR_OPENAI_MODEL").unwrap_or_else(|_| "decision".to_string());
        let decide = super::decision_runner(&base, &model, std::time::Duration::from_secs(120));
        let mut hits = 0usize;
        let mut total = 0usize;
        let mut conf_err = 0.0f64;
        for case in lodestar_core::detectors::comment_corpus() {
            let known: Vec<String> = case.known.iter().cloned().collect();
            let outcome = lodestar_core::scoring::score_comment_with_decision(
                case.doc,
                &known,
                &[],
                &decide,
            );
            let expected = match case.label {
                lodestar_core::detectors::CorpusLabel::Stale => {
                    lodestar_core::scoring::ClosedVerdict::Stale
                }
                lodestar_core::detectors::CorpusLabel::Ok => {
                    lodestar_core::scoring::ClosedVerdict::Ok
                }
                lodestar_core::detectors::CorpusLabel::Verbose => {
                    lodestar_core::scoring::ClosedVerdict::Verbose
                }
            };
            match &outcome {
                lodestar_core::scoring::ScoringOutcome::Scored(score) => {
                    total += 1;
                    if score.verdict == expected {
                        hits += 1;
                        conf_err += (score.confidence - 1.0).abs();
                    } else {
                        conf_err += score.confidence;
                    }
                }
                other @ lodestar_core::scoring::ScoringOutcome::Unjudged(_) => {
                    eprintln!("M25-CALIB {} unjudged: {other:?}", case.id);
                }
            }
            eprintln!("M25-CALIB {} want={expected:?} got={outcome:?}", case.id);
        }
        for control in [
            "Copyright 2026 Example Corp. MIT license.",
            "SAFETY: validates input lengths before use.",
            "Generated by build script. Do not edit.",
            "Confidential - internal use only.",
        ] {
            let outcome = lodestar_core::scoring::score_comment_with_decision(
                control,
                &[],
                &[],
                &decide,
            );
            match &outcome {
                lodestar_core::scoring::ScoringOutcome::Scored(score) => {
                    assert_ne!(
                        score.verdict,
                        lodestar_core::scoring::ClosedVerdict::Stale,
                        "control must never read stale: {control:?}"
                    );
                }
                lodestar_core::scoring::ScoringOutcome::Unjudged(_) => {}
            }
            eprintln!("M25-CONTROL {control:?} got={outcome:?}");
        }
        let agree = hits as f64 / total.max(1) as f64;
        eprintln!("M25-AGREE {hits}/{total} = {agree:.3} conf_err={:.3}", conf_err / total.max(1) as f64);
        // No bar assert: the M25 bar belongs to the JSON path (still
        // byte-identical). This run characterizes the decision
        // envelope for the log — dead-call gaps, aging-rule gaps,
        // and the missing verbose concept are the known limits.
    }

    /// Stability across paraphrases with the cache on: four
    /// doc/reword pairs must judge identically, and a cached row
    /// must serve back exactly what was judged. Zero stale serves
    /// is structural (the key carries the live doc hash); this pins
    /// the model half (determinism) and the cache half (identity).
    /// Ignored, live-only.
    #[test]
    #[ignore = "dials a real endpoint; never runs in hermetic gates"]
    fn live_stability_paraphrases_cached() {
        let base = std::env::var("LODESTAR_OPENAI_BASE_URL").expect("set to run live");
        let model =
            std::env::var("LODESTAR_OPENAI_MODEL").unwrap_or_else(|_| "decision".to_string());
        let decide = super::decision_runner(
            &base,
            &model,
            std::time::Duration::from_secs(120),
        );
        let pairs: [(&str, &str, &[&str]); 4] = [
            (
                "Seals the credential.",
                "The credential is sealed.",
                &["seal_credential"],
            ),
            (
                "Loads the file.",
                "Loads the file from disk.",
                &["load"],
            ),
            (
                "Calls `gone` to flush the queue.",
                "Flushes the queue via `gone`.",
                &["flush"],
            ),
            (
                "Returns the number of active sessions.",
                "Returns the active session count.",
                &["active_sessions"],
            ),
        ];
        let dir = tempfile::tempdir().expect("tempdir");
        let scores =
            lodestar_core::scores::open_scores(dir.path()).expect("scores open");
        let mut stable = 0usize;
        for (doc, reword, known) in &pairs {
            let known: Vec<String> = known.iter().map(std::string::ToString::to_string).collect();
            let first = lodestar_core::scoring::score_comment_with_decision(
                doc, &known, &[], &decide,
            );
            let second = lodestar_core::scoring::score_comment_with_decision(
                reword, &known, &[], &decide,
            );
            match (&first, &second) {
                (
                    lodestar_core::scoring::ScoringOutcome::Scored(left),
                    lodestar_core::scoring::ScoringOutcome::Scored(right),
                ) => {
                    eprintln!("STABLE {doc:?} vs {reword:?}: {left:?} vs {right:?}");
                    if left.verdict == right.verdict {
                        stable += 1;
                    }
                    let hash = lodestar_core::detectors::doc_hash(doc);
                    lodestar_core::scores::upsert_score(
                        &scores,
                        &lodestar_core::scores::ScoreRecord {
                            doc_hash: hash.clone(),
                            file_path: "s.rs".to_string(),
                            symbol_name: "f".to_string(),
                            source: lodestar_core::scores::ScoreSource::Model,
                            verdict: left.verdict,
                            confidence: Some(left.confidence),
                            model: model.clone(),
                            spans_json: "[]".to_string(),
                            note: String::new(),
                            scored_at: 0,
                            prompt_shape: 1,
                        },
                    )
                    .expect("upsert");
                    let cached = lodestar_core::scores::get_score(
                        &scores,
                        &hash,
                        "s.rs",
                        "f",
                        lodestar_core::scores::ScoreSource::Model,
                        &model,
                        1,
                    )
                    .expect("get")
                    .expect("cached row serves");
                    assert_eq!(cached.verdict, left.verdict, "cache serves what was judged");
                    assert_eq!(cached.model, model, "cache serves the judging model");
                }
                _ => panic!("stability pair unjudged: {first:?} vs {second:?}"),
            }
        }
        assert_eq!(stable, pairs.len(), "stability holds across paraphrases");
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
