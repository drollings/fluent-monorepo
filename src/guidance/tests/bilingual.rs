//! Bilingual battery: parallel Rust/C++ implementations of the
//! same behavior, porting queries with known-good cross-language
//! answers, and homonym traps that must NOT resolve.
//!
//! Lift gate: the canonical-key route keeps iff it finds golden
//! counterparts the FTS+lemma baseline misses, with zero homonym
//! fires. Strip (exact-names-only resolution + contrast) is the
//! honorable fallback, decided by measurement below — never by
//! preference.
//!
//! Included via `#[path]` forwarder in `query/resolve.rs`.

use super::*;
use crate::extractor::{ChunkOptions, ExtractSource};
use crate::query::db_storage::GuidanceDbStorage;
use crate::query::hybrid::plan_from_query;
use crate::query::ingest::{ingest_text_file, LazyNlp};
use crate::query::planner::QueryPlanner;
use crate::query::recall::{run_recall_with_policy, RecallPolicy, SearchMode};
use crate::query::search_db::GuidanceSearchDb;
use crate::search_types::FileInfo;

const RUST_BATT: &str = r"/// Totals two numbers.
pub fn tally_items(a: i32, b: i32) -> i32 {
    a + b
}

/// Running total.
pub struct TallyBox {
    /// Current total.
    pub total: i32,
}

impl TallyBox {
    /// Adds two numbers into the running total.
    pub fn add_items(&mut self, a: i32, b: i32) {
        self.total = tally_items(self.total, tally_items(a, b));
    }
}

/// Writes flags somewhere.
pub fn sync_state(flags: u32) -> u32 {
    flags
}

/// Clears the cache.
pub fn flush_cache() {}

/// Prepares the run.
pub fn prepare() {
    load_config();
}
";

const CPP_BATT: &str = r"/// Totals two numbers.
int tallyItems(int a, int b) {
    return a + b;
}

/// Running total.
struct TallyBox {
    /// Current total.
    int total;
    /// Adds two numbers into the running total.
    void addItems(int a, int b) {
        total = tallyItems(total, tallyItems(a, b));
    }
};

/// Cache synchronization record.
struct sync_state {
    /// Flags word.
    int flags;
};

struct Cache {
    /// Cached value.
    int total;
    /// Clears the cache.
    void flush_cache() {
        total = 0;
    }
};

/// Prepares the run.
int prepare() {
    return send_metrics();
}
";

fn harvest(
    format: &str,
    text: &str,
) -> (
    Vec<crate::extractor::PreparedFragment>,
    crate::extractor::code::HarvestedFile,
) {
    let mut parser = crate::ast_parser::AstParser::new();
    let extractor = crate::extractor::code::CodeExtractor;
    let source = ExtractSource {
        file_id: "batt".to_string(),
        text: text.to_string(),
        format: format.to_string(),
        kind: crate::search_types::FileKind::Code,
    };
    let options = ChunkOptions {
        max_chunk_chars: 3600,
        chunk_overlap_chars: 540,
    };
    let (fragments, harvested, _) = extractor
        .extract_with_harvest(&mut parser, &source, options)
        .expect("extract");
    (fragments, harvested)
}

fn vocab(format: &str, text: &str) -> Vec<ResolvableSymbol> {
    let (fragments, harvested) = harvest(format, text);
    symbols_for_resolution(&fragments, &harvested)
}

fn find<'a>(vocab: &'a [ResolvableSymbol], name: &str) -> &'a ResolvableSymbol {
    vocab
        .iter()
        .find(|symbol| symbol.name == name)
        .unwrap_or_else(|| panic!("no symbol {name} in {vocab:?}"))
}

fn ingest(db: &GuidanceSearchDb, id: &str, relative: &str, format: &str, text: &str) {
    let file = FileInfo {
        id: id.to_string(),
        absolute_path: format!("/repo/{relative}"),
        relative_path: relative.to_string(),
        root_path: "/repo".to_string(),
        size_bytes: text.len() as u64,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(crate::search_types::FileKind::Code),
        format: format.to_string(),
        index_status: None,
    };
    ingest_text_file(db, &file, text, None, None).expect("ingest");
}

/// What today's recall finds in the target language for a source
/// spelling: the FTS route (the vector arm needs an absent
/// embedder; the lemma arm the rule pipeline below). The golden
/// file's presence decides found-vs-missed.
fn baseline_hits(db: &GuidanceSearchDb, query: &str, golden_file: &str, nlp: &LazyNlp) -> bool {
    let storage = GuidanceDbStorage::new(db);
    let planned = QueryPlanner::plan(query, false);
    let mut plan = plan_from_query(query, planned.intent, 10);
    plan.prefer_symbol = Some(planned.prefer_symbol);
    let policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    let output = run_recall_with_policy(&plan, &storage, None, nlp.get(), policy)
        .expect("baseline recall runs");
    output
        .hits
        .iter()
        .any(|hit| hit.file.relative_path == golden_file)
}

#[test]
fn bilingual_keys_bridge_renamed_counterparts() {
    let rust = vocab("rust", RUST_BATT);
    let cpp = vocab("cpp", CPP_BATT);
    // Golden pairs, both directions: renamed-but-parallel symbols
    // resolve through the key route (exact spellings cannot match
    // renamed pairs by definition — that is what the key route is
    // for; the identical-spelling control below proves exact-only
    // resolution keeps working where spellings agree).
    for (query_name, golden_name) in [
        ("tally_items", "tallyItems"),
        ("TallyBox", "TallyBox"),
        ("add_items", "addItems"),
    ] {
        let query = find(&rust, query_name);
        let hit = resolve_counterpart(query, &cpp, true)
            .unwrap_or_else(|| panic!("keys route misses rust {query_name}"));
        assert_eq!(hit.name, golden_name, "wrong counterpart for {query_name}");
        let back = find(&cpp, golden_name);
        let forth = resolve_counterpart(back, &rust, true)
            .unwrap_or_else(|| panic!("keys route misses cpp {golden_name}"));
        assert_eq!(forth.name, query_name);
    }
    // Identical spellings resolve without the fuzzy arm: the strip
    // fallback's core stays intact regardless of the lift verdict.
    let tally_box = find(&rust, "TallyBox");
    let exact = resolve_counterpart(tally_box, &cpp, false).expect("exact resolves TallyBox");
    assert_eq!(exact.name, "TallyBox");
}

#[test]
fn homonym_traps_must_not_resolve() {
    let rust = vocab("rust", RUST_BATT);
    let cpp = vocab("cpp", CPP_BATT);
    // H1: same key, different kind (function vs struct).
    assert!(resolve_counterpart(find(&rust, "sync_state"), &cpp, true).is_none());
    assert!(resolve_counterpart(&find(&cpp, "sync_state").clone(), &rust, true).is_none());
    // H2: same key and kind, different scope shape (free vs method).
    assert!(resolve_counterpart(find(&rust, "flush_cache"), &cpp, true).is_none());
    // H3: same key, kind, and scope, disjoint non-empty callees.
    assert!(resolve_counterpart(find(&rust, "prepare"), &cpp, true).is_none());
    assert!(resolve_counterpart(find(&cpp, "prepare"), &rust, true).is_none());
}

#[test]
fn bilingual_lift_gate_with_homonym_guard() {
    // The verdict test: FTS+lemma baseline vs the canonical-key
    // route on renamed goldens, with the homonym traps as the
    // must-not-fire control. Lift with zero fires keeps the route;
    // anything else strips it to exact-names-only.
    let rust_db = GuidanceSearchDb::open_in_memory().expect("db");
    ingest(&rust_db, "rs", "batt.rs", "rust", RUST_BATT);
    let cpp_db = GuidanceSearchDb::open_in_memory().expect("db");
    ingest(&cpp_db, "cc", "batt.cpp", "cpp", CPP_BATT);
    let nlp = LazyNlp::new();

    let goldens = [
        ("tally_items", "batt.cpp"),
        ("add_items", "batt.cpp"),
        ("tallyItems", "batt.rs"),
        ("addItems", "batt.rs"),
    ];
    let mut baseline_found = 0;
    let mut keys_found = 0;
    let rust = vocab("rust", RUST_BATT);
    let cpp = vocab("cpp", CPP_BATT);
    for (query_name, golden_file) in goldens {
        let (query_vocab, target_vocab, target_db) = if golden_file == "batt.cpp" {
            (&rust, &cpp, &cpp_db)
        } else {
            (&cpp, &rust, &rust_db)
        };
        if baseline_hits(target_db, query_name, golden_file, &nlp) {
            baseline_found += 1;
        }
        let query = find(query_vocab, query_name);
        if resolve_counterpart(query, target_vocab, true)
            .is_some_and(|hit| target_vocab.iter().any(|symbol| symbol.name == hit.name))
        {
            keys_found += 1;
        }
        eprintln!("CALIBRATION bilingual query={query_name} golden={golden_file}");
    }
    eprintln!(
        "CALIBRATION bilingual baseline_found={baseline_found} keys_found={keys_found} of {}",
        goldens.len()
    );

    // Homonym guard first: any fire kills the route regardless of lift.
    let homonym_fires = [
        resolve_counterpart(find(&rust, "sync_state"), &cpp, true).is_some(),
        resolve_counterpart(find(&rust, "flush_cache"), &cpp, true).is_some(),
        resolve_counterpart(find(&rust, "prepare"), &cpp, true).is_some(),
    ]
    .into_iter()
    .filter(|fired| *fired)
    .count();
    assert_eq!(homonym_fires, 0, "homonym trap fired — strip the route");

    // Lift: the key route must find goldens the baseline misses.
    assert!(
        keys_found > baseline_found,
        "no bilingual lift (baseline {baseline_found}, keys {keys_found}) — strip the route"
    );
    assert_eq!(
        keys_found,
        goldens.len(),
        "keys route must find every golden"
    );
}

fn evidence_text_of(hit: &crate::search_types::SearchHit) -> String {
    hit.evidence
        .iter()
        .find_map(|evidence| match &evidence.content {
            crate::search_types::FragmentContent::Text { text } => {
                let first = text.lines().next().unwrap_or("").trim();
                (!first.is_empty()).then(|| first.to_string())
            }
            crate::search_types::FragmentContent::Image { .. } => None,
        })
        .unwrap_or_default()
}

#[test]
fn parallel_explain_renders_provenance_tagged_contrast() {
    use fluent_knowledge::contrast::{render_contrast, ContrastRow};
    // Parallel explain: the same behavior asked in both KBs, each
    // answered from its own index; the contrast pairs them by rank
    // with provenance on every row — no synthesis, juxtaposition.
    let rust_db = GuidanceSearchDb::open_in_memory().expect("db");
    ingest(&rust_db, "rs", "batt.rs", "rust", RUST_BATT);
    let cpp_db = GuidanceSearchDb::open_in_memory().expect("db");
    ingest(&cpp_db, "cc", "batt.cpp", "cpp", CPP_BATT);
    let nlp = LazyNlp::new();

    let storage = GuidanceDbStorage::new(&rust_db);
    let planned = QueryPlanner::plan("tally_items", false);
    let mut plan = plan_from_query("tally_items", planned.intent, 5);
    plan.prefer_symbol = Some(planned.prefer_symbol);
    let policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    let rust_hits = run_recall_with_policy(&plan, &storage, None, nlp.get(), policy)
        .expect("rust explain")
        .hits;

    let storage = GuidanceDbStorage::new(&cpp_db);
    let planned = QueryPlanner::plan("tallyItems", false);
    let mut plan = plan_from_query("tallyItems", planned.intent, 5);
    plan.prefer_symbol = Some(planned.prefer_symbol);
    let policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    let cpp_hits = run_recall_with_policy(&plan, &storage, None, nlp.get(), policy)
        .expect("cpp explain")
        .hits;

    // Labels are paths: whole-file fragments carry no symbol
    // metadata, and symbol identity is the bridge test's job, not
    // the layout's. Bodies reuse the shell's first-line rule.
    let rows = |hits: &[crate::search_types::SearchHit], node: &str| -> Vec<ContrastRow> {
        hits.iter()
            .map(|hit| {
                ContrastRow::new(
                    &hit.file.relative_path,
                    &evidence_text_of(hit),
                    &format!("[{node}] {}", hit.file.relative_path),
                )
            })
            .collect()
    };
    let text = render_contrast(
        "tally port",
        "rust",
        &rows(&rust_hits, "rust"),
        "cpp",
        &rows(&cpp_hits, "cpp"),
        0,
    );
    assert!(text.contains("[rust] batt.rs"), "rust provenance: {text}");
    assert!(text.contains("[cpp] batt.cpp"), "cpp provenance: {text}");
    assert!(text.contains("batt.rs"), "rust side renders: {text}");
    assert!(text.contains("batt.cpp"), "cpp side renders: {text}");
    assert!(text.contains("Totals two numbers"), "bodies render: {text}");
}
