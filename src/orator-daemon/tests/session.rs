//! Session factory tests: lifecycle, Say/Ask over stubs, interrupt
//! abort, unknown ids fail closed.

use orator::LlmSession as _;

use crate::voice::VoiceOwner;

fn one_f32() -> String {
    use base64::prelude::*;
    BASE64_STANDARD.encode(2.5f32.to_le_bytes())
}

#[test]
fn start_list_stop_lifecycle() {
    let owner = VoiceOwner::disabled();
    assert!(owner.list_sessions().is_empty(), "expected empty");
    let first = owner.start_session("assistant").expect("start");
    let second = owner.start_session("dictation").expect("start");
    assert_ne!(first, second);
    let mut listed = owner.list_sessions();
    listed.sort();
    assert_eq!(listed.len(), 2);
    assert_eq!(owner.session_count(), 2);
    owner.stop_session(&first).expect("stop");
    assert_eq!(owner.list_sessions(), vec![second.clone()]);
    owner.stop_session(&second).expect("stop");
    assert!(owner.list_sessions().is_empty(), "expected empty");
    owner.shutdown();
}

#[test]
fn unknown_session_is_named() {
    let owner = VoiceOwner::disabled();
    let error = owner.stop_session("s999").expect_err("unknown must fail");
    assert!(error.to_string().contains("s999"), "names the id: {error}");
    let error = owner
        .interrupt_session("s999")
        .expect_err("unknown must fail");
    assert!(error.to_string().contains("s999"), "names the id: {error}");
    let error = owner
        .say_blocking("", None)
        .expect_err("empty text must fail");
    assert!(
        error.to_string().contains("nothing to speak"),
        "names the reason: {error}"
    );
    let error = owner
        .ask_blocking("", None)
        .expect_err("empty question must fail");
    assert!(
        error.to_string().contains("nothing to ask"),
        "names the reason: {error}"
    );
    owner.shutdown();
}

#[test]
fn interrupt_rearms_for_the_next_turn() {
    let owner = VoiceOwner::disabled();
    let id = owner.start_session("assistant").expect("start");
    owner.interrupt_session(&id).expect("interrupt");
    // The session survives the interrupt and still lists.
    assert_eq!(owner.list_sessions(), vec![id.clone()]);
    owner.stop_session(&id).expect("stop");
    owner.shutdown();
}

#[test]
fn stop_without_id_needs_exactly_one_session() {
    let owner = VoiceOwner::disabled();
    owner
        .stop_session("")
        .expect_err("empty with none live must fail");
    let first = owner.start_session("assistant").expect("start");
    owner.stop_session("").expect("single live session stops");
    assert!(owner.list_sessions().is_empty(), "expected empty");
    let _ = owner.start_session("assistant").expect("start");
    let _ = owner.start_session("assistant").expect("start");
    owner
        .stop_session("")
        .expect_err("ambiguous without id must fail");
    let _ = first;
    owner.shutdown();
}

#[test]
fn say_against_scripted_audio_server() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).body(format!(
            "data: {{\"choices\":[{{\"delta\":{{\"audio_chunk\":{{\"data\":\"{}\"}}}}}}]}}\n\
             data: [DONE]\n",
            one_f32()
        ));
    });
    let owner = VoiceOwner::disabled();
    let (samples, rate) = owner
        .say_via(&server.base_url(), "hello", None)
        .expect("scripted speak runs");
    assert_eq!(samples.len(), 1);
    assert_eq!(rate, orator_voice::s2s::AUDIO_OUT_RATE);
    owner.shutdown();
}

#[test]
fn say_reports_text_only_as_backend() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).body(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\
             data: [DONE]\n",
        );
    });
    let owner = VoiceOwner::disabled();
    let error = owner
        .say_via(&server.base_url(), "hello", None)
        .expect_err("text-only must not voice");
    assert!(
        error.to_string().contains("no audio"),
        "task-value drives fallback: {error}"
    );
    owner.shutdown();
}

#[test]
fn ask_against_scripted_llm_queue_fixture() {
    use fluent_llm::protocol::{LlmError as FluentError, LlmQueueConfig, LlmRequestQueue, LlmTask};
    use std::sync::Arc;
    common_core::runtime::block_on_shared(async {
        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        let queue = Arc::new(LlmRequestQueue::new(
            fluent_concurrency::tokio_runtime(),
            &LlmQueueConfig {
                worker_count: 2,
                queue_capacity: 64,
            },
            {
                let recorded = Arc::clone(&recorded);
                move |task: LlmTask| {
                    let recorded = Arc::clone(&recorded);
                    async move {
                        let text = task
                            .messages
                            .iter()
                            .map(|message| message.content.as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
                        common_core::sync::lock(&recorded).push(text);
                        Ok::<String, FluentError>("scripted reply".to_string())
                    }
                }
            },
        ));
        let mut session = orator_agent::llm::HttpSession::with_queue(
            queue,
            orator_agent::llm::SessionConfig {
                endpoint_base: "http://127.0.0.1:9".to_string(),
                model: "session-test".to_string(),
                ctx_tokens: 8192,
                n_batch: 512,
                system_prompt: "You are terse.".to_string(),
            },
        );
        session.push_text("what time is it");
        let out = session
            .step(&mut orator::Sampler::default())
            .expect("scripted ask runs");
        assert_eq!(out.delta, "scripted reply");
        let requests = common_core::sync::lock(&recorded);
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("what time is it"));
    });
}

#[test]
fn meeting_start_builds_its_pipeline() {
    let owner = VoiceOwner::disabled();
    let id = owner.start_session("meeting").expect("meeting starts");
    assert!(owner.list_sessions().contains(&id));
    owner.stop_session(&id).expect("stop");
    owner.shutdown();
}

#[test]
fn toggle_dictation_stops_only_dictation_kinds() {
    let owner = VoiceOwner::disabled();
    let assistant = owner.start_session("assistant").expect("assistant");
    let dictation = owner.start_session("dictation").expect("dictation");
    let meeting = owner.start_session("meeting").expect("meeting");
    let (active, _) = owner.toggle_dictation(Some(false));
    assert!(!active);
    let remaining = owner.list_sessions();
    assert!(
        remaining.contains(&assistant),
        "assistant survives: {remaining:?}"
    );
    assert!(
        remaining.contains(&meeting),
        "meeting survives: {remaining:?}"
    );
    assert!(
        !remaining.contains(&dictation),
        "dictation stops: {remaining:?}"
    );
    owner.shutdown();
}

#[test]
fn toggle_dictation_enable_starts_dictation() {
    let owner = VoiceOwner::disabled();
    let (active, session) = owner.toggle_dictation(Some(true));
    assert!(active);
    let id = session.expect("session id");
    assert!(owner.list_sessions().contains(&id));
    owner.shutdown();
}

#[test]
fn transcribe_against_scripted_audio_server() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).body(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello there\"}}]}\n\
             data: [DONE]\n",
        );
    });
    let owner = VoiceOwner::disabled();
    let text = owner
        .transcribe_via(&server.base_url(), &[0.5; 1600], None)
        .expect("scripted transcribe runs");
    assert_eq!(text, "hello there");
    owner.shutdown();
}

#[test]
fn transcribe_silence_is_empty_not_a_failure() {
    let owner = VoiceOwner::disabled();
    let text = owner
        .transcribe_blocking(&[0.0; 1600], None)
        .expect("silence transcribes");
    assert_eq!(text, "");
    owner.shutdown();
}

#[test]
fn transcribe_over_bound_refuses_before_inference() {
    let owner = VoiceOwner::disabled();
    let error = owner
        .transcribe_blocking(&vec![0.5; crate::voice::MAX_TRANSCRIBE_SAMPLES + 1], None)
        .expect_err("over-bound refuses");
    assert!(
        error.to_string().contains("exceeds the single-frame bound"),
        "{error}"
    );
    owner.shutdown();
}

#[test]
fn ask_with_session_builds_context_across_turns() {
    fn chat_reply(text: &str) -> String {
        serde_json::json!({ "choices": [{ "message": { "content": text } }] }).to_string()
    }
    // HttpSession fronts a process-wide queue whose workers spawn on
    // first use: seed it inside a runtime before the sync `ask_via`
    // path touches it (production always has one; tests do not).
    common_core::runtime::block_on_shared(async {
        let _seed = orator_agent::llm::HttpSession::open("http://127.0.0.1:1", "m", 8192, 512);
    });
    let server = httpmock::MockServer::start();
    let mut first = server.mock(|when, then| {
        when.method("POST").path("/chat/completions");
        then.status(200).body(chat_reply("reply-one"));
    });
    let owner = VoiceOwner::disabled();
    let id = owner.start_session("assistant").expect("start");
    let reply = owner
        .ask_via(
            &server.base_url(),
            "m",
            8192,
            512,
            "question-one",
            Some(&id),
        )
        .expect("first turn runs");
    assert_eq!(reply, "reply-one");
    assert_eq!(first.hits(), 1);
    first.delete();
    // The second turn must carry the first reply as context: the only
    // mock requires it in the request body.
    let mut second = server.mock(|when, then| {
        when.method("POST")
            .path("/chat/completions")
            .body_contains("reply-one");
        then.status(200).body(chat_reply("reply-two"));
    });
    let reply = owner
        .ask_via(
            &server.base_url(),
            "m",
            8192,
            512,
            "question-two",
            Some(&id),
        )
        .expect("second turn carries history");
    assert_eq!(reply, "reply-two");
    assert_eq!(second.hits(), 1);
    // History is text-only and dies with the session: after stop the
    // same id carries no context, so a mock requiring the old reply
    // in the body no longer matches (terminal Backend, never a
    // fabricated answer).
    owner.stop_session(&id).expect("stop");
    second.delete();
    let historical = server.mock(|when, then| {
        when.method("POST")
            .path("/chat/completions")
            .body_contains("reply-one");
        then.status(200).body(chat_reply("stale"));
    });
    let error = owner
        .ask_via(
            &server.base_url(),
            "m",
            8192,
            512,
            "question-three",
            Some(&id),
        )
        .expect_err("dropped history matches nothing");
    assert!(
        matches!(error, crate::voice::VoiceError::Backend(_)),
        "history-free prompt misses the mock: {error}"
    );
    assert_eq!(historical.hits(), 0);
    owner.shutdown();
}

#[test]
fn ask_without_session_stays_stateless() {
    fn chat_reply(text: &str) -> String {
        serde_json::json!({ "choices": [{ "message": { "content": text } }] }).to_string()
    }
    common_core::runtime::block_on_shared(async {
        let _seed = orator_agent::llm::HttpSession::open("http://127.0.0.1:1", "m", 8192, 512);
    });
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/chat/completions");
        then.status(200).body(chat_reply("stateless"));
    });
    let owner = VoiceOwner::disabled();
    for _ in 0..2 {
        let reply = owner
            .ask_via(&server.base_url(), "m", 8192, 512, "ping", None)
            .expect("stateless turn runs");
        assert_eq!(reply, "stateless");
    }
    owner.shutdown();
}

/// Role-head voice: a TTS head loaded on the endpoint voices
/// instead of the voice-model leaf (router `/tts` selects it).
#[test]
fn say_via_prefers_a_loaded_tts_head_over_the_leaf() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("GET").path("/v1/models");
        then.status(200).json_body(serde_json::json!({
            "data": [{"id": "role-voice", "status": {"value": "loaded"}}],
        }));
    });
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).body(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\
             data: [DONE]\n",
        );
    });
    let wav = orator_audio::encode_wav_mono(&[0.0, 1.0, -1.0], orator_voice::s2s::AUDIO_OUT_RATE);
    let tts = server.mock(|when, then| {
        when.method("POST").path("/tts").body_contains("role-voice");
        then.status(200)
            .header("content-type", "audio/wav")
            .body(wav);
    });
    let mut config = orator::OratorConfig::default();
    config.roles.tts.models = vec!["role-voice".to_string()];
    let owner = VoiceOwner::new(&config);
    let (samples, rate) = owner
        .say_via(&server.base_url(), "hello", None)
        .expect("head voices");
    assert_eq!(samples, vec![0.0, 1.0, -1.0]);
    assert_eq!(rate, orator_voice::s2s::AUDIO_OUT_RATE);
    assert_eq!(tts.hits(), 1, "the head voiced, not the leaf");
    owner.shutdown();
}

/// Role-head transcription: an ASR head loaded on the endpoint
/// decodes instead of the voice-model leaf.
#[test]
fn transcribe_via_prefers_a_loaded_asr_head_over_the_leaf() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("GET").path("/v1/models");
        then.status(200).json_body(serde_json::json!({
            "data": [{"id": "role-asr", "status": {"value": "loaded"}}],
        }));
    });
    let turns = server.mock(|when, then| {
        when.method("POST")
            .path("/v1/chat/completions")
            .body_contains("role-asr");
        then.status(200).body(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\
             data: [DONE]\n",
        );
    });
    let mut config = orator::OratorConfig::default();
    config.roles.asr.models = vec!["role-asr".to_string()];
    let owner = VoiceOwner::new(&config);
    let samples: Vec<f32> = (0..16_000)
        .map(|index| {
            let time = index as f32 / 16_000.0;
            0.35 * (2.0 * std::f32::consts::PI * 150.0 * time).sin()
                + 0.35 * (2.0 * std::f32::consts::PI * 300.0 * time).sin()
        })
        .collect();
    let text = owner
        .transcribe_via(&server.base_url(), &samples, None)
        .expect("head decodes");
    assert_eq!(text, "hello");
    assert_eq!(turns.hits(), 1, "the head decoded, not the leaf");
    owner.shutdown();
}

/// Chat authority: the daemon asks with the `roles.chat` head, not
/// the `llm.model` leaf — otherwise every ask turn loads a model no
/// label names and no role configured.
#[test]
fn ask_blocking_serves_the_chat_head_not_the_leaf() {
    fn chat_reply(text: &str) -> String {
        serde_json::json!({ "choices": [{ "message": { "content": text } }] }).to_string()
    }
    common_core::runtime::block_on_shared(async {
        let _seed = orator_agent::llm::HttpSession::open("http://127.0.0.1:1", "m", 8192, 512);
    });
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("GET").path("/models");
        then.status(200).json_body(serde_json::json!({
            "data": [{"id": "chat-head"}],
        }));
    });
    let turns = server.mock(|when, then| {
        when.method("POST")
            .path("/chat/completions")
            .body_contains("chat-head");
        then.status(200).body(chat_reply("head-reply"));
    });
    let mut config = orator::OratorConfig::default();
    config.llm.endpoint = server.base_url().trim_start_matches("http://").to_string();
    config.llm.model = "leaf-model".to_string();
    config.roles.chat.models = vec!["chat-head".to_string()];
    let owner = VoiceOwner::new(&config);
    let reply = owner.ask_blocking("hi", None).expect("head answers");
    assert_eq!(reply, "head-reply");
    assert_eq!(turns.hits(), 1, "the head answered, not the leaf");
    owner.shutdown();
}

/// Voice fallback serves the voice model: with the LLM endpoint
/// down, the ensured voice server answers for `s2s.model` — asking
/// it for the chat tag would 400, so the head stays on the LLM leg.
#[test]
fn ask_blocking_falls_back_to_the_voice_model_when_the_llm_endpoint_is_down() {
    fn chat_reply(text: &str) -> String {
        serde_json::json!({ "choices": [{ "message": { "content": text } }] }).to_string()
    }
    common_core::runtime::block_on_shared(async {
        let _seed = orator_agent::llm::HttpSession::open("http://127.0.0.1:1", "m", 8192, 512);
    });
    let voice = httpmock::MockServer::start();
    voice.mock(|when, then| {
        when.method("GET").path("/models");
        then.status(200).json_body(serde_json::json!({
            "data": [{"id": "voice-model"}],
        }));
    });
    let turns = voice.mock(|when, then| {
        when.method("POST")
            .path("/chat/completions")
            .body_contains("voice-model");
        then.status(200).body(chat_reply("voice-reply"));
    });
    let mut config = orator::OratorConfig::default();
    config.llm.endpoint = "127.0.0.1:1".to_string();
    config.llm.model = "leaf-model".to_string();
    config.roles.chat.models = vec!["chat-head".to_string()];
    config.s2s.endpoint = voice.base_url();
    config.s2s.model = "voice-model".to_string();
    let owner = VoiceOwner::new(&config);
    // The voice fallback holds the turn on `/health` (a reactor-only
    // wait), so the call runs inside the shared runtime; everything
    // else in the branch is runtime-agnostic like production.
    let reply = common_core::runtime::block_on_shared(async { owner.ask_blocking("hi", None) })
        .expect("voice fallback answers");
    assert_eq!(reply, "voice-reply");
    assert_eq!(turns.hits(), 1, "the voice model answered");
    owner.shutdown();
}

#[test]
fn stop_drops_the_entry_and_second_stop_fails_closed() {
    let owner = VoiceOwner::disabled();
    let id = owner.start_session("assistant").expect("start");
    owner
        .stop_session(&id)
        .expect("stop fires its abort and drops the entry");
    assert!(owner.list_sessions().is_empty(), "expected empty");
    let error = owner
        .stop_session(&id)
        .expect_err("dropped sessions stay unknown");
    assert!(error.to_string().contains(&id), "names the id: {error}");
    owner.shutdown();
}
