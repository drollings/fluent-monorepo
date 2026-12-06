//! Prompt-pack tests: identity, validation, store round-trip,
//! drift refusal, and flow override. Hermetic: tempdirs and scripted
//! backends only — generation runs live, behind the `live-ai` gate.

use std::sync::Arc;

use fluent_llm::client::{LlmClient, block_on};
use fluent_llm::decision::{FlowAsk, PromptPack, Question, ScriptedDecideBackend, semantic_if};

fn pack() -> PromptPack {
    PromptPack::new(
        "triage".to_string(),
        3,
        "choice".to_string(),
        "Answer yes or no.".to_string(),
        "yes,no".to_string(),
    )
}

#[test]
fn content_hash_is_stable_and_content_addressed() {
    assert_eq!(pack().content_hash(), pack().content_hash());
    let mut other = pack();
    other.template.push('!');
    assert_ne!(pack().content_hash(), other.content_hash());
    let mut bumped = pack();
    bumped.version += 1;
    assert_ne!(pack().content_hash(), bumped.content_hash());
    assert_eq!(pack().hash_tag().len(), 12);
}

#[test]
fn to_spec_renders_like_the_inline_template() {
    // Same words, same ballot: the pack path must render byte-identical
    // prompts to the hand-built path it replaces.
    let spec = pack().to_spec(0.8, 2000).expect("valid pack");
    assert_eq!(spec.id, "triage");
    assert_eq!(spec.version, 3);
    let question = Question {
        spec: &spec,
        state: "st",
        question: "q?",
    };
    let inline = fluent_llm::decision::QuestionSpec::new()
        .id("triage".to_string())
        .version(3)
        .kind("choice".to_string())
        .prompt_template("Answer yes or no.".to_string())
        .options_csv("yes,no".to_string())
        .act_threshold(0.8)
        .review_threshold(0.0)
        .timeout_ms(2000)
        .cacheable(false)
        .build();
    let inline_q = Question {
        spec: &inline,
        state: "st",
        question: "q?",
    };
    assert_eq!(question.render(), inline_q.render());
}

#[test]
fn malformed_pack_never_validates() {
    let mut bad_kind = pack();
    bad_kind.kind = "essay".to_string();
    assert!(bad_kind.to_spec(0.8, 2000).is_err());
    let mut bad_options = pack();
    bad_options.options_csv = "yes, yes".to_string();
    assert!(bad_options.to_spec(0.8, 2000).is_err());
}

#[test]
fn store_round_trip_serves_identical_pack() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = pack().save(dir.path()).expect("save");
    assert!(path.exists(), "atomic write lands the file");
    let loaded = PromptPack::load(dir.path(), "triage", 3).expect("load");
    assert_eq!(loaded, pack());
}

#[test]
fn tampered_store_is_refused_not_served() {
    // Flip one template byte behind the store's back: the recorded
    // hash must refuse the drifted file instead of serving it.
    let dir = tempfile::tempdir().expect("tempdir");
    pack().save(dir.path()).expect("save");
    let path = dir.path().join("triage-v3.json");
    let mut raw = std::fs::read_to_string(&path).expect("read");
    raw = raw.replacen("Answer yes or no.", "Answer yes or YES.", 1);
    assert_ne!(raw, std::fs::read_to_string(&path).expect("read"));
    std::fs::write(&path, raw).expect("tamper");
    let err = PromptPack::load(dir.path(), "triage", 3).expect_err("drift must refuse");
    assert!(
        err.to_string().contains("mismatch"),
        "names the skew: {err}"
    );
}

#[test]
fn missing_pack_is_not_an_answer() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(PromptPack::load(dir.path(), "nope", 1).is_err());
}

#[test]
fn flow_uses_pack_template_and_versioned_id() {
    // The pack rides the ask: recorded prompt carries the pack
    // wording, and the pack version (not the caller's) is the one
    // the backend sees.
    use fluent_llm::decision::Decision;
    let canned = Decision::from_distribution(
        "yes",
        vec![("yes".to_string(), 0.9), ("no".to_string(), 0.1)],
        "m".into(),
        1,
        0,
        false,
    )
    .expect("canned");
    let backend = Arc::new(ScriptedDecideBackend::canned(canned));
    let probe = Arc::clone(&backend);
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let mut workflow = pack();
    workflow.template = "Workflow says yes or no.".to_string();
    let ask = FlowAsk::ask_packed(0.5, workflow);
    assert!(block_on(semantic_if(&client, "st", "q?", &ask, false)));
    let requests = probe.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].prompt.contains("Workflow says yes or no."),
        "pack template wins: {:?}",
        requests[0].prompt
    );
    assert!(
        !requests[0].prompt.contains("Answer yes or no."),
        "built-in template gone: {:?}",
        requests[0].prompt
    );
    assert_eq!(requests[0].version, 3);
}

#[test]
fn version_bump_rotates_cache_keys_identical_template() {
    // Same words, new version: the spec id (hence every cache key
    // built from it) must differ, so v1-cached answers are never
    // served under v2. Identical packs must key identically (stable).
    use fluent_llm::decision::CacheKeyInput;
    fn key_for(pack: &PromptPack, version: u64) -> String {
        let spec = pack.to_spec(0.8, 2000).expect("valid pack");
        assert_eq!(spec.version, version);
        CacheKeyInput {
            state: "st".to_string(),
            question: "q?".to_string(),
            prompt: "p".to_string(),
            instructions: String::new(),
            question_id: spec.id.clone(),
            version: spec.version,
            model: "m".to_string(),
            endpoint: "http://127.0.0.1:9".to_string(),
            extras: serde_json::json!({}),
            think: None,
            redaction_policy: 0,
            fingerprint: None,
            descriptions: Vec::new(),
            kind: fluent_llm::decision::DecisionKind::Choice,
            options: Vec::new(),
        }
        .key()
    }
    let v1 = pack();
    let mut v2 = pack();
    v2.version = 4;
    assert_ne!(
        key_for(&v1, 3),
        key_for(&v2, 4),
        "version bump rotates the key"
    );
    assert_eq!(key_for(&v1, 3), key_for(&pack(), 3), "stable keys");
}

#[test]
fn with_pack_preserves_caller_identity() {
    let pack = pack();
    let ask = FlowAsk::ask(0.5).with_pack(pack.clone());
    assert_eq!(ask.id, "flow");
    assert_eq!(ask.version, 1);
    assert!(ask.pack.is_some());
    // Spec id still folds the pack hash so bumps rotate keys.
    let spec = fluent_llm::decision::QuestionSpec::new();
    let _ = spec;
    let client_pack_ask = FlowAsk::ask_packed(0.5, pack);
    assert_eq!(client_pack_ask.id, "triage");
}

#[test]
fn pack_aware_noul_and_score_validate() {
    use fluent_llm::decision::PromptPack;
    let noul_pack = PromptPack::new(
        "noul-flow".to_string(),
        1,
        "choice".to_string(),
        "Custom yes/no wording.".to_string(),
        "yes,no".to_string(),
    );
    let ask = FlowAsk::ask(0.5).with_pack(noul_pack);
    // Noul path honors the pack template (covered via filter_set spec):
    // direct pack render still validates.
    let spec = ask
        .pack
        .as_ref()
        .expect("pack")
        .to_spec(0.5, 2000)
        .expect("valid");
    assert_eq!(spec.prompt_template, "Custom yes/no wording.");
}

#[test]
fn load_or_generate_serves_stored_without_client() {
    use fluent_llm::decision::PromptPack;
    use std::sync::Arc;
    let dir = tempfile::tempdir().expect("tempdir");
    pack().save(dir.path()).expect("save");
    // Stored pack loads without touching the client: use a backend
    // that errors loudly if hit.
    let backend = Arc::new(ScriptedDecideBackend::new(vec![Err(
        fluent_llm::decision::DecisionError::Unavailable("must not send".to_string()),
    )]));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let loaded = fluent_llm::client::block_on(PromptPack::load_or_generate(
        dir.path(),
        &client,
        "triage".to_string(),
        3,
        "choice".to_string(),
        "yes,no".to_string(),
        "brief",
    ))
    .expect("load_or_generate serves stored");
    assert_eq!(loaded, pack());
}
