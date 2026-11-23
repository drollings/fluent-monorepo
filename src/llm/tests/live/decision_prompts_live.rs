//! Live prompt-pack generation: the generative model authors a template
//! once; the pack validates and stores it. Never merged into hermetic
//! paths — compiled only with the `live-ai` feature, `#[ignore]`d, and
//! skipping cleanly without the env contract.

use fluent_llm::client::{block_on, LlmClient};
use fluent_llm::decision::PromptPack;

fn live_env() -> Option<(String, String)> {
    let base = std::env::var("LLM_BASE_URL").ok()?;
    let model = std::env::var("LLM_MODEL").ok()?;
    Some((base, model))
}

#[test]
#[ignore = "live-AI: requires LLM_BASE_URL + LLM_MODEL; run via `make llm-test-live`"]
fn generate_authors_valid_pack_template() {
    let Some((base, model)) = live_env() else {
        eprintln!("LLM_BASE_URL/LLM_MODEL not set; skipping pack generation");
        return;
    };
    let client = LlmClient::new(&base, &model);
    let pack = block_on(PromptPack::generate(
        &client,
        "live-probe".to_string(),
        1,
        "choice".to_string(),
        "yes,no".to_string(),
        "Decide whether the evidence answers the question. Keep it short.",
    ))
    .expect("generation");
    assert!(!pack.template.is_empty(), "template authored: {pack:?}");
    // Generated output must still validate before any store or use.
    pack.to_spec(0.8, 2000).expect("generated pack validates");
}
