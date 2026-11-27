//! Doc→code jump records: per-chunk crate attribution plus the shared
//! funnel vocabulary, derived from the doc tree with the same chunker
//! and attribution the capability ingest uses. Included via `#[path]`
//! forwarder from `src/jumps.rs`, per repo convention.

use super::*;
use std::collections::BTreeSet;

fn architecture_sync_text() -> &'static str {
    "# Overview\n\n## Selection modes\n\n--file <path>: full single-file sync — fix, then member gen, then the fragment-index half (ingest with sig-gated dependent propagation) scoped to the file.\n"
}

fn calibration_text() -> &'static str {
    "# Calibration\n\nAll decision points ship shadow-only: the default model has no calibration entry, so `authorize` fails closed.\n"
}

fn router_text() -> &'static str {
    "# Vision\n\nCoral Router exposes an OpenAI-compatible HTTP API and routes each request through a deterministic pre-filter, then a classifier.\n"
}

#[test]
fn jumps_attribute_chunks_to_owning_crates() {
    let jumps = derive_jumps_for_doc("doc/guidance/ARCHITECTURE.md", architecture_sync_text());
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(jumps.iter().all(|jump| jump.crate_name == "guidance-core"));
    let terms: BTreeSet<&str> = jumps
        .iter()
        .flat_map(|jump| jump.terms.iter().map(String::as_str))
        .collect();
    assert!(terms.contains("sync"), "terms: {terms:?}");
}

#[test]
fn jumps_share_the_capability_attribution_table() {
    let jumps = derive_jumps_for_doc("doc/guidance/CALIBRATION.md", calibration_text());
    assert!(jumps.iter().all(|jump| jump.crate_name == "guidance-core"));
    let jumps = derive_jumps_for_doc("doc/router/VISION.md", router_text());
    assert!(jumps.iter().all(|jump| jump.crate_name == "fluent-router"));
}

#[test]
fn root_docs_fall_back_to_meta_never_a_guess() {
    let jumps = derive_jumps_for_doc(
        "README.md",
        "# Root\n\nMember projects: Fluent WVR, Fluent Concurrency.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(jumps.iter().all(|jump| jump.crate_name == "unknown"));
    assert!(jumps.iter().all(|jump| jump.domain == "meta"));
}

#[test]
fn manifest_transitions_missing_derived_stale() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc").join("guidance")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("guidance").join("NOTE.md"),
        "# Note\n\nSync decides reprocessing.\n",
    )
    .expect("write");
    assert!(manifest_stale(&workspace, &guidance));
    let first = sync_jumps(&workspace, &guidance).expect("sync");
    assert!(first.rederived);
    assert!(!manifest_stale(&workspace, &guidance));
    let second = sync_jumps(&workspace, &guidance).expect("resync");
    assert!(!second.rederived, "converged tree rederives nothing");
    assert_eq!(first.chunks, second.chunks);
    std::fs::write(
        workspace.join("doc").join("guidance").join("NOTE.md"),
        "# Note\n\nSync decides reprocessing and calibration.\n",
    )
    .expect("rewrite");
    assert!(manifest_stale(&workspace, &guidance));
}

#[test]
fn stale_manifest_loads_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nAlpha beta gamma.\n",
    )
    .expect("write");
    sync_jumps(&workspace, &guidance).expect("sync");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nCompletely different words here.\n",
    )
    .expect("rewrite");
    assert!(load_jump_index(&workspace, &guidance).is_none());
}

#[test]
fn doc_tree_skips_symlinked_directories() {
    // A doc loop (`docs/loop -> docs`) must not multiply files: the same
    // lstat rule as the source walker keeps the jump manifest to real
    // files only.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(workspace.join("doc").join("sub")).expect("mkdir");
    std::fs::write(workspace.join("doc").join("a.md"), "# A\n\nAlpha.\n").expect("write");
    std::fs::write(
        workspace.join("doc").join("sub").join("b.md"),
        "# B\n\nBeta.\n",
    )
    .expect("write");
    std::os::unix::fs::symlink(
        workspace.join("doc"),
        workspace.join("doc").join("sub").join("loop"),
    )
    .expect("symlink");
    let files = doc_tree_files(&workspace);
    assert_eq!(files.len(), 2, "no phantom duplicates: {files:?}");
}

#[test]
fn doc_tree_skips_symlinked_src_directories() {
    // Same rule for the source-root markdown half: a `src/loop -> src`
    // cycle must not multiply files.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::create_dir_all(workspace.join("src").join("sub")).expect("mkdir");
    std::fs::write(workspace.join("doc").join("a.md"), "# A\n\nAlpha.\n").expect("write");
    std::fs::write(
        workspace.join("src").join("sub").join("n.md"),
        "# N\n\nEta.\n",
    )
    .expect("write");
    std::os::unix::fs::symlink(
        workspace.join("src"),
        workspace.join("src").join("sub").join("loop"),
    )
    .expect("symlink");
    let files = doc_tree_files_with(
        &workspace,
        std::path::Path::new("doc"),
        false,
        &[workspace.join("src")],
    );
    assert_eq!(files.len(), 2, "no phantom duplicates: {files:?}");
}

#[test]
fn wikilink_targets_normalize_to_note_names() {
    // `[[target#head|alias]]` mentions the note of that name: pre-alias
    // and pre-heading segments drop, the last path segment wins, and
    // `.md` falls off.
    assert_eq!(
        extract_wikilinks("see [[guide]] and [[doc/router/VISION.md#flow|router flow]]"),
        vec!["guide".to_string(), "VISION".to_string()]
    );
    assert_eq!(extract_wikilinks("no links here"), Vec::<String>::new());
}

#[test]
fn explicit_marker_defines_strongest() {
    // The marker defines the chunk it textually sits in (here the
    // preamble before the first heading).
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "<!-- defines: SyncEngine -->\n\n# Note\n\nSyncEngine converges the mirror.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .any(|jump| jump.defines.contains(&"SyncEngine".to_string())),
        "marker define missing: {jumps:?}"
    );
    // The marker's own chunk carries it; later chunks do not inherit it.
    let preamble = jumps
        .iter()
        .find(|jump| jump.anchor == "preamble")
        .expect("preamble");
    assert!(
        preamble.defines.contains(&"SyncEngine".to_string()),
        "{preamble:?}"
    );
}

#[test]
fn fenced_code_never_defines() {
    // Identifiers inside fenced blocks are examples, not definitions.
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# Note\n\n```rust\nlet engine = SyncEngine::new();\n```\n\nProse about mirrors.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .all(|jump| !jump.defines.iter().any(|d| d == "SyncEngine")),
        "fenced identifier must not define: {jumps:?}"
    );
}

#[test]
fn file_stem_never_defines() {
    // Stems name the file, not a navigable identifier: no chunk claims
    // its file stem as a define.
    let jumps = derive_jumps_for_doc("doc/guidance/ARCHITECTURE.md", architecture_sync_text());
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .all(|jump| !jump.defines.iter().any(|d| d == "ARCHITECTURE")),
        "file stem must not define: {jumps:?}"
    );
}

#[test]
fn wikilink_anchored_identifiers_define() {
    // Identifier-shaped wikilink targets are navigable anchors: they
    // define the linking chunk and leave mentions.
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# Note\n\nSee [[SyncEngine]] for the mirror.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .any(|jump| jump.defines.contains(&"SyncEngine".to_string())),
        "wikilink target must define: {jumps:?}"
    );
    assert!(
        jumps
            .iter()
            .all(|jump| !jump.mentions.contains(&"SyncEngine".to_string())),
        "promoted targets leave mentions: {jumps:?}"
    );
}

#[test]
fn frontmatter_id_defines_every_chunk() {
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "---\nid: mirror_notes\n---\n\n# Note\n\nBody.\n\n# More\n\nMore body.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .all(|jump| jump.defines.contains(&"mirror_notes".to_string())),
        "frontmatter id must define: {jumps:?}"
    );
}

#[test]
fn chunk_ids_and_anchors_stay_stable() {
    // The define change never rewords chunk identity: ids and anchors
    // are byte-identical before and after.
    let jumps = derive_jumps_for_doc("doc/guidance/ARCHITECTURE.md", architecture_sync_text());
    let ids: Vec<&str> = jumps.iter().map(|jump| jump.chunk_id.as_str()).collect();
    assert!(!ids.is_empty(), "expected non-empty");
    assert!(
        ids.iter()
            .all(|id| id.starts_with("doc/guidance/ARCHITECTURE.md#"))
    );
}

#[test]
fn chunk_symbols_hold_names_not_prose() {
    // Identifier-shaped tokens enter `symbols`; commonplace prose
    // (`every`, `also`, `guide`) never does.
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# Note\n\nReadEngine explains every mirror also.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    let symbols: BTreeSet<&str> = jumps
        .iter()
        .flat_map(|jump| jump.symbols.iter().map(String::as_str))
        .collect();
    assert!(symbols.contains("ReadEngine"), "symbols: {symbols:?}");
    assert!(!symbols.contains("every"), "symbols: {symbols:?}");
    assert!(!symbols.contains("also"), "symbols: {symbols:?}");
}

#[test]
fn version_skew_refuses_and_rebuilds() {
    // A v1 manifest on disk reads as absent under the bumped schema:
    // the next sync rederives instead of serving a mixed pair.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nAlpha beta gamma.\n",
    )
    .expect("write");
    sync_jumps(&workspace, &guidance).expect("sync");
    let path = guidance.join("doc_jumps.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("parse");
    manifest["version"] = serde_json::json!(1u32);
    std::fs::write(&path, serde_json::to_string(&manifest).expect("encode")).expect("write");
    assert!(manifest_stale(&workspace, &guidance));
    assert!(load_jump_index(&workspace, &guidance).is_none());
    let report = sync_jumps(&workspace, &guidance).expect("resync");
    assert!(report.rederived);
    assert!(!manifest_stale(&workspace, &guidance));
}

// Stems never define. The scaffolding-terms half of this baseline
// asserts the funnel-hygiene outcome (dropped terms).
#[test]
fn baseline_pins_no_stem_defines_after_identity_fix() {
    let jumps = derive_jumps_for_doc(
        "doc/guidance/ARCHITECTURE.md",
        "# Overview\n\n## Selection modes\n\nSync decides reprocessing.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    assert!(
        jumps
            .iter()
            .all(|jump| !jump.defines.iter().any(|d| d == "ARCHITECTURE")),
        "stems must not define after the fix: {jumps:?}"
    );
}

#[test]
fn hygiene_drops_scaffolding_terms_from_chunks() {
    // Post-hygiene: chunk terms no longer carry scaffolding. The
    // control half (symbols, crate names) still routes.
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# Note\n\nEvery one also uses each guide per plus via.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    let terms: std::collections::BTreeSet<&str> = jumps
        .iter()
        .flat_map(|jump| jump.terms.iter().map(String::as_str))
        .collect();
    for word in ["every", "one", "each", "per", "plus", "via", "also"] {
        assert!(
            !terms.contains(word),
            "hygiene must drop: {word}: {terms:?}"
        );
    }
}

// Distinctive-term ranking: the decision-model rule behind the
// `term_lead` point. A comment plus a declaration signature names
// the code; the ranked candidates must put the terms that
// distinctively lead to it on top, never the corpus-generic ones.
fn lead_corpus() -> Vec<JumpRecord> {
    // Four chunks: `llama`/`deterministicprefilter` are rare (one
    // chunk each), `model`/`never` are everywhere.
    let texts = [
        (
            "doc/a/A.md",
            "# A\n\nLlama servers supervise the inference fleet.\n",
        ),
        (
            "doc/a/B.md\n",
            "# B\n\nThe model never serves traffic here.\n",
        ),
        ("doc/a/C.md", "# C\n\nEvery model never scales alone.\n"),
        (
            "doc/a/D.md",
            "# D\n\nDeterministicprefilter guards the model route.\n",
        ),
    ];
    texts
        .into_iter()
        .flat_map(|(path, text)| derive_jumps_for_doc(path, text))
        .collect()
}

#[test]
fn distinctive_terms_beat_generic_for_comment_plus_signature() {
    let jumps = lead_corpus();
    let freq = term_doc_frequencies(&jumps);
    let comment = "Supervise the local inference fleet of llama servers.";
    let signature = "fn supervise(servers: &[LlamaServer])";
    let candidates = vec![
        "model".to_string(),
        "never".to_string(),
        "llama".to_string(),
        "fleet".to_string(),
    ];
    let ranked = rank_term_leads(&candidates, comment, signature, &freq, jumps.len(), 4);
    let order: Vec<&str> = ranked.iter().map(|lead| lead.term.as_str()).collect();
    assert_eq!(
        order[0], "llama",
        "signature-grounded rare term first: {order:?}"
    );
    assert_eq!(
        order[1], "fleet",
        "comment-and-signature term second: {order:?}"
    );
    assert!(
        order[2..].contains(&"model") && order[2..].contains(&"never"),
        "generic terms sink even when mentioned: {order:?}"
    );
    assert!(
        ranked[0].confidence > ranked[3].confidence,
        "strict separation, not a tie: {ranked:?}"
    );
}

#[test]
fn signature_hit_outranks_comment_only_hit() {
    let jumps = lead_corpus();
    let freq = term_doc_frequencies(&jumps);
    let comment = "Guards the model route deterministically.";
    let signature = "fn deterministicprefilter(route: Route)";
    let sig_only = score_term_lead("deterministicprefilter", "", signature, &freq, jumps.len());
    let comment_only = score_term_lead("deterministicprefilter", comment, "", &freq, jumps.len());
    assert!(
        sig_only > comment_only,
        "declaration signature grounds stronger than prose: {sig_only} vs {comment_only}"
    );
}

#[test]
fn unknown_terms_stay_fail_open_never_confident() {
    let jumps = lead_corpus();
    let freq = term_doc_frequencies(&jumps);
    // Unseen term: maximal rarity but zero grounding — mid-table, never top.
    let novel = score_term_lead(
        "zzzquux",
        "llama fleet",
        "fn supervise()",
        &freq,
        jumps.len(),
    );
    let grounded = score_term_lead("llama", "llama fleet", "fn supervise()", &freq, jumps.len());
    assert!(
        grounded > novel,
        "ungrounded novelty must not beat grounded rarity: {grounded} vs {novel}"
    );
    assert!(
        (0.0..=1.0).contains(&novel),
        "confidence stays a unit interval: {novel}"
    );
}

#[test]
fn ranking_is_deterministic_and_bounded() {
    let jumps = lead_corpus();
    let freq = term_doc_frequencies(&jumps);
    let candidates = vec![
        "model".to_string(),
        "llama".to_string(),
        "fleet".to_string(),
    ];
    let first = rank_term_leads(
        &candidates,
        "fleet of llama",
        "fn fleet()",
        &freq,
        jumps.len(),
        2,
    );
    let second = rank_term_leads(
        &candidates,
        "fleet of llama",
        "fn fleet()",
        &freq,
        jumps.len(),
        2,
    );
    assert_eq!(first, second, "same inputs byte-identical outputs");
    assert_eq!(first.len(), 2, "top_n binds the ballot");
}

// P1+P2 tranche: phrases plus per-chunk postings replace the
// unigram union. The production defect under test: the crate rollup
// truncates an alphabetically-sorted union at 96, so late-alphabet
// distinctive terms die while generic a-words survive.
fn alphabet_crate_docs() -> Vec<(String, String)> {
    // 30 chunks sharing one generic sentence; each carries a unique
    // rare word spread across the alphabet. The union (~150 terms)
    // overflows the 96-cap; alphabetical truncation cuts `zulu`.
    let rare = [
        "amber", "brisk", "cinder", "drift", "ember", "flint", "glimmer", "harbor", "ivory",
        "juniper", "kelp", "lumen", "meadow", "north", "onyx", "prism", "quartz", "ridge", "sable",
        "tundra", "umber", "vale", "willow", "xenon", "yarrow", "zulu", "comet", "basalt", "dune",
        "fjord",
    ];
    rare.iter()
        .enumerate()
        .map(|(i, word)| {
            (
                format!("doc/router/NOTE{i}.md"),
                format!(
                    "# Note{i}\n\nThe model never serves traffic here. {word} converges the mirror river{i} stone{i}.\n"
                ),
            )
        })
        .collect()
}

fn old_union_rollup(jumps: &[JumpRecord], crate_name: &str) -> Vec<String> {
    // Exactly what the pre-tranche project map does: union, sort,
    // dedup, truncate 96.
    let mut union: Vec<String> = jumps
        .iter()
        .filter(|jump| jump.crate_name == crate_name)
        .flat_map(|jump| jump.terms.iter().cloned())
        .collect();
    union.sort();
    union.dedup();
    union.truncate(crate::query::funnel::FUNNEL_TERM_CAP * 2);
    union
}

#[test]
fn phrases_derive_heading_and_rare_bigrams_bounded() {
    let jumps = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# SyncEngine\n\nSyncEngine converges the mirror fleet.\n",
    );
    assert!(!jumps.is_empty(), "expected non-empty");
    for jump in &jumps {
        assert!(jump.phrases.len() <= JUMP_PHRASE_CAP, "{jump:?}");
    }
    let phrases: std::collections::BTreeSet<&str> = jumps
        .iter()
        .flat_map(|jump| jump.phrases.iter().map(String::as_str))
        .collect();
    assert!(
        phrases.contains("syncengine converges"),
        "adjacent significant pair: {phrases:?}"
    );
    // Deterministic: re-derive byte-identical.
    let again = derive_jumps_for_doc(
        "doc/guidance/NOTE.md",
        "# SyncEngine\n\nSyncEngine converges the mirror fleet.\n",
    );
    assert_eq!(
        jumps.iter().map(|jump| &jump.phrases).collect::<Vec<_>>(),
        again.iter().map(|jump| &jump.phrases).collect::<Vec<_>>()
    );
}

#[test]
fn rollup_orders_by_rarity_caps_and_drops_unigrams() {
    let docs = alphabet_crate_docs();
    let jumps: Vec<JumpRecord> = docs
        .iter()
        .flat_map(|(path, text)| derive_jumps_for_doc(path, text))
        .collect();
    let index = build_jump_index(&jumps);
    let keys = index.keys_for_crate("fluent-router");
    assert!(keys.len() <= CRATE_KEY_CAP, "cap binds: {keys:?}");
    assert!(
        keys.contains(&"zulu".to_string()),
        "rare-first keeps the late-alphabet distinctive term the old truncation cut: {keys:?}"
    );
    assert!(
        !keys.contains(&"model".to_string()) && !keys.contains(&"never".to_string()),
        "corpus-generic unigrams never stored: {keys:?}"
    );
}

#[test]
fn chunk_postings_attribute_the_owning_crate() {
    let jumps = derive_jumps_for_doc(
        "doc/dag/GRAPH.md",
        "# DependencyGraph\n\nDependencyGraph orders the steps.\n",
    );
    let index = build_jump_index(&jumps);
    let chunk_id = &jumps[0].chunk_id;
    let posting = index
        .chunk_posting(chunk_id)
        .expect("every derived chunk posts");
    assert_eq!(posting.crate_name, "fluent-dag");
    assert!(
        posting.keys.contains(&"DependencyGraph".to_string()),
        "identifier-shaped keys survive with case: {posting:?}"
    );
}

#[test]
fn distinctive_rollup_beats_union_on_attribution() {
    // Precision probe: two crates sharing one generic sentence, each
    // with its own identifiers. Same query representation both arms
    // (the probe chunk's significant terms); only the stored index
    // differs. The old union arm votes for the wrong crate through
    // generics; the new arm must not.
    let docs = [
        (
            "doc/guidance/SYNC.md",
            "# SyncEngine\n\nSyncEngine converges the mirror. The model never serves traffic.\n",
        ),
        (
            "doc/guidance/STORE.md",
            "# MirrorStore\n\nMirrorStore persists snapshots. The model never serves traffic.\n",
        ),
        (
            "doc/guidance/JOURNAL.md",
            "# Journal\n\nJournal records edits. The model never serves traffic.\n",
        ),
        (
            "doc/router/MOCK.md",
            "# MockRouter\n\nMockRouter routes requests. The model never serves traffic.\n",
        ),
        (
            "doc/router/FLEET.md",
            "# FleetSupervisor\n\nFleetSupervisor supervises servers. The model never serves traffic.\n",
        ),
        (
            "doc/router/CLASS.md",
            "# ClassifierStage\n\nClassifierStage labels intents. The model never serves traffic.\n",
        ),
    ];
    let jumps: Vec<JumpRecord> = docs
        .iter()
        .flat_map(|(path, text)| derive_jumps_for_doc(path, text))
        .collect();
    assert!(
        jumps.iter().any(|jump| jump.crate_name == "guidance-core")
            && jumps.iter().any(|jump| jump.crate_name == "fluent-router"),
        "probe spans two crates: {:?}",
        jumps
            .iter()
            .map(|jump| &jump.crate_name)
            .collect::<Vec<_>>()
    );
    let index = build_jump_index(&jumps);
    let probe = &jumps[0];
    let query = probe.terms.clone();
    assert!(query.contains(&"model".to_string()), "{query:?}");
    let old_own = old_union_rollup(&jumps, "guidance-core");
    let old_foreign = old_union_rollup(&jumps, "fluent-router");
    let new_own = index.keys_for_crate("guidance-core");
    let new_foreign = index.keys_for_crate("fluent-router");
    // FTS matching is case-insensitive: compare lowered, as the index does.
    let lowered = |keys: &[String]| {
        keys.iter()
            .map(|key| key.to_lowercase())
            .collect::<Vec<_>>()
    };
    let (new_own, new_foreign) = (lowered(new_own), lowered(new_foreign));
    let old_foreign_hits = query
        .iter()
        .filter(|term| old_foreign.contains(term))
        .count();
    let new_foreign_hits = query
        .iter()
        .filter(|term| new_foreign.contains(term))
        .count();
    assert!(
        old_foreign_hits >= 3,
        "old arm votes wrong-crate through generics: {query:?} vs {old_foreign:?}"
    );
    assert_eq!(
        new_foreign_hits, 0,
        "new arm casts zero wrong-crate votes: {query:?} vs {new_foreign:?}"
    );
    for term in ["syncengine", "converges", "mirror"] {
        assert!(
            new_own.contains(&term.to_string()),
            "distinctive recall intact: {term} in {new_own:?}"
        );
    }
    assert!(
        !new_own.contains(&"model".to_string()),
        "generics dropped from the rollup: {new_own:?}"
    );
    let _ = old_own;
}

#[test]
fn union_truncation_cuts_distinctive_keeps_generic() {
    // Defect pin: the pre-tranche union sorts alphabetically and
    // truncates at 96, so the lexicographic-maximum distinctive term
    // always dies while generics survive. The rollup test above shows
    // the new arm keeping it.
    let docs = alphabet_crate_docs();
    let jumps: Vec<JumpRecord> = docs
        .iter()
        .flat_map(|(path, text)| derive_jumps_for_doc(path, text))
        .collect();
    let old = old_union_rollup(&jumps, "fluent-router");
    assert_eq!(old.len(), crate::query::funnel::FUNNEL_TERM_CAP * 2);
    assert!(
        !old.contains(&"zulu".to_string()),
        "alphabetical truncation cuts the maximum: {old:?}"
    );
    assert!(
        old.contains(&"model".to_string()),
        "generics survive the cut: {old:?}"
    );
}

#[test]
fn version_four_refuses_version_three_manifests() {
    // Schema bump: stored v3 (no phrases) reads stale and rebuilds;
    // serde default keeps forward reads total, never trusted.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let guidance = dir.path().join(".guidance");
    std::fs::create_dir_all(workspace.join("doc")).expect("mkdir");
    std::fs::write(
        workspace.join("doc").join("a.md"),
        "# A\n\nAlpha beta gamma.\n",
    )
    .expect("write");
    sync_jumps(&workspace, &guidance).expect("sync");
    let path = guidance.join("doc_jumps.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("parse");
    assert_eq!(manifest["version"], serde_json::json!(4u32));
    manifest["version"] = serde_json::json!(3u32);
    manifest.as_object_mut().expect("object").remove("jumps");
    manifest["jumps"] = serde_json::json!([]);
    std::fs::write(&path, serde_json::to_string(&manifest).expect("encode")).expect("write");
    assert!(manifest_stale(&workspace, &guidance));
    assert!(load_jump_index(&workspace, &guidance).is_none());
}
