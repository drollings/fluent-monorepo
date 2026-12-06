//! `fluent-onnx` — ONNX / `ort` workers for Coral Router + spacy-rs.
//!
//! Two layers:
//!
//! - **Pure, ort-free** (compile with `--no-default-features`): the BILUO
//!   decode, the label-map loading, and the hermetic worker tests. The
//!   config schema, the `OrtError` type, the `OrtSessionRegistry` with its
//!   `SessionLoader` DIP seam, and the neutral consumer types live in
//!   `fluent-llm` (`onnx_config`, `onnx_error`, `onnx_session`, `backend`)
//!   and are re-exported here, so hermetic tests exercise all of this
//!   without a model.
//! - **Feature `onnx` (opt-in)**: the real `OrtSessionLoader` and the
//!   workers — `OrtEncoder`, the two-tower `TwoTowerWorker`, PII classifiers,
//!   the token aligner, and the ColBERT retriever.
//!
//! Dependency direction: `fluent-onnx` consumes `fluent-llm`
//! (`EmbeddingProvider`, `EmbeddingError`), `common-core`, `tokenizers`, and
//! `ort`. It MUST NOT import `spacy-rs`, `guidance`, `coral`, or `wasm_ipc` —
//! it consumes plain strings and the router/spacy-rs define the seams it
//! supplies implementations for.

pub mod align;
pub mod annotate;
pub mod colbert;
pub mod config;
pub mod encoder;
pub mod error;
pub mod grammar;
#[cfg(feature = "onnx")]
pub mod ort_loader;
pub mod overlay;
pub mod pii;
pub mod session;
pub mod two_tower;

pub use align::{SpacyTokenAligner, SpacyTokenAlignment};
pub use annotate::{
    LfmAnnotation, TokenAnnotation, aggregate_to_spacy, argmax, argmax_of_mean, decode_heads,
};
pub use colbert::{
    ConceptEncoding, EntitySimilarityHit, EntitySimilarityIndex, l2_normalize, maxsim_score,
    maxsim_score_normalized,
};
pub use config::{
    AnnotationHeads, AnnotationLabels, LlmIo, OnnxConfig, OnnxFleetConfig, OnnxRole,
    OnnxRoleConfig, OnnxTask, Quant, ResidencyPolicy,
};
pub use encoder::mean_pool;
pub use error::OrtError;
pub use grammar::{
    BatchPromptGrammar, Grammar, JsonArrayGrammar, JsonField, JsonObjectGrammar, JsonSchema,
    JsonType, TokenVocab, grammar_from_json_schema, is_valid_json_prefix, tokens_for_literal,
};
pub use pii::{decode_biluo, load_id2label};
pub use session::{OrtSessionRegistry, ResidencyReportEntry, SessionHandle, SessionLoader};
pub use two_tower::{PolicyHit, load_policy_labels};
pub use two_tower::{PromptBuilder, TwoTowerHead, TwoTowerPrompt, policy_hits_from_matrix};
pub use vector_math::cosine_similarity_f32;

#[cfg(feature = "onnx")]
pub mod context;
#[cfg(feature = "onnx")]
pub mod context_pool;
#[cfg(feature = "onnx")]
pub mod llm;
#[cfg(feature = "onnx")]
pub mod tokenizer;
#[cfg(feature = "onnx")]
pub use annotate::{OrtAnnotationWorker, build_annotation_worker_from_registry};
#[cfg(feature = "onnx")]
pub use colbert::{
    ColbertRetriever, bake_entity_index, build_colbert, build_colbert_from_registry,
};
#[cfg(feature = "onnx")]
pub use context::{
    DEFAULT_ONNX_CONTEXT_TOKENS, OnnxContext, OnnxContextProfile, OnnxKVCache, PastState,
};
#[cfg(feature = "onnx")]
pub use context_pool::OnnxContextPool;
#[cfg(feature = "onnx")]
pub use encoder::{OrtEncoder, build_encoder, build_encoder_from_registry};
#[cfg(feature = "onnx")]
pub use grammar::HuggingFaceVocab;
#[cfg(feature = "onnx")]
pub use llm::{
    BOS_TOKEN_ID, EOS_TOKEN_ID, LlmParams, OnnxChatCompletion, OrtLlmSession, VOCAB_SIZE,
    apply_chat_template, build_llm_session, build_llm_session_from_handle, sample_next_token,
};
#[cfg(feature = "onnx")]
pub use ort_loader::OrtSessionLoader;
#[cfg(feature = "onnx")]
pub use overlay::{PromptRouterOverlay, build_prompt_router_overlay};
#[cfg(feature = "onnx")]
pub use pii::{OrtPiiClassifier, build_pii_classifier};
#[cfg(feature = "onnx")]
pub use two_tower::{
    PolicyLinter, TwoTowerWorker, build_policy_linter_from_registry, build_two_tower_from_registry,
};
