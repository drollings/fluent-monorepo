//! # spacy-rs
//!
//! A native, idiomatic Rust reimplementation of core spaCy, composed from
//! fluent-monorepo idioms. This crate owns the **data plane** of the NLP
//! stack: the hashed string store, the two-level lexicon, the doc/token
//! model with its dependency-tree rebuild, and the closed label
//! vocabularies. The deterministic tokenizer, the annotation validator, and
//! the LLM-JSON bridge build on top of these types.
//!
//! Design contracts preserved from spaCy (`/opt/src/nlp/spaCy`, v3.8.15):
//! - **Hashes**: strings are content-addressed with MurmurHash64A seed 1
//!   ([`hash::hash_utf8`]), stored as `ArcIntern<str>` for reverse lookup.
//! - **Two-level model**: [`lexeme::Lexeme`] (word-type) is shared by every
//!   token of the same orth; [`doc::TokenRecord`] (word-token) holds context.
//! - **Relative heads**: `head` is a signed offset from self; children are
//!   found in `[l_edge, i) ∪ (i, r_edge]`.
//! - **Closed vocabularies**: [`labels::Upos`], [`labels::DepRel`],
//!   [`labels::NerType`], [`labels::EntIoB`] mirror `symbols.pxd` ids; open
//!   vocabularies (orth, lemma, tag, model-specific dep labels) are `u64`
//!   hashes resolved through the shared [`strings::StringStore`].

#![forbid(unsafe_code)]

pub mod arc_eager;
pub mod attrs;
/// Neutral-home re-export: the
/// `ConceptStore` trait, `TaxonomyHierarchy`, and the hermetic
/// `InMemoryConceptStore` live in `fluent-concept`. spacy-rs keeps only a
/// read-only view import — resolver/frame/triple/yago-stage read through it;
/// boot-only registration is owned elsewhere. The re-export below is a
/// backward-compat alias; new code should import from `fluent_concept`.
pub use fluent_concept::{
    ConceptStore, ConceptStoreError, InMemoryConceptStore, PlausibilityTriple, ScoredLemma,
    TaxonomyHierarchy,
};
pub mod doc;
pub mod entity_gate;
pub mod error;
pub mod frame;
pub mod hash;
pub mod interlingua;
pub mod labels;
pub mod lang;
mod lemma_blob;
pub mod lemmatizer;
pub mod lex_attrs;
pub mod taxonomy_blob;
pub mod triple;
pub use triple::{
    PlausibilityFetch, Triple, build_plausibility_inputs, extract_triples,
    semantic_plausibility_via_fetch,
};
pub mod cache;
pub mod lexeme;
pub mod llm;
pub mod morph;
pub mod ortho;
pub mod pipeline;
pub mod retrieval;
pub mod review;
pub mod routing;
pub mod sentencizer;
pub mod strings;
pub mod tag_map;
pub mod tokenizer;
pub mod validate;
pub mod vocab;
pub mod yago_resolve;

pub use arc_eager::{
    ArcEagerAction, ArcEagerAnnotator, ArcEagerMove, ArcEagerRung, ArcEagerState, DepLabels,
    DeterministicOracle, ParseConfidence, infer_pos,
};
pub use attrs::Attribute;
pub use cache::{SpanCacheGet, SpanCacheInvalidate, SpanCachePut, SpanCacheSeam, span_key};
pub use doc::{
    Doc, SentStart, SentenceRoles, TokenRecord, dep_in, dep_is, get_token_attr, lemma_of,
    sentence_roles, sentence_root, sentence_spans, set_children_from_heads, set_token_attr,
};
pub use error::SpacyError;
pub use frame::{
    AmbiguityEntry, AmbiguityKind, Frame, FrameAnalysis, FrameExtractor, FrameKey, Modality,
    Polarity, Resolution, RoleType, TIE_MARGIN_EPSILON, accept_resolution_for_promotion,
    extract_frames, frame_coverage, frame_coverage_signal, mint_frame_key,
};
pub use hash::{HASH_SEED, hash_utf8, murmur64a};
pub use interlingua::{CollisionNote, InterlinguaResolver};
pub use labels::{DepLabelSet, DepRel, EntIoB, NerType, Upos};
pub use lang::genesis::{GenesisEntry, GenesisIndex, InMemoryGenesisIndex};
pub use lemmatizer::{Lemmatizer, LemmatizerMode};
pub use lex_attrs::word_shape;
pub use lexeme::{Lexeme, LexemeFlags, Lexicon, LexiconConfig, OOV_RANK};
pub use llm::{
    AnnotationRecord, AnnotationResult, AnnotationSet, AnnotationSource, LlmRefinePrompt,
};
pub use morph::Morphology;
pub use pipeline::{
    AnnotateError, AnnotateStage, AnnotationRefiner, AnnotationRung, AttachStage, ConfidenceReason,
    EncoderFetchSync, EncoderResidualFetch, EncoderResidualRung, EncoderRung, FrameStage, LlmFetch,
    LlmFetchSync, LlmRefineFetchSync, LlmRefineRequest, LlmRefineRung, LlmRung, NlpPipeline,
    NlpPipelineConfig, PipelineError, PipelineStageFailure, PipelineState, RefineMetrics,
    RefineMetricsSnapshot, RefineMode, RefinePolicy, RefineReason, RefineSeams, ResolveStage,
    RuleAnnotator, RuleRung, SentencizeStage, StagePipeline, TaskValueReason, refine_focus,
    refine_reason, should_refine,
};
/// Pure lemma-grep helpers only (M4): the fuzzy axis, hit tagging, and the
/// cross-check combiner live with the router retrieval owner beside
/// `NodeRetrievalService`.
pub use retrieval::{LemmaGrepHit, Span, lemma_grep};
pub use review::{
    Correction, CorrectionField, CorrectionIndex, LinkedEntity, ParseReview, ReviewStatus,
    apply_corrections, apply_edits, review_prompt,
};
pub use routing::{InterlinguaSignal, RoutingSignal, extract_routing_signals};
pub use sentencizer::Sentencizer;
pub use strings::StringStore;
pub use tag_map::TagMap;
pub use tokenizer::{SpecialRule, SpecialToken, Tokenizer, TokenizerConfig};
pub use validate::{AnnotationError, AnnotationValidator};
pub use vocab::Vocab;
