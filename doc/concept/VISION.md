# Fluent Concept Vision

> Status: implemented (normalizers, curie mapping, YaGO loader + view,
> in-memory and durable homes with boot reconciliation). This document
> is the contract: what the layer guarantees, not how it is built.
> Crate directory is `src/concept/`; package name is `fluent-concept`.

## Mission

`fluent-concept` is the shared vocabulary ground: terms normalize to
curies with lemma variants through one closed mapping, so query
vocabulary grounds deterministically without a model. One loader
(`YaGoLoader`) feeds two durable consumers (coral's content-addressed
graph and the router's `SqliteConceptStore`); a boot reconciliation
locks them equal.

## What belongs / what does not belong

Belongs: `normalize_extracted_name` / `normalize_yago_name` /
`normalize_lexicon_name` / `iri_to_curie` / `lemma_to_curies`
normalization, the `CuriePrefix` closed prefix enum, `YaGoLoader` /
`RegistryEntry` loading, `TaxonomyEntry` taxonomy maps, the runtime
`YagoView`, `turtle::subclass_edges` single edge reader, the `yago`
static registry, `inference` capability inference, `mapper`
RDF→ContentNode, `entity` extraction heuristic, `plausibility`
scoring, `canonical` canonical-form table, `ysm1` binary codec, and
the `migration` version registry.

Does not belong: hand-rolled graph closures (compose
`fluent-dag::HierarchyIndex`); second decode pipelines (both
normalizers compose `normalize_extracted_name`); open-ended string
prefix branches where `CuriePrefix` matches.

## Consumers (verified `Cargo.toml` dependents)

`coral-context` (ingest), `fluent-router` (overlay canonicalization,
entity promotion), `guidance-core` (concept grounding),
`fluent-knowledge`, `spacy-rs` (resolver seam), `xtask`, and the
`coral-router` binary (boot).

## End-to-end capabilities

A pipeline needing grounded meaning gets it without owning a
taxonomy: load a versioned entity registry once with deterministic
content-addressed ids, normalize variant spellings and namespace
prefixes through one closed mapping, serve runtime lookups over a
lazily-loading view, and infer capabilities from types — with
boot-time reconciliation proving the graph store and the router
agree.

## Non-goals

- No full-taxonomy embedding: the crate ships the curated sample; the
  full registry is an operator download, never a build input.
- No prefix invention: arbitrary TTL `@prefix` declarations stay
  stringly by necessity; only closed prefixes match.
- No second canonical spelling: `TaxonomyEntry` and `RegistryEntry`
  are the canonical names, with no aliases.
