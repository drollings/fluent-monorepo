use super::*;

// Hermetic by construction: `127.0.0.1:1` is a refused (unreachable)
// loopback port, so the fallback test below can never fire real inference
// even if an Ollama server happens to listen on the default 11434.
const UNREACHABLE_API_URL: &str = "http://127.0.0.1:1/v1";

fn make_decomposer() -> LocalDecomposer {
    let config = DecomposerConfig::builder()
        .llm(
            LlmConfig::new()
                .api_url(UNREACHABLE_API_URL.into())
                .model("llama3".into())
                .build(),
        )
        .max_subtasks(5)
        .max_depth(2)
        .build();
    LocalDecomposer::new(config)
}

#[test]
fn test_decomposer_config_builder_round_trips_explicit_values() {
    // The builder carries explicitly set values through; the shipped
    // defaults themselves are not pinned here (no gate reads them).
    let config = DecomposerConfig::builder()
        .llm(
            LlmConfig::new()
                .api_url("http://localhost:11434/v1".into())
                .model("llama3".into())
                .build(),
        )
        .max_subtasks(7)
        .max_depth(3)
        .build();
    assert_eq!(config.max_subtasks, 7);
    assert_eq!(config.max_depth, 3);
}

#[test]
fn test_is_malformed_json_array() {
    assert!(is_malformed_json_array(""));
    assert!(is_malformed_json_array("hello"));
    assert!(!is_malformed_json_array("[\"a\"]"));
    assert!(!is_malformed_json_array("[ \"a\", \"b\" ]"));
}

#[test]
fn test_parse_json_array_valid() {
    let result = parse_json_array("[\"a\", \"b\", \"c\"]", 5).unwrap();
    assert_eq!(result, vec!["a", "b", "c"]);
}

#[test]
fn test_parse_json_array_with_limit() {
    let result = parse_json_array("[\"a\", \"b\", \"c\"]", 2).unwrap();
    assert_eq!(result, vec!["a", "b"]);
}

#[test]
fn test_parse_json_array_tolerates_fences_and_prose() {
    // Fenced plans parse (the strict path rejected them).
    let result = parse_json_array("```json\n[\"a\", \"b\"]\n```", 5).unwrap();
    assert_eq!(result, vec!["a", "b"]);
    // Prose-wrapped plans parse via first-value extraction.
    let result = parse_json_array("Here you go: [\"a\", \"b\"] hope it helps", 5).unwrap();
    assert_eq!(result, vec!["a", "b"]);
}

#[test]
fn test_parse_recovery_flags_pristine_vs_recovered() {
    // Direct JSON is pristine (skips every recovery step).
    let (tasks, recovery) = parse_json_array_with_recovery("[\"a\", \"b\"]", 5).unwrap();
    assert_eq!(tasks, vec!["a", "b"]);
    assert_eq!(recovery, JsonRecovery::Pristine);
    // Fenced and prose-wrapped inputs heal via the tolerant pipeline.
    let (_, recovery) = parse_json_array_with_recovery("```json\n[\"a\", \"b\"]\n```", 5).unwrap();
    assert_eq!(recovery, JsonRecovery::Recovered);
    let (_, recovery) = parse_json_array_with_recovery("Here: [\"a\", \"b\"] done", 5).unwrap();
    assert_eq!(recovery, JsonRecovery::Recovered);
}

#[test]
fn test_parse_json_array_invalid() {
    assert!(parse_json_array("not json", 5).is_err());
    assert!(parse_json_array("{}", 5).is_err());
}

#[test]
fn test_parse_json_array_empty() {
    assert!(parse_json_array("[]", 5).is_err());
}

#[test]
fn test_decomposer_fallback_on_malformed_response() {
    // The decomposer points at the refused loopback port 127.0.0.1:1, so
    // `chat_complete` fails immediately (no real inference) and `decompose`
    // must fall back gracefully to the whole task as a single subtask.
    let d = make_decomposer();
    let tasks = d.decompose("test task");
    assert_eq!(tasks, vec!["test task"]);
}

#[test]
fn test_coerce_plan_recovers_fenced_only() {
    // Production coercion is fenced-only: fenced LLM output becomes a plan,
    // bare prose-embedded arrays fall back to [task] (injection guard).
    assert_eq!(
        coerce_plan("t", "```json\n[\"a\", \"b\"]\n```", 5),
        vec!["a", "b"]
    );
    assert_eq!(
        coerce_plan(
            "t",
            "Here you go: ```json\n[\"a\", \"b\"]\n``` hope it helps",
            5
        ),
        vec!["a", "b"]
    );
    assert_eq!(
        coerce_plan("t", "Here you go: [\"a\", \"b\"] hope it helps", 5),
        vec!["t"]
    );
    assert_eq!(coerce_plan("t", "[\"a\", \"b\"]", 5), vec!["a", "b"]);
}

#[test]
fn test_parse_fenced_rejects_bare_prose() {
    // Generic tolerant parser still heals prose (used by rerankers etc.),
    // but the fenced decomposer path does not.
    assert!(parse_json_array_fenced("Here: [\"a\", \"b\"] done", 5).is_err());
    let (tasks, recovery) = parse_json_array_fenced("```json\n[\"a\", \"b\"]\n```", 5).unwrap();
    assert_eq!(tasks, vec!["a", "b"]);
    assert_eq!(recovery, JsonRecovery::Recovered);
    let (tasks, recovery) = parse_json_array_fenced("[\"a\", \"b\"]", 5).unwrap();
    assert_eq!(tasks, vec!["a", "b"]);
    assert_eq!(recovery, JsonRecovery::Pristine);
}

#[test]
fn test_coerce_plan_rejects_non_arrays_and_truncates() {
    // Non-arrays, empty arrays, and non-string entries fall back to [task].
    assert_eq!(coerce_plan("t", "hello", 5), vec!["t"]);
    assert_eq!(coerce_plan("t", "{}", 5), vec!["t"]);
    assert_eq!(coerce_plan("t", "[]", 5), vec!["t"]);
    assert_eq!(coerce_plan("t", "[1, 2]", 5), vec!["t"]);
    // Recovery still respects max_subtasks.
    assert_eq!(
        coerce_plan("t", "```json\n[\"a\", \"b\", \"c\"]\n```", 2),
        vec!["a", "b"]
    );
}
