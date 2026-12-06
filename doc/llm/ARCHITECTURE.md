# fluent-llm — Architecture

`forbid(unsafe_code)`. Crate `fluent-llm` (`src/llm/`). Boundary guard:
`tests/no_domain_imports.rs` forbids imports of router/coral/guidance/types/
fluent-dag/db/concept/rdf/spacy/vector-search/wasm_ipc (plus self-import `fluent_llm`). Live-AI tests are `#[ignore]` +
`live-ai`-gated (`tests/live.rs`); hermetic suite never dials real endpoints. `fluent-llm` has zero `fluent-dag` dependency: the ladder walks a fixed rung array directly.

Consumers: `router`, `coral`, `knowledge`, `guidance`, `orator-*`,
`fluent-onnx`, `spacy-rs` (see workspace `Cargo.toml` dependents).
`router/src/telemetry.rs` is a thin re-export of this crate's telemetry;
`coral/src/packer.rs` re-exports `ContextPacker`.

Shared-library composition rule: generic retry/hash/eviction/calibration/
orchestration come from `common-core`, `fluent-wvr`, `fluent-concurrency`.
This crate owns LLM policy and vocabulary only (`tokens` lives here, not in
`common-core`, by documented policy).

## Module index

### Transport core

- `protocol.rs` — Owned protocol + queue vocabulary (M11 canonical home;
  `fluent-concurrency::llm_queue` shims deleted). `LlmError`
  (`Api/Http/NoResponse/RateLimited/QueueFull`) + `is_retryable` (`Http`/`RateLimited` only) + `From<reqwest::Error>`;
  `ChatMessage` (bon builder, `role_enum/with_role`); `LlmConfig` (bon builder:
  `api_url/model/think/timeout: Duration/extra_body_params/debug/show_prompts` (wire JSON key stays `timeout_ms`);
  `LlmTask`, `LlmQueueConfig` (default 1 worker/100 cap), `LlmRequestQueue`
  (thin `ResultPool` wrapper: `new/worker_count/submit/submit_with_abort`).
  Re-exported at crate root so `use fluent_llm::LlmConfig` keeps working.
- `client.rs` — Primary caller entry point. `ChatBackend` trait
  (`chat_complete/chat_complete_with_extras`); `LlmClient` (facade over
  `chat: ChatTransport` + `decider: Decider`, both halves sharing one
  `Arc<ClientCore>` endpoint/model/config allocation so chat and decide
  cannot drift; `LlmClient::model()/config()` read the decide half;
  constructors `new/deciding/deciding_with_transport/with_config/
  with_queue_and_config` keep their signatures, `decider.decide_backend`
  stays directly mutable);
  `chat_complete_async/chat_complete_with_extras_async` + sync twins via
  `block_on`; `decide_async/decide_prompt/decide_request/
  decide_batch_requests/probe_decision_support`). `ChatTransport` and
  `Decider` expose `api_base()/model()/config()` accessors over the
  shared core. Free functions:
  `block_on`, `chat_complete_http_async/chat_complete_http`.
  Transport internals live in `client/transport.rs` (`post_chat_json_async`,
  `chat_complete_http_inner_async`, `merge_extra_params` — all `pub(crate)`);
  output-shaping heuristics in `client/heuristics.rs` (`model_name`,
  `strip_preamble/is_malformed_response/extract_comment_tag/
  is_blank_or_plausible`); every path re-exports through `client::`.
- `openai.rs` — Single wire-format owner (M12): `apply_params` (merges
  `extra_body_params`, ignores `model/messages/stream`); `build_openai_chat_body`;
  `parse_openai_stream_delta` + `OpenAiDelta`; `normalize_request/
  messages_to_json/normalize_response/normalize_response_with_id/
  error_response/model_ids`; re-exports `sse::drain_sse_lines`.
- `llm_queue.rs` — Default transport binding. `default_handler` (builds the
  `Fn(LlmTask) -> BoxFuture<Result<String,LlmError>>` over
  `client::chat_complete_http_async`); `build_default_queue(runtime, config)`.
- `http_class.rs` — `HttpClass` (`HardReject/TransientFailure/
  EscalationRequired/UpstreamFailure`) + `from_status/is_retryable`;
  re-exports `common_core::telemetry::FailureClass` (single definition);
  `classify_http_status`, `From<HttpClass> for FailureClass`.
- `sse.rs` — `drain_sse_lines(buffer, chunk)`: deferred-UTF8 SSE line drainer
  (moved in as owner; no deps).
- `url.rs` — Endpoint hygiene. `UrlError`; `is_local_host/is_private_ip/
  extract_host[_and_port]` (bracket-aware; the authority is delimited
  before `/`, `?`, `#` and userinfo strips inside it only, so `@` in a
  path never spoofs loopback; unclosed brackets fail closed)
  `validate_https_or_local_http/ chat_completions_url/derive_embeddings_url/
  systemone_url/embeddings_url`; `HostEquivalence` (`LOCAL_SSRF` treats
  any `127.` prefix as loopback; `EXACT_LOOPBACK` does not) +
  `hosts_equivalent_with`; `HostPolicy::{DecisionBoundary, Transport}`
  (the boundary folds case, strips brackets, and covers the documented
  `127/8` range). Dual classes are deliberate (DNS-spoof note);
  `decision/transport` reuses `HostPolicy` instead of forking parsing.

### Embedding plane

- `embeddings.rs` — `EmbeddingProvider` trait (`name/dimensions/embed/
  embed_batch` + async defaults + `embed_batch_with_truncation`);
  `BatchEmbedding` (`flat/count/dims`, `vector` panicking vs `try_vector`
  checked); `validate_embed_batch/check_embed_batch_output/block_on_provider`;
  `NoopEmbedding` (dims-0 sentinel), `OllamaEmbedding`
  (`with_client/embed_raw`), `OpenAiEmbedding` (`with_client`,
  `builder()` → `OpenAiEmbeddingConfig` (optional key, chunked
  `max_batch_size`, `probe_dimensions_async`), plus private
  `request_body`/`embeddings_url`), `CachedEmbeddingProvider<T>`
  (`new/new_with_limit/with_adapter/adapter`; dedup+shard cache fan-out);
  `do_http_post_async/do_http_post/parse_float_array` (private helpers) +
  `parse_ollama_response[_batch]/parse_openai_response[_batch]/
  create_embedding_provider`. Ollama bodies share ollama_body/ollama_url; OpenAI shares request_body/embeddings_url.
- `remote.rs` — Remote OpenAI-compatible text/VL embeddings behind
  `EmbeddingProvider`: `RemoteTextOptions` (api_key/endpoint/extra_headers/
  timeout: Option<Duration>); `RemoteImageFormat` + `parse`; `EmbedContent`
  (`Text/Image` + `image`); `RemoteEmbedResult`;
  `RemoteTextEmbedding::new(reference, options)` (one struct for all
  remote text models — the catalog reference selects model id,
  dimensions, batch/token limits, and default endpoint) with
  `embed_texts/max_batch_size/max_input_tokens/endpoint/dimension`;
  `RemoteVlEmbedding::new(reference, options)` (`embed_contents`);
  internals `RemoteTextCore/RemoteTextSpec/RemoteVlSpec/
  resolve_remote_config/parse_text_vectors/read_provider_error/
  retry_after_ms/validate_vl_contents/base64_encode` + remote_shared_parts (one client/headers home).
- `catalog.rs` — Static single source of truth. `EmbeddingBackend`
  (`LlamaCpp/Model2Vec/TransformersJs/Remote`); `ArtifactMirror/
  ArtifactSources/PinnedArtifact/CatalogEntry` (sparse per-backend fields; always reference/backend/model/dimension/metric/artifacts/batch); `EMBEDDING_MODEL_CATALOG` (14 rows),
  `DEFAULT_REMOTE_TEXT_EMBEDDING_ENDPOINT/
  DEFAULT_REMOTE_VL_EMBEDDING_ENDPOINT/DEFAULT_LOCAL_EMBEDDING`;
  `list_embedding_models/get_embedding_model_catalog_entry`.
- `resolution.rs` — Precedence chain `explicit > existing > env > global >
  fallback`. `EMBEDDING_ENVIRONMENT_VARIABLE`; `ResolveEmbeddingReferenceOptions`
  (env injectable as map for hermetic tests); `resolve_embedding_reference`;
  unknown env value is a hard error.
- `factory.rs` — `CreateModelOptions` (api_key/endpoint/model_cache_dir/
  device/timeout: Option<Duration>/extra_headers); `create_embedding_model(reference,
  options)` (two arms return `BackendNotWired`: `Model2Vec`,
  `TransformersJs`); `EmbeddingIdentity`; `RebuildField/RebuildMismatch`;
  `require_compatible_embedding` (model/endpoint drift check).
- `gguf.rs` — Local GGUF path (~1000 lines). Enums `Device` (`Auto/Cpu/
  Metal/Vulkan/Cuda`) + `parse`, `GpuSelection`, `EmbedPurpose
  (Document/Query)`, `GgufFormat (EmbeddingGemma/Qwen3)`; `GgufContextOptions/
  GgufModelSpec` (`TryFrom<&CatalogEntry>`) `/GgufArtifactRequest/
  GgufResolvedArtifacts/GgufModelOptions/GgufEmbedResult/GgufDependencies/
  ProductionGgufResolver/UnboundGgufRuntime`; seams `GgufEmbeddingContext/
  GgufModel/GgufLlamaInstance/GgufRuntimeModule/GgufRuntimeLoader/
  GgufArtifactResolver`; `GgufEmbedding` (`new/with_parallelism_override/prepare/embed_texts/dispose` + `EmbeddingProvider` impl). Single `Mutex<LoadedState>` serializes embeds (singleflight); state-machine misses are typed RequestFailed with debug_assert, never expect; GPU→CPU fallback at three layers.
- `decomposer.rs` — `Decomposer` trait (`decompose`); `DecomposerConfig
  (llm/max_subtasks/max_depth)`; `LocalDecomposer` (`new/decompose_into`;
  LLM JSON-array plan, fallback `[task]`). Uses strict `from_str` array
  parsing rather than tolerant `parse::parse_typed` — brittle to fences/prose.

### ONNX / runtime plane

- `onnx_config.rs` — `OnnxTask` (7 variants) + `expected_architecture_families/
  required_outputs`; `Quant (Fp32/Fp16/Q8/Q4/Fp8)` + `suggested_for/is_fp32`;
  `LlmIo` (15 fields, bon builder); `AnnotationHeads/AnnotationLabels`
  (`load`); `ResidencyPolicy (Always/Unloadable)`; `OnnxConfig` (17 fields:
  `policy/resolved_tokenizer_path/config_json_path/resolve_model_file/
  validate`); `OnnxRole (Encoder/Pii/Router/Policy/Colbert/Llm)` +
  `task/registry_key/suggested_quantization/all`; `OnnxInstanceProfile
  (apply_max_ctx)`; `OnnxRoleConfig (to_onnx_config; `timeout/idle_timeout: Duration`, serde `*_ms` keys); `OnnxFleetConfig
  (is_empty/iter/get/has)`. `OnnxRole::task/from_task` 1:1 with `OnnxTask`.
- `onnx_session.rs` — ort-free registry + injectable loader. `SessionHandle`
  (`new/downcast_ref/downcast_arc` over `Arc<dyn Any>`);
  `SessionLoader` trait (`load`); `OrtSessionRegistry` (`new/register/
  register_with_policy/register_with_lifecycle/ensure_loaded/session/config/
  policy/is_pinned/sleep_idle_seconds/touch/last_used_of/resident_bytes/
  release/unloadable_keys/residency_report/is_registered/refuses_unload/
  model_keys/len/is_empty`); `ResidencyReportEntry`.
- `onnx_error.rs` — `OrtError` vocabulary only (`ModelFileNotFound/ConfigRead/
  ConfigParse/TaskMismatch/OutputMismatch/SessionLoad/SessionRun/
  Tokenization/Other` + `tokenization`).
- `backend.rs` — Backend-component contract (~590 lines, intentionally broad).
  `BackendCaps` (5 bools) + `chat_with_contexts`; `Readiness`;
  `ContextProfile`; `DEFAULT_CONTEXT_GROUP`; `WellKnownBackend (Llama/Onnx)`;
  `BackendLoader (load/probe_ready)`; `BackendError`; `InferenceBackend:
  WvrComponent` (`backend_id/model_keys/weights/chat_backend/
  embed_provider/capabilities/readiness`); `NamedContexts: InferenceBackend
  (ensure_context)`; `InferenceRegistry` (`register` panics on dup/
  `unregister/get/backend_ids/route_chat/route_embed/len/is_empty`,
  backed by `common_core::registry::KeyedRegistry`); `InferenceCapability`;
  neutral consumer types `PiiSpan/PiiError/PiiSpanDetector/
  RegexPiiDetector/ResidualKind/Residual/OverlayContribution/OverlayError/
  ResidualOverlay/RouteLabel/EntityLinkScorer`. Fallback walks compose
  `fluent_wvr::ladder::first_accept_in_order_sync`.
- `runtime.rs` — Residency engine (~990 lines). `LlmRuntime (Llama/Onnx)`;
  `EvictionPolicy (FootprintColdness/LruLargest)` + `pool`;
  `MemoryPool (Vram/Ram)`; `LlmRuntimeError`; `ResidencyState
  (Loaded/Sleeping/Unloaded)`; `LlmResidencyRow` (14 fields);
  `SnapshotMeta`; `LlmWeights` (17-method wide interface:
  `model_key/weights_bytes/pinned/refuse_unload/is_loaded/
  sleep_idle_seconds/ensure_loaded/unload/touch/last_used/in_flight/
  residency_rows/context/ensure_context/eviction_policy/expire_resume/
  evict_weights`); `LlmContext` (14 methods incl. `resize/destroy/kv_cache/
  evict`); `LlmKVCache (save/restore/list/delete)`; `LlmResidencyEngine`
  (`new/new_with_clock/with_admission_budget/residency_cycle/make_room_for/
  start` over `fluent_wvr::runtime::WvrRuntime`). Four-phase cycle
  (expire → idle-release → per-pool evict → unload-empty) composes
  `common_core::cache::{eviction_order, evict_until_fit}` and
  `retry::capped_backoff_ms`. Typed LastUsed (LlamaSecs/OnnxMs/Never); raw i64 kept for serde.

### Decision stack (`decision/`)

Facade `decision/mod.rs` re-exports all submodules.

- `decision/types.rs` — Pure policy core. `DecisionKind (Choice/Score/Noul)` + `parse -> Result<_, UnknownDecisionKind>`;
  `Decision (label/distribution/confidence/margin/certainty/degraded/question_id)` +
  `from_distribution` (top-1/top-2 math) + `normalized_inverse_entropy`
  (JEV dual readout: `confidence` for decider clients, `certainty` for
  reflex clients); `DecisionError
  (Unavailable/Rejected/Decode)` + `is_unavailable/is_retryable` (maps
  `LlmError::is_retryable`); `ThresholdSet (act/review)` + `validate -> Result<(), ThresholdError>` (`OutOfRange`/`BadOrder`);
  `Verdict (Act/Review/Escalate)`; `decide_verdict/decide_score_verdict/
  decide_noul_verdict/noul_p_yes/score_moment/ScoreMoment` (degraded caps
  `Act→Review`).
- `decision/backend.rs` — `DecisionOption`; `DecideRequest` (owned `'static`,
  `timeout: Duration`, `question_id` decision-point identity,
  `instructions` native wire text, `redacted_policy: Option<u64>` carrying
  the scrubbing policy id — never a bare `bool`);
  `BatchFuture`; `DecideBackend` trait (`decide/decide_batch`, default batch
  is sequential fan-out — override for speed, `probe` for capability
  (`Unreachable` maps to `Err(Unavailable)`, never hijack-positive));
  `ScriptedDecideBackend` (hermetic double, errors on exhaustion). A batch whose output length does
  not match the request count fails every sent request closed, never panics.
- `decision/transport.rs` — Safety rails. `RedactHook/AuditSink` (`Arc<dyn
  Fn>`); `anonymize_hook`; `DecisionProbe (logprobs/top_entries/
  reasoning_hijack)` + `read/degrades_to_text`; `DecisionAudit/
  PreparedPrompt` (redacted prompt text + audit flag); `DecisionTransport` (`local_only/
  with_allow_remote/with_redact/with_audit/redact_text/prepare/
  prepare_prescrubbed/policy_id/
  validate_ballot_stability/check_endpoint`, localhost-only by default
  (`DecisionBoundary`: case-folded `localhost`, exact `127.0.0.1`/`::1`
  plus the documented `127/8` range); labels must be invariant under the
  configured hook or the request is refused). `redact_request` scrubs
  every wire text field including `instructions` and stamps
  `redacted_policy`; `Decider` skips re-scrubbing policy-stamped requests
  (single-pass redaction for non-idempotent hooks). Host parsing delegates to
  `crate::url` (`extract_host`, `HostPolicy`) — no second parser.
- `decision/cache.rs` — `CacheKeyInput` + `key` (framed `blake3_hex`; binds
  wire state/question/prompt/instructions, options/descriptions/kind, endpoint (backend
  `cache_identity` when set, else base URL)/model, extras, think, redaction
  policy, and caller fingerprint);
  `DecisionCache
  (get_or_decide/get/insert/len/is_empty/capacity)` composing
  `fluent_concurrency::cache::Singleflight<String>` with the `CacheBackend`
  as the single value store (no second table; `set`/eviction can never
  desync); caches only `Ok && !degraded`.
- `decision/ladder.rs` — Single canonical walk: `decide(inputs, model)`
  over a fixed five-rung array (sanitize → rule → cache → model →
  fallback) via `fluent_wvr::ladder::first_accept_in_order`
  (`Unavailable` skips, `Rejected`/`Decode` terminal, degraded never cached;
  the sanitize rung is an inline `transport.prepare` feeding the model
  factory, never a component). Private `LadderRung` + `send_model` hold
  the shared breaker/cache/record semantics.
  `decide_batch_with_ladder` (batched: explicit per-row keys — `question_id`
  stays the calibration-point name, never a cache key — per-row rule/cache
  hits first, one backend batch under one RAII trial, `BatchRungOutcome`
  per row).
- `decision/decode.rs` — `decode_choice/decode_score/decode_noul` over
  `content.logprobs.top_logprobs` (variant-sum over space/case; strict
  all-labels-must-appear else text fallback at 0.5/degraded prior, with
  opt-in `DecodePolicy` partial admission gated on `allowed_token_mass`
  plus a provable-top-1 residual check; score needs ≥2 rungs;
  noul fixed `Yes/No`); one `match_core` (exact then ASCII case-insensitive
  closed-enum match, fail-closed `None`) behind two normalizations —
  public `match_text_label` (trim both ends) and private token-level
  `match_label` (`canonical` trim-start for tokenizer artifacts). Internals `from_tops/match_label/canonical/
  entry_prob/parts/fallback/downgraded`; JSON fallback chains `parse_typed`
  then `decode_boundary_typed` with private `LabelDoc
  (WvrFieldAccess/WvrDescribable)`.
- `decision/question.rs` — Control-plane spec. `QuestionSpec` (bon builder +
  `WvrFieldAccess/WvrDescribable/WvrComponent/WvrWorkUnit`; `validate -> Result<(), QuestionError>` / `kind_enum` / `options` /
  thresholds`; enforces single-token labels, canonicalized dedup,
  `MAX_DECISION_OPTIONS=10`); `Question` (`render` state-first/question-last
  with `(seed,salt)` rotation); `MAX_DECISION_PROMPT_BYTES=8192`;
  `rotated_options/render_prompt/DecisionOptions::labels`. Own LCG
  Fisher-Yates shuffle; rotation unknown-mode render is fail-open while
  `validate` is fail-closed.
- `decision/bulk.rs` — Canonical fan-out: `decide_bulk`
  (questions × `BulkPool::{Borrowed, Ephemeral}` × `BulkAdmission::{FailFast, Wait}` × `Option<BulkCache>`)
  and `decide_bulk_requests` (pre-rendered, over a borrowed pool);
  `decide_all` stays as the one-call canonical; suffixed `decide_all_*` /
  `decide_requests_*` are deprecated 1-line delegates. Validate-then-fan-out
  via `ResultPool`, order-preserving; backend batch path or `OwnedJob` pool;
  `finalize` fail-closed per index (`Unavailable` slot, never panic);
  `aggregate_rotations/rotation_agreement/decide_aggregated`
  (mass-sum merge, degraded-sticky); `route_hierarchical` (chunked tournament
  over max options); `filter_noul/route_choice/rank_score` (kind-checked
  wrappers); `bulk_filter/bulk_rerank/bulk_route` (pure post-processors over
  `decide_verdict`). `DecidePool` binds endpoint/model/backend/transport/think/extras
  (`matches_client` fails closed on drift). The cached path forwards the
  already-scrubbed wire request (single redaction) and checks borrowed-pool
  identity even when a backend is set.
- `decision/breaker.rs` — `DecisionBreaker (new/with_runtime/is_open/check/record_*)` +
  `record_transport_failure/record_permanent/record_success`
  (consecutive-`Unavailable` trip, cooldown, single half-open trial;
  injectable `Arc<dyn WvrRuntime>` clock — `TestRuntime` virtual time for
  deterministic cooldown tests).
- `decision/registry.rs` — Calibration persistence. `CaseOrigin
  (Human/HumanReviewed/Synthetic)`; `authorize` (+ advisory/pinned/unpinned
  variants); `CaseProvenance/CorpusProvenance/Corpus`;
  `GateReport`; `RegistryEntry (calibrate/calibrate_with/validate_record/
  authorizable)`; `CalibrationRegistry (empty/upsert/try_upsert/lookup/
  load/save/load_corpus)`; `GateParams`; `gate_for_point_with`;
  `CalibrationStatus (Calibrated/Advisory/ShadowOnly)`; `authorize`
  (human-provenance gate). Authorization re-checks each entry's invariants
  (passed gate, finite threshold, `act >= gate.threshold`, measured support)
  so public fields and JSON cannot ship a looser bar. `CalibratedGate`
  binds the decision point and rubric version and treats a dataset-pinned
  entry as out of band unless `.with_dataset` supplies the pin. Composes
  `common_core::calibration::calibrate_threshold` and `io::write_atomic`;
  `calibrate_with_params` records `passed` against explicit `GateParams`
  floors. Two-axis rule: producer confidence (`FlowAsk.act`) never stands
  in for task-value authorization — see the `decision_gate_calibration`
  suite (`switch_with` + `SwitchOptions { gate, .. }`, 0 control fires).
- `decision/eval.rs` — Thinnest wrapper: `ScoredCase`; `evaluate_point/
  control_fires/gate_for_point/render_point_table/emit_point_artifact` all
  delegate to `common_core::calibration`.
- `decision/flow.rs` — Low-boilerplate logical flow (specs built
  internally via `FlowAsk {id/version/act/timeout_ms}`; transport and
  validation failures resolve to the caller's fail-closed default, never
  an exception): `semantic_if`/`semantic_if_gated` (gated yes/no → `bool`),
  `match_arm`/`match_arm_reasoned`/`match_arm_many` (closed multi-arm
  dispatch → `(index, Option<Decision>)`; off-ballot winners settle nothing),
  `rerank_items` (one-call Score rank over `RerankItem = TextItem` → input
  order via the shared `sort_positions_with_prompt` core; input order
  preserved on failure), `descend_tree` (per-node options +
  act gates over `TreeLevel`s → `DescentOutcome {path/decision/settled}`).
  Single-question helpers ask one judgment through `client.decide_async`
  (no ephemeral pool). Composes `decide_async`/`rank_score`/
  `match_text_label`; pure table tests with `ScriptedDecideBackend`, no
  call-site specifics.
- `decision/logic.rs` — Logic-flow composition over `flow` (same
  fail-closed rules, same `FlowAsk`): `VTable<VArm<H>>` dispatch tables
  (`resolve/resolve_or/arm_index/labels` pure; `dispatch` over a
  `Decision`; `dispatch_component` for `Arc<dyn WvrComponent>` arms;
  `handler_fn`/`SwitchFn` type-erased async arms) + `switch` (one-call
  table dispatch → `(output, Option<Decision>)`) and `switch_with` with
  `SwitchOptions { gate, rotations, hierarchical }` (the canonical
  composed entry; `switch_reasoned/switch_gated(_reasoned)/switch_stable/
  switch_many` are deprecated delegates); boolean gates
  `semantic_all`/`semantic_any` (one batch each); set ops
  `filter_set`/`partition_set` (`FilterFallback::KeepAll` default —
  filtering must never lose data on outage) + pure `try_mask_and/
  try_mask_or/mask_not` (`mask_and/mask_or` + truncating twins and
  `try_mask_not` deprecated); `sort_positions`/`sort_positions_with_prompt`
  + `Ranked<T>` score-ordered iteration over `SortItem`/`SetItem`
  (`= TextItem` aliases, one `{id, text}` shape).
  Owned monomorphized arms — no vtable in the walk, per the ladder rule.
- `decision/shadow.rs` — `ShadowOutcome` + `record`; `ShadowLog
  (record/outcomes/len/is_empty)`; `shadow_adapter` (byte-identical
  passthrough via `ComponentAdapter::with_execute_override`);
  `instrumented_shadow` (+ `Instrumented::with_metrics`). Exemplary
  `fluent-wvr` wrapper composition.
- `decision/canary.rs` — `CanaryCase`; `canary_suite` (2 fixed cases);
  `CanaryDrift`; `verify_canary` (degraded always drifts); `canary_signature`
  (blake3 over framed label + quantized mass). Composes
  `common_core::golden::compare_series`.
- `decision/bridge.rs` — Detached execution. `ShadowJob/ShadowWork`;
  `ShadowBridge (new/with_runtime/submit/shutdown/shutdown_blocking/dropped/completed/
  error/timeout/panic_counts)` (`Drop` aborts driver; `new` delegates to
  `with_runtime` on the production runtime). Driver spawns through the
  `WvrRuntime` seam over the shared `pool::Queue` bound (fail-fast `push`
  is the drop signal; per-job/shutdown bounds race `runtime.sleep`
  via `futures::select`); `ReplayItem/ReplayOutcome/replay_shadow_log`
  (offline replay via `LlmClient::decide_async`).
- `decision/systemone.rs` — Native `/v1/systemone` decision transport:
  `SystemOneBackend` (bounded classifier over shared `state` + named
  `choice`/`score`/`noul` questions) mapped onto the `DecideBackend` seam,
  so decision points never send chat-completion JSON to a non-generative
  model. Loopback-only transport by default. `SystemOneConfig` (bounded
  `max_concurrent_groups`, `max_attempts` retry, `probe_kind`,
  `ScoreWireSchema::{Canonical, ValueLabel}`); template delivery via
  `DecideRequest::instructions` (never duplicating `state`); per-call
  `request_bytes`/`response_bytes` telemetry; `cache_identity` returns the
  normalized endpoint; single redaction through the shared transport flag.

### Utilities

- `tokens.rs` — `estimate_tokens/estimate_tokens_floor/estimate_tokens_with/
  estimate_chars_for_tokens`; `AtomicTokenBudget (reserve/release/remaining)`;
  `TokenBudget::truncate_to_budget` (ratio-based char cut + `"..."`, not
  token-accurate); `truncate_middle` (overlap duplicates by design, pinned);
  `ChunkConfig/chunk_document/split_into_sentences/build_overlap` (overlap
  clamped below max so progress is guaranteed).
- `context_packer.rs` — `ContextPacker (new/max_tokens/estimate_tokens/
  select_lod_by_distance/pack_context/ffd_pack)` over `tokens`. System/query
  bypass the budget (only context truncates); LOD levels from `LOD_CUTOFFS`.
- `parse.rs` — `JsonParseError (NoJson/Serde)`; `strip_json_fence/
  extract_first_json_value/repair_json/close_open_containers/
  drop_incomplete_tail/parse_json_response/parse_typed/parse_rerank_output`
  plus the strict model-output span contract: `extract_first_json_span`
  (first balanced `{...}`/`[...]` as an unparsed slice; stack-matched,
  fails the whole scan on the first unbalanced opener — unlike
  `extract_first_json_value`, which parses and skips past unparseable
  regions) and `extract_fence` (first ```lang fence, ```-fallback,
  `None` on missing close/empty body).
  Multi-stage fallback (direct → extract → repair → close → tail-drop) over
  `fluent_wvr::boundary::repair_boundary` + `coerce::escaped_char`; fast path
  bypasses defaults/sanitize.
- `prompt.rs` — `RouteEntry/render_available_routes/substitute_thresholds/
  build_self_assessment_prompt` (pure string, moved verbatim from router).
- `thinking.rs` — `strip_thinking_blocks/strip_think_block`; `StreamingThinkFilter (push/finish)` with split-tag
  holdback (streaming covers `<think>/<thinking>` only; hex-escaped literals
  hide tags in source).
- `roles.rs` — `ChatRole (System/User/Assistant/Tool)` +
  `as_str/FromStr/TryFrom/Display`; `RoleParseError`. Closed vocab over the
  `String` wire type.
- `constants.rs` — `MAX_EMBEDDING_DIMENSIONS`,
  `DEFAULT_TOTAL_TIMEOUT/DEFAULT_IDLE_TIMEOUT: Duration`, `DEFAULT_RETRY_INTERVAL_S`.
- `error.rs` — Alias shim only: `type EmbedError = EmbeddingError`.
- `telemetry.rs` — `ToolName/ProviderCategory/FeatureName`;
  `TelemetryEvent (ToolInvoked/ToolCompleted/Routing/Error/FeatureUsed)`;
  `TelemetrySink` trait; `TracingSink/NoopSink`. Composes
  `http_class::FailureClass`.
- `testutil.rs` — `StubBackend (new/served_keys)`;
  `CountingStubBackend (new/failed/consults)`; `StubSessionLoader`;
  `Box::leak` for `&'static` ids is intentional.
- `anonymize.rs` — `anonymize` (one fused regex scan over
  `pii_patterns::anonymize_actions`); `find_redaction_spans` /
  `apply_redactions` (span splice; short keep-masks fail closed);
  `review_redactions` / `anonymize_with_review` (opt-in decision-model
  dispose per span — e.g. gate `GenericApiKey` overfires);
  `build_anonymize_map` (byte-diff reverse map; `find_matching_len`
  takes 1 alnum/punct char per placeholder).
- `pii_patterns.rs` — 12 `LazyLock<Regex>` statics;
  `PiiPattern/pii_patterns` (locked 5) `/pii_patterns_all` (12)/
  `AnonymizeAction/anonymize_actions` (+ fused `CombinedAnonymize/
  anonymize_combined` with leftmost-first branch priority);
  `GENERIC_API_KEY` overfires by design (gated via model review);
  IPV4 carries per-octet range checks.
- `pii_label.rs` — `PiiLabel` (12 variants) + `as_str/FromStr/Display`;
  `PiiLabelParseError`. Mirrors `ChatRole` closed-vocab pattern.
- `pii_calibration.rs` — Doc-only module; behavior lives in
  `tests/pii_calibration.rs`.
- `artifact.rs` — Largest module: `SourceKind
  (HuggingFace/ModelScope)`; `ModelArtifactSource/ModelArtifact/
  ModelArtifactDownloadProgress/ResolvedModelArtifacts`;
  `ArtifactFetchResponse/ArtifactFetchError`;
  `ArtifactBody/ArtifactFetcher/ReqwestArtifactFetcher/ArtifactTimeouts/
  ResolveArtifactsOptions`; `model_artifact_url/snapshot_fingerprint/
  snapshot_marker_path/snapshot_lock_path`; `DownloadProgressReporter/
  EmbeddingProgress`. Error taxonomy lives in `artifact_error.rs`
  (`FailureKind/ArtifactDownloadError/ArtifactError`, re-exported here).
  Resolution + hashing + fallback + progress in one file;
  storage seam is the injected `ArtifactFetcher`.
- `artifact_error.rs` — Single home for `fallback_allowed` + resolution
  errors; `artifact.rs` re-exports it so `fluent_llm::artifact::*` paths hold.
- `artifact_lock.rs` — `LockOptions` (poll 250ms/stale 10m/heartbeat 30s);
  `LockError (Io/NotOwned)`; `ArtifactCacheLock
  (touch/assert_owned/release)`; `acquire_artifact_cache_lock` (async poll +
  PID-liveness takeover); `local_hostname`. Uses `common_core::io`
  ns-resolution timestamps; sync heartbeats + async acquire mix.
- `grants.rs` — Remote-embedding authorization. `REMOTE_EMBEDDING_CAPABILITY`;
  `RemoteEmbeddingTarget`; `GrantError`; `RemoteEmbeddingWorkspaceGrant`;
  `RemoteEmbeddingAuthorizationStore (grant_path/has_grant/grant/revoke/
  revoke_all)`; `RemoteAuthorization (Stored/OneShot)`; `ElicitationRequest/
  ElicitationDecision/Elicitor`; `ensure_remote_embedding_authorized`. Own
  HMAC-signed JSON doc store (`hmac_sha256`, constant-time compare) with
  per-root lock fan-out.
- `cache.rs` — `CachedResponse`; `ResponseCache
  (in_memory/over_backend/get/set/get_or_load_async/invalidate_key/
  invalidate_key_raw/invalidate_all)` over the `CacheBackend` trait
  (`MemoryBackend` bounded LRU; key is
  `"{model}:{sha256(request_json)}"`), composing
  `fluent_concurrency::cache::Singleflight` for miss coalescing with the
  backend as the single value store. TTL-lazy reads with eviction-on-read,
  `set` best-effort; `set_with_admission` withholds degraded rows;
  `invalidate_all` clears the backend (in-flight loads may still persist).

## Key flows (where to start reading)

- Chat: `LlmClient::chat_complete_async` → `chat_complete_http_async` →
  `openai::build_openai_chat_body` → shared HTTP client
  (`common_core::http`) + `retry_async` → `thinking::strip_think_block` →
  `parse::parse_typed`. Queue variant: `llm_queue::build_default_queue` →
  `protocol::LlmRequestQueue` (`ResultPool`) → `default_handler`.
- Decision: `LlmClient::decide_async` → `decision/transport::DecisionTransport::
  prepare` (redact/audit, `instructions` scrubbed) → `decision/ladder::decide`
  (sanitize → rule → `decision/cache::DecisionCache` → model via `DecideBackend` →
  fallback) → `decision/decode` (logprob → `Decision`) →
  `decision/types::decide_verdict` (→ `Verdict`). Batch: `decision/bulk::
  decide_bulk` over `DecidePool`/`ResultPool`. Program flow: `decision/flow`
  (single-question shapes via `decide_async`) composed by `decision/logic`
  (`switch`/`switch_with` vtables, `semantic_all`/`semantic_any`,
  `filter_set`/`partition_set`, `sort_positions`/`Ranked`). Calibration: `decision/eval` →
  `common-core::calibration`; persistence in `decision/registry`; drift via
  `decision/canary`; observation via `decision/shadow` + `decision/bridge`.
- Embeddings: `factory::create_embedding_model` (catalog → reference) →
  `embeddings::EmbeddingProvider` (Ollama/OpenAI/GGUF/Remote) →
  `CachedEmbeddingProvider` → `BatchEmbedding`. Local weights:
  `artifact::resolve_model_artifacts` (+ `artifact_lock`) → `gguf` or
  `onnx_session` → `backend::InferenceRegistry` → `runtime::LlmResidencyEngine`.

## Downstream upgrade notes

Mechanical upgrades available to in-tree and split consumers of these
shared crates. Each item names the old shape, the new shape, and the
payoff; apply in any order.

- **Sync→async bridge**: replace hand-rolled
  `Handle::try_current()` dispatch (and per-call runtimes) with
  `common_core::runtime::block_on` (concurrent runtime-less callers make
  progress together; `!Send` futures run on the calling thread). Where the
  current-thread context is ambiguous, use `block_on_checked` and handle
  `BridgeError::AmbiguousCurrentThread` instead of blocking.
- **Decision redaction**: construct `DecideRequest` with
  `instructions` populated and `redacted_policy: None`, and implement the
  redaction hook over `DecisionTransport::anonymize_hook` (or an equivalent
  single entry). Never set a `redacted = true`-style flag yourself: the
  `Decider` stamps the scrubbing policy, and a backend sharing the
  transport skips re-scrubbing exactly once. Backends that post through a
  different boundary keep their own hook and compare against the stamp.
- **Cache keys**: build `CacheKeyInput` with the redacted wire text
  (`state`, `question`, `prompt`, `instructions`), the calibration-point
  `question_id`, `version`, `kind`, `options`/`descriptions`, `model`,
  endpoint, `redaction_policy`, and fingerprint. Varying any axis keys
  differently — sharing `question_id` across rows is safe only with
  distinct per-row keys.
- **Batch ladders**: call `decide_batch_with_ladder` with explicit per-row
  `keys` (`None` = non-cacheable) instead of keying on `question_id`;
  `question_id` stays the calibration-point name on every returned
  decision. `SyncJudge::decide_batch_with_ladder` drives the judge's own
  client seam (backend, pool, transport honored).
- **Probing**: treat `DecideBackend::probe` `Err(Unavailable)` as
  unreachable (never as reasoning-hijack-positive), and let
  `probe_decision_support` delegate to a non-local backend before any
  endpoint pre-check.
- **Embeddings**: `OpenAiEmbedding::embed_batch_chunked[_async]` now fails
  with `InvalidBatchOutput` when a chunk's embedding count mismatches its
  text count — remove any lenient reassembly on the caller side and treat
  the error as a wire violation.
- **Client halves**: read endpoint/model/config through
  `LlmClient::model()` / `LlmClient::config()` (or
  `chat.api_base()` / `decider.model()` / `decider.config()`); the two
  halves share one core and cannot drift. Mutating
  `client.decider.decide_backend` directly is still supported.
  Rebuild clients with `LlmClient::with_config` instead of mutating
  `decider.config` fields.
- **Bulk fan-out**: prefer `decide_bulk` (questions) /
  `decide_bulk_requests` (pre-rendered) with `BulkPool` + `BulkAdmission`
  + `BulkCache`; the suffixed `decide_all_*` / `decide_requests_*` names
  are deprecated delegates. Single questions go through
  `client.decide_async` directly.
- **Dispatch**: prefer `switch` / `switch_with` with `SwitchOptions
  { gate, rotations, hierarchical }`; `switch_reasoned`,
  `switch_gated(_reasoned)`, `switch_stable`, `switch_many` are deprecated
  delegates. Gate task-value actions with `CalibratedGate::authorizes`
  (earned on a human-labeled corpus + must-not-fire controls), never with
  producer confidence alone. `SetItem` / `SortItem` / `RerankItem` are one
  `TextItem` shape; masks use `try_mask_and` / `try_mask_or` / `mask_not`.
- **`Limiter` admission gates**: replace hand-rolled
  `available_permits` checks with `Limiter::try_acquire` (fail-fast) +
  `LimiterPermit::depth()` (exact admission depth for breach prediction).
  Permits pair capacity with counting; use `acquire_owned` only for the
  documented manual-capacity escape.
- **Pool shutdown**: `shutdown()` drains buffered items;
  `shutdown_with(PoolShutdownMode::DiscardQueued)` ejects them as
  canceled. Pick explicitly instead of relying on watch/notify behavior.
- **`fluent-dag` consumers**: import control-plane types from
  `fluent_wvr` directly (`fluent-dag` no longer re-exports them and is
  `tokio`-free). New graph callers prefer `ResolverAll` / `ResolverNarrow`.
- **`fluent-concurrency` Cargo features**: `default = ["net"]` preserves
  today's `NetCapability` behavior; enable `features = ["db"]` only for
  the pooled-SQLite surface.
