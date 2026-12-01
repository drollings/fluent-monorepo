//! The canonical HNSW-backed vector index store.
//!
//! `HnswIndex` owns the cosine-distance `Hnsw` index plus its external-id
//! mapping (`id_map`: HNSW `d_id` → caller node id), and exposes
//! `insert`/`rebuild_from`/`search`/`search_with_ef`/
//! `search_filtered`/`search_filtered_with_ef`/`search_with_ids`/
//! `search_filtered_with_ids`/`save`/`load`/`load_from_dump`/
//! `is_built`/`len`/`id_map_snapshot`/`dims`, plus the free
//! `hnsw_lookup`/`hnsw_lookup_filtered` probe twins. It
//! generalizes the two near-verbatim copies that `GuidanceDb`
//! (`vector-search/src/db.rs`) and coral's `Library`
//! (`coral/src/db/hnsw.rs`) previously each maintained by hand.
//!
//! ## Lock ordering (R9)
//!
//! **Never nested.** `insert` reserves the external id under the id-map
//! guard first, releases it, then takes the index write guard for the point
//! insert; `rebuild_from` builds off-guard and swaps each finished structure
//! in under its own guard in turn; `search`/`search_with_ids` hold only the
//! index read guard across the traversal. A `generation` seqlock (even =
//! stable) spans every multi-structure mutation so readers detect a swap
//! that landed mid-episode and retry once instead of resolving hits against
//! the wrong map. The database connection lock, when held, is taken *after*
//! both index guards (`index → map → conn`). This mirrors the documented
//! discipline in `coral/src/db/hnsw.rs`.
//!
//! ## Search entry points: contract matrix
//!
//! Two cores, nine spellings (all names kept; every wrapper delegates,
//! no behavior differs between a wrapper and its core):
//!
//! | Entry | Core | `ef` | Filter | Empty query / `k == 0` | Unbuilt | Order |
//! |---|---|---|---|---|---|---|
//! | `search` | raw traversal | `default_ef(k)` | none | `vec![]` | `vec![]` | HNSW order |
//! | `search_with_ef` | raw traversal | caller | none | `vec![]` | `vec![]` | HNSW order |
//! | `search_filtered` | raw traversal | `default_ef(k)` | `allowed` (sorted internally) | `vec![]` | `vec![]` | HNSW order |
//! | `search_filtered_with_ef` | raw traversal | caller | `allowed` (sorted internally) | `vec![]` | `vec![]` | HNSW order |
//! | `search_with_ids` | generation-checked resolve | `default_ef(k)` | none | `None` | `None` | HNSW order |
//! | `search_filtered_with_ids` | generation-checked resolve | caller | `allowed` (sorted internally) | `None` | `None` | HNSW order |
//! | `hnsw_lookup` | `search_with_ids` (+ built guard) | `default_ef(k)` | none | `None` | `None` | HNSW order |
//! | `hnsw_lookup_filtered` | `search_filtered_with_ids` (+ built guard) | caller | `allowed` | `None` | `None` | HNSW order |
//!
//! Pairs from the raw core are generation-unqualified: correct only with an
//! external map snapshot taken in the same episode — prefer the
//! generation-checked resolve (or the free `hnsw_lookup` twins, the shape
//! all production call sites compose) whenever ids must belong to one
//! generation. Returned distances are cosine *distance*; each site maps to
//! similarity through `math::distance_to_similarity[_clamped]` /
//! `math::scored_hits`. An empty `allowed` slice recalls nothing (`vec![]`
//! raw, `None` resolved).
//!
//! Brute-force story (one paragraph): the production exact path is the
//! stateless functions `math::knn_brute_force` / `math::knn_brute_force_q8`
//! over caller-borrowed slices — every fallback body calls them. The owned
//! `math::PlainBruteForceIndex<Id>` (plus the `math::VectorIndex`
//! `knn`-returns-`KnnHit` adapter) is the harness/adapter surface for
//! id-keyed candidate lists. The `vector_index::VectorStore` seam
//! (`BruteForceStore` / `HnswVectorIndex`) is test support only — a
//! recall harness and test double with no production callers.

use std::path::Path;
use std::sync::{Mutex, RwLock};

use anndists::dist::DistCosine;
use common_core::sync::{lock, lock_read, lock_write};
use hnsw_rs::api::AnnT;
use hnsw_rs::filter::FilterT;
use hnsw_rs::hnsw::Hnsw;
use hnsw_rs::hnswio::HnswIo;
use serde::{Deserialize, Serialize};

use fluent_db::error::DbError;

/// Upper bound on KNN candidates returned by any HNSW query.
///
/// Fetch cap enforced at both cores: the raw-traversal core truncates
/// `k` before touching the graph, and the default-`ef` wrappers cap `k`
/// before the `ef` math (which would otherwise overflow on absurd `k`).
/// Queries above the bound get the bound — never an error, never a wrap.
pub const MAX_KNN_CANDIDATES: usize = 100_000;

/// Default node count threshold above which a store switches from
/// brute-force to HNSW. Single source for the adaptive dispatch policy.
pub const DEFAULT_HNSW_THRESHOLD: usize = 512;

/// Tunables for the cosine-distance HNSW graph.
///
/// Centralizes the positional-argument contract `make_hnsw` unpacks, so
/// the ordering is decided in exactly one place. Serialized into
/// persistence sidecars so a reload can refuse a mismatched build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HnswParams {
    pub max_nb_connection: usize,
    pub max_layer: usize,
    pub ef_construction: usize,
    pub initial_capacity: usize,
}

impl Default for HnswParams {
    fn default() -> Self {
        Self {
            max_nb_connection: 16,
            max_layer: 16,
            ef_construction: 200,
            initial_capacity: 1024,
        }
    }
}

/// Build a cosine-distance HNSW index from `HnswParams` with a pluggable
/// `initial_capacity`.
///
/// Centralizes the positional-argument unpacking so the
/// (max_nb_connection, initial_capacity, max_layer, ef_construction,
/// DistCosine) ordering is decided in exactly one place.
#[must_use]
pub fn make_hnsw(p: &HnswParams, initial_capacity: usize) -> Hnsw<'static, f32, DistCosine> {
    Hnsw::<f32, DistCosine>::new(
        p.max_nb_connection,
        initial_capacity,
        p.max_layer,
        p.ef_construction,
        DistCosine,
    )
}

/// Single adaptive-dispatch policy for HNSW-vs-brute-force routing.
///
/// This is a policy, not an index: it owns the threshold and answers whether
/// a store of `len` vectors should consult a built HNSW graph. The one
/// threshold source is [`DEFAULT_HNSW_THRESHOLD`]; there is no second
/// threshold type — call sites reuse `HnswParams`/`DEFAULT_HNSW_THRESHOLD`
/// through this struct.
///
/// Axis: **`[B]` cost/recall only.** This gate measures corpus scale (where the
/// HNSW approximation pays off — recall≥0.95 at N≥512). It is NOT a
/// confidence signal and must never gate verification, persistence, or
/// frontier escalation (those are `[A]`/`[B]`-outcome decisions owned by the
/// calibrated workflow/rubric gates).
///
/// [`DEFAULT_HNSW_THRESHOLD`]: crate::hnsw::DEFAULT_HNSW_THRESHOLD
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptiveHnsw {
    /// Corpus size above which a built HNSW graph is consulted. Strict `>`:
    /// `len == threshold` stays brute-force.
    pub threshold: usize,
}

impl AdaptiveHnsw {
    /// Policy with an explicit threshold (tests, unusual corpora).
    pub fn new(threshold: usize) -> Self {
        Self { threshold }
    }

    /// Nodes corpus policy (router node store, generic `VectorDocStore`
    /// scale tier). Same threshold as the default until the calibration
    /// sweep measures each corpus crossover separately — the name is the
    /// per-corpus hook, not a second value.
    pub fn for_nodes() -> Self {
        Self::default()
    }

    /// Fragments corpus policy (guidance blob-scan scale tier). Same
    /// threshold as the default until the calibration sweep measures
    /// each corpus crossover separately.
    pub fn for_fragments() -> Self {
        Self::default()
    }

    /// Whether a store holding `len` vectors should use its built HNSW graph
    /// (`len > threshold`).
    pub fn should_use_built(&self, len: usize) -> bool {
        len > self.threshold
    }

    /// Query-time dispatch: probe HNSW iff the index is built *and* the corpus
    /// is above threshold. `false` means "take the call-site brute-force
    /// fallback" — the fallback bodies stay call-site code, this only
    /// answers which path to take.
    ///
    /// Delegates to [`AdaptiveHnsw::dispatch_detailed`] with no drift:
    /// exactly "detailed says `Hnsw`" — no second policy.
    pub fn dispatch(&self, hnsw_built: bool, len: usize) -> bool {
        matches!(
            self.dispatch_detailed(hnsw_built, len, false),
            Dispatch::Hnsw
        )
    }

    /// Detailed dispatch verdict: which recall path serves this query.
    /// COST axis only — never a quality or confidence claim. `drift`
    /// marks detected graph/corpus divergence (insert-time dimension
    /// skips): with drift a built graph is `VerifyRequired` (serve brute
    /// force, schedule an ensure/rebuild), never served directly. Unbuilt
    /// or below threshold is `BruteForce` regardless of drift — nothing
    /// stale to verify.
    pub fn dispatch_detailed(&self, hnsw_built: bool, len: usize, drift: bool) -> Dispatch {
        if !hnsw_built {
            return Dispatch::BruteForce;
        }
        if drift {
            return Dispatch::VerifyRequired;
        }
        if self.should_use_built(len) {
            Dispatch::Hnsw
        } else {
            Dispatch::BruteForce
        }
    }
}

/// Query-time dispatch verdict: which recall path serves this query.
/// Returned by [`AdaptiveHnsw::dispatch_detailed`]; matched at the call
/// site, never arithmetized or persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    /// Probe the built HNSW graph (above threshold, no drift).
    Hnsw,
    /// Take the call-site exact brute-force fallback.
    BruteForce,
    /// The graph exists but drift was detected: serve brute force AND
    /// schedule an ensure/rebuild. Producer-self-doubt axis — a
    /// fail-safe signal, never a served path.
    VerifyRequired,
}

impl Default for AdaptiveHnsw {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_HNSW_THRESHOLD,
        }
    }
}

/// A single HNSW index handle — the named index path owned by a store (e.g.
/// the router's `ChartStore` workflow_library index). The `vector-search`
/// crate is the canonical home for the HNSW surface (`HnswIndex`,
/// `hnsw_lookup`), and this handle is plain data (no router dependency) so
/// it belongs with that surface. Consume it as
/// `vector_search::hnsw::HnswIndexHandle` directly.
#[derive(Debug, Clone)]
pub struct HnswIndexHandle {
    pub name: String,
    pub path: String,
}

/// Search-time `ef` default: over-search factor 4 with a floor of 64 so
/// small-k queries keep recall. Single home for the formula every
/// search entry point delegates to.
#[must_use]
pub fn default_ef(k: usize) -> usize {
    (k * 4).max(64)
}

/// Sort + dedupe a `d_id` allow-list for the filtered traversal core.
/// `None` stays unfiltered; `Some([])` stays empty (the cores map it to
/// `vec![]` / `None` respectively — never to unfiltered).
fn normalize_allow(allowed: Option<&[usize]>) -> Option<Vec<usize>> {
    allowed.map(|a| {
        let mut v = a.to_vec();
        v.sort_unstable();
        v.dedup();
        v
    })
}

/// Build-time distance tag stamped into persistence sidecars.
/// Compared on load; anything else refuses instead of misreading.
pub const HNSW_DISTANCE: &str = "cosine";

/// Build identity for a persisted index. Callers persist the meta they
/// built with and pass it back on load; any field mismatch refuses —
/// a stale or foreign dump never loads silently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HnswMeta {
    /// Embedding dimensionality (the distance kernel asserts on mismatch).
    pub dims: usize,
    /// Graph build parameters.
    pub params: HnswParams,
    /// Distance tag; always [`HNSW_DISTANCE`] from honest constructors.
    pub dist: String,
}

impl HnswMeta {
    /// Describe an index build for later validation on load.
    #[must_use]
    pub fn new(dims: usize, params: HnswParams) -> Self {
        Self {
            dims,
            params,
            dist: HNSW_DISTANCE.to_string(),
        }
    }
}

/// What `save` wrote: the basename the dump actually landed under plus
/// the descriptor to present back to [`HnswIndex::load`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedHnsw {
    /// Basename the dump was written under (deterministic for
    /// in-memory builds; minted only for mmap-backed sources).
    pub basename: String,
    /// Descriptor recorded in the sidecar; pass back to `load`.
    pub meta: HnswMeta,
    /// Points in the index at save time.
    pub len: usize,
}

/// On-disk sidecar beside the `.hnsw.graph` / `.hnsw.data` pair.
/// Private: callers speak [`HnswMeta`], never this shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HnswSidecar {
    meta: HnswMeta,
    id_map: Vec<i64>,
}

/// Persistence failures. Every variant is explicit and terminal:
/// a refused or failed load means "rebuild from the store" (SQLite
/// stays the source of truth; dumps are a cold-start cache).
#[derive(Debug, thiserror::Error)]
pub enum HnswPersistError {
    /// The index has nothing worth persisting, the descriptor drifted,
    /// files are absent, or the dump fails structural checks.
    #[error("refused: {0}")]
    Refused(String),
    /// Filesystem failure writing the dump or sidecar.
    #[error("io: {0}")]
    Io(String),
    /// `hnsw_rs` rejected the load.
    #[error("load failed: {0}")]
    Load(String),
    /// The index kept mutating under the save episode; retry.
    #[error("busy: index mutating, retry")]
    Busy,
}

impl From<std::io::Error> for HnswPersistError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<serde_json::Error> for HnswPersistError {
    fn from(error: serde_json::Error) -> Self {
        Self::Io(format!("sidecar serialize: {error}"))
    }
}

/// A generic HNSW-backed vector index with external-id mapping.
///
/// The index is built lazily on first `insert` (mirroring the historical
/// `get_or_insert_with` behavior) and wholesale-rebuilt by `rebuild_from`.
///
/// Concurrency: a `generation` seqlock (even = stable) guards torn reads.
/// Writers bump it odd before mutating either structure and even after both
/// are swapped; readers (`search_with_ids`) snapshot it around the
/// traverse-then-resolve episode and retry once on a mismatch, degrading to
/// the caller's brute-force fallback (`None`) when the race persists. No
/// lock is ever held across the index traversal.
#[derive(Default)]
pub struct HnswIndex {
    hnsw: RwLock<Option<Hnsw<'static, f32, DistCosine>>>,
    id_map: Mutex<Vec<i64>>,
    generation: std::sync::atomic::AtomicU64,
    /// Embedding dimensionality, first-wins. Mixed-dimension points
    /// already break the distance kernel; recording the first shape
    /// lets persistence fail closed instead of misreading.
    dims: std::sync::atomic::AtomicUsize,
}

impl std::fmt::Debug for HnswIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HnswIndex")
            .field("built", &self.is_built())
            .field("len", &self.len())
            .finish()
    }
}

impl HnswIndex {
    /// An empty, unbuilt index.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert `node_id` with embedding `embedding`, creating the index on
    /// first use. Returns the external index (`d_id`) assigned to the point.
    ///
    /// Lock order: `id_map`, then `hnsw` (write) — briefly, never nested.
    /// The external id is reserved under the `id_map` lock first so the
    /// point insert never holds one guard while acquiring the other; the
    /// generation seqlock spans both mutations so concurrent readers retry
    /// instead of resolving a half-inserted point.
    pub fn insert(&self, node_id: i64, embedding: &[f32]) -> usize {
        use std::sync::atomic::Ordering;
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.dims
            .compare_exchange(0, embedding.len(), Ordering::AcqRel, Ordering::Acquire)
            .ok();
        let external_id = {
            let mut id_map = lock(&self.id_map);
            let idx = id_map.len();
            id_map.push(node_id);
            idx
        };

        {
            let mut guard = lock_write(&self.hnsw);
            let hnsw = guard.get_or_insert_with(|| {
                let p = HnswParams::default();
                make_hnsw(&p, p.initial_capacity)
            });
            hnsw.insert((embedding, external_id));
        }

        self.generation.fetch_add(1, Ordering::AcqRel);
        external_id
    }
    /// Rebuild the index from a table scan of `(node_id, embedding_blob)`
    /// rows. `decode` turns each blob into an `Option<Vec<f32>>` embedding —
    /// `None` (or an empty vector) skips the row. Returns the total number of
    /// rows examined (matching the historical `rows.len()` return).
    ///
    /// Rows stream straight from the caller's iterator — decoded inline, no
    /// intermediate collection (the index grows from `initial_capacity` as
    /// points arrive). Lock order: neither guard is held during the build;
    /// the finished structures swap in under each guard in turn, inside one
    /// generation-seqlock episode.
    pub fn rebuild_from(
        &self,
        rows: impl Iterator<Item = (i64, Vec<u8>)>,
        decode: fn(&[u8]) -> Option<Vec<f32>>,
    ) -> Result<usize, DbError> {
        use std::sync::atomic::Ordering;
        let p = HnswParams::default();
        let hnsw = make_hnsw(&p, p.initial_capacity);

        let mut id_map = Vec::new();
        let mut examined = 0;
        let mut dims = 0_usize;
        for (node_id, blob) in rows {
            examined += 1;
            if let Some(embedding) = decode(&blob) {
                if embedding.is_empty() {
                    continue;
                }
                if dims == 0 {
                    dims = embedding.len();
                }
                hnsw.insert((&embedding, id_map.len()));
                id_map.push(node_id);
            }
        }

        self.generation.fetch_add(1, Ordering::AcqRel);
        *lock_write(&self.hnsw) = Some(hnsw);
        *lock(&self.id_map) = id_map;
        self.dims.store(dims, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);

        Ok(examined)
    }

    /// Approximate nearest-neighbour search. Returns `(external idx, distance)`
    /// pairs — resolve each `idx` through `id_map` to recover the caller's
    /// node id.
    ///
    /// Only the index read guard is held, and only for the traversal itself
    /// — never the id-map guard alongside it. Pairs from a bare `search`
    /// are therefore generation-qualified: a concurrent `rebuild_from` may
    /// have swapped the map they resolve against. Prefer
    /// [`HnswIndex::search_with_ids`] (or [`hnsw_lookup`]), which re-checks
    /// the generation and retries, when the ids must belong to one
    /// generation.
    pub fn search(&self, query: &[f32], k: usize) -> Vec<(usize, f32)> {
        let k = k.min(MAX_KNN_CANDIDATES);
        self.search_with_ef(query, k, default_ef(k))
    }

    /// [`HnswIndex::search`] with an explicit search-time `ef`. Larger `ef`
    /// widens the beam (better recall, slower); the default covers
    /// the calibrated operating point — sweep it against brute force
    /// before changing (see `benches/hnsw_vs_brute.rs`).
    ///
    /// Delegates to the raw-traversal core with no filter (`search_filter`
    /// with no filter is the same code path as `search` — verified against
    /// the vendored sources — so the delegation is behavior-identical).
    pub fn search_with_ef(&self, query: &[f32], k: usize, ef: usize) -> Vec<(usize, f32)> {
        self.traverse_with_ef(query, k, ef, None)
    }

    /// Core 1 — raw traversal shared by every list-returning entry point.
    /// Guards the probe, normalizes the allow-list, and runs one traversal
    /// under the index read guard. Generation-unqualified by design (see
    /// the contract matrix): the checked core below brackets this same
    /// traversal with generation loads.
    fn traverse_with_ef(
        &self,
        query: &[f32],
        k: usize,
        ef: usize,
        allowed: Option<&[usize]>,
    ) -> Vec<(usize, f32)> {
        let k = k.min(MAX_KNN_CANDIDATES);
        if query.is_empty() || k == 0 {
            return Vec::new();
        }
        let allow = normalize_allow(allowed);
        if allow.as_ref().is_some_and(Vec::is_empty) {
            return Vec::new();
        }
        let guard = lock_read(&self.hnsw);
        let Some(hnsw) = guard.as_ref() else {
            return Vec::new();
        };
        let filter = allow.as_ref().map(|v| v as &dyn FilterT);
        hnsw.search_filter(query, k, ef, filter)
            .into_iter()
            .map(|n| (n.d_id, n.distance))
            .collect()
    }

    /// Filtered approximate search: only points whose `d_id` is in
    /// `allowed` (sorted internally) can surface. `None` means
    /// unfiltered (identical to [`HnswIndex::search`]); an empty slice
    /// recalls nothing. The filter applies inside the traversal *and*
    /// hnsw_rs post-filters the final slice, so excluded points never
    /// leak through.
    pub fn search_filtered(
        &self,
        query: &[f32],
        k: usize,
        allowed: Option<&[usize]>,
    ) -> Vec<(usize, f32)> {
        let k = k.min(MAX_KNN_CANDIDATES);
        self.search_filtered_with_ef(query, k, default_ef(k), allowed)
    }

    /// [`HnswIndex::search_filtered`] with an explicit search-time `ef`.
    ///
    /// Delegates to the raw-traversal core.
    pub fn search_filtered_with_ef(
        &self,
        query: &[f32],
        k: usize,
        ef: usize,
        allowed: Option<&[usize]>,
    ) -> Vec<(usize, f32)> {
        self.traverse_with_ef(query, k, ef, allowed)
    }

    /// Traverse the index and resolve hits to caller keys in one
    /// generation-checked episode: snapshot the generation, traverse under
    /// the index read guard, snapshot the id map, and re-check the
    /// generation. On a mismatch (a rebuild or insert landed mid-episode)
    /// retry once, then return `None` — the caller takes its exact
    /// brute-force fallback through the existing `None` semantics, with no
    /// new fallback protocol. `None` also covers the unbuilt/empty index
    /// and fully unresolvable hits, exactly as before.
    pub fn search_with_ids(&self, query: &[f32], k: usize) -> Option<Vec<(i64, f32)>> {
        let k = k.min(MAX_KNN_CANDIDATES);
        self.search_filtered_with_ids(query, k, default_ef(k), None)
    }

    /// Generation-checked filtered recall: the [`HnswIndex::search_filtered`] traversal
    /// inside the [`HnswIndex::search_with_ids`] episode. `allowed` filters by `d_id`
    /// (see [`HnswIndex::search_filtered`]); `None` unfiltered.
    pub fn search_filtered_with_ids(
        &self,
        query: &[f32],
        k: usize,
        ef: usize,
        allowed: Option<&[usize]>,
    ) -> Option<Vec<(i64, f32)>> {
        use std::sync::atomic::Ordering;
        for _ in 0..2 {
            let generation = self.generation.load(Ordering::Acquire);
            if generation % 2 != 0 {
                continue; // a writer is mid-mutation; retry once
            }
            let allow = normalize_allow(allowed);
            if allow.as_ref().is_some_and(Vec::is_empty) {
                return None;
            }
            // Core 2 — generation-checked resolve: the raw-traversal core
            // runs inside the episode (its read guard is released before
            // the map guard below, so `index → map` order holds); an empty
            // traversal degrades to `None` through the tail below, exactly
            // as the previous inline traversal did.
            let hits: Vec<(usize, f32)> = self.traverse_with_ef(query, k, ef, allow.as_deref());
            // Resolve only the hits under a short id-map guard — no
            // full-map clone. The index read guard is already released, so
            // the `index → map` lock order holds and the map is never held
            // across the traversal.
            let resolved: Vec<(i64, f32)> = {
                let id_map = lock(&self.id_map);
                hits.into_iter()
                    .filter_map(|(d_id, distance)| id_map.get(d_id).map(|key| (*key, distance)))
                    .collect()
            };
            if self.generation.load(Ordering::Acquire) != generation {
                continue; // swapped mid-episode; retry once
            }
            if resolved.is_empty() {
                return None;
            }
            return Some(resolved);
        }
        None
    }

    /// Whether the index has been built (any `insert`/`rebuild_from` ran).
    pub fn is_built(&self) -> bool {
        lock_read(&self.hnsw).is_some()
    }

    /// Number of points currently in the index.
    pub fn len(&self) -> usize {
        lock_read(&self.hnsw).as_ref().map_or(0, Hnsw::get_nb_point)
    }

    /// Whether the index contains no points.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A snapshot of the external-id map (`d_id` → caller node id).
    pub fn id_map_snapshot(&self) -> Vec<i64> {
        lock(&self.id_map).clone()
    }

    /// Embedding dimensionality recorded at first insert (0 when empty).
    /// Mixed-dimension points break the distance kernel, so the first
    /// shape wins and persistence validates against it.
    pub fn dims(&self) -> usize {
        use std::sync::atomic::Ordering;
        self.dims.load(Ordering::Acquire)
    }

    /// Persist the graph plus an id-map sidecar for a fast cold start.
    /// The dump is deterministic for in-memory builds (overwrite mode);
    /// the sidecar carries the descriptor and the `d_id` map so
    /// [`HnswIndex::load`] can refuse drift instead of misreading.
    /// Concurrent mutation during the dump is detected via the
    /// generation seqlock and retried once, then reported as busy.
    pub fn save<P: AsRef<Path>>(
        &self,
        dir: P,
        basename: &str,
    ) -> Result<SavedHnsw, HnswPersistError> {
        use std::sync::atomic::Ordering;
        if !self.is_built() {
            return Err(HnswPersistError::Refused("index is empty".to_string()));
        }
        let dims = self.dims.load(Ordering::Acquire);
        if dims == 0 {
            return Err(HnswPersistError::Refused("unknown dims".to_string()));
        }
        for _ in 0..2 {
            let generation = self.generation.load(Ordering::Acquire);
            if generation % 2 != 0 {
                std::thread::yield_now();
                continue;
            }
            let dumped: Option<(String, Vec<i64>)> = {
                let guard = lock_read(&self.hnsw);
                let Some(hnsw) = guard.as_ref() else {
                    return Err(HnswPersistError::Refused("index is empty".to_string()));
                };
                match hnsw.file_dump(dir.as_ref(), basename) {
                    Ok(actual) => Some((actual, lock(&self.id_map).clone())),
                    Err(error) => return Err(HnswPersistError::Load(error.to_string())),
                }
            };
            let Some((actual, id_map)) = dumped else {
                continue;
            };
            if self.generation.load(Ordering::Acquire) != generation {
                let _ = std::fs::remove_file(dir.as_ref().join(format!("{actual}.hnsw.graph")));
                let _ = std::fs::remove_file(dir.as_ref().join(format!("{actual}.hnsw.data")));
                continue;
            }
            let meta = HnswMeta::new(dims, HnswParams::default());
            let sidecar = HnswSidecar {
                meta: meta.clone(),
                id_map: id_map.clone(),
            };
            let sidecar_path = dir.as_ref().join(format!("{actual}.hnsw.meta.json"));
            std::fs::write(&sidecar_path, serde_json::to_string_pretty(&sidecar)?)?;
            return Ok(SavedHnsw {
                basename: actual,
                meta,
                len: id_map.len(),
            });
        }
        Err(HnswPersistError::Busy)
    }

    /// Reload a dump written by [`HnswIndex::save`]. The sidecar must
    /// parse and match `expected` exactly (dims, params, distance);
    /// anything else refuses — the caller rebuilds from the store.
    /// The loader is intentionally leaked: `load_hnsw` borrows it for
    /// the graph's lifetime, and one small struct per loaded index
    /// (freed at process exit) keeps the borrow sound without unsafe.
    ///
    /// When to use which: [`HnswIndex::load`] (this constructor) for a
    /// cold start on a fresh handle — open, load, serve. Prefer
    /// [`HnswIndex::load_from_dump`] when the handle already exists
    /// (long-lived processes, ensure paths): it installs in place
    /// inside one generation episode instead of replacing the handle.
    pub fn load<P: AsRef<Path>>(
        dir: P,
        basename: &str,
        expected: &HnswMeta,
    ) -> Result<Self, HnswPersistError> {
        let sidecar_path = dir.as_ref().join(format!("{basename}.hnsw.meta.json"));
        let raw = std::fs::read_to_string(&sidecar_path).map_err(|_| {
            HnswPersistError::Refused(format!("no sidecar at {}", sidecar_path.display()))
        })?;
        let sidecar: HnswSidecar = serde_json::from_str(&raw)
            .map_err(|error| HnswPersistError::Refused(format!("sidecar corrupt: {error}")))?;
        if &sidecar.meta != expected {
            return Err(HnswPersistError::Refused(format!(
                "descriptor mismatch: dump is {:?}, expected {:?}",
                sidecar.meta, expected
            )));
        }
        for suffix in ["hnsw.graph", "hnsw.data"] {
            let path = dir.as_ref().join(format!("{basename}.{suffix}"));
            if std::fs::metadata(&path).is_err() {
                return Err(HnswPersistError::Refused(format!(
                    "dump file missing: {}",
                    path.display()
                )));
            }
        }
        let loader: &'static mut HnswIo = Box::leak(Box::new(HnswIo::new(dir.as_ref(), basename)));
        let graph: Hnsw<'static, f32, DistCosine> = loader
            .load_hnsw()
            .map_err(|error| HnswPersistError::Load(error.to_string()))?;
        if graph.get_nb_point() != sidecar.id_map.len() {
            return Err(HnswPersistError::Refused(format!(
                "graph holds {} points but sidecar maps {}",
                graph.get_nb_point(),
                sidecar.id_map.len()
            )));
        }
        Ok(Self {
            hnsw: RwLock::new(Some(graph)),
            id_map: Mutex::new(sidecar.id_map),
            generation: std::sync::atomic::AtomicU64::new(0),
            dims: std::sync::atomic::AtomicUsize::new(sidecar.meta.dims),
        })
    }

    /// Install a persisted dump into this index in place — the load
    /// counterpart to [`HnswIndex::rebuild_from`]'s swap discipline. Validates
    /// exactly like [`HnswIndex::load`], then swaps the graph + id map inside one
    /// generation-seqlock episode and resets dims. Returns the point
    /// count. Readers see either the old graph or the new one, never
    /// a mix; concurrent inserts race the swap and resolve via the
    /// caller's verify step (same contract as a rebuild).
    ///
    /// When to use which: this method for refreshing a live handle
    /// (ensure, long-lived processes); the [`HnswIndex::load`]
    /// constructor for cold-starting a fresh handle.
    pub fn load_from_dump<P: AsRef<Path>>(
        &self,
        dir: P,
        basename: &str,
        expected: &HnswMeta,
    ) -> Result<usize, HnswPersistError> {
        let loaded = Self::load(dir, basename, expected)?;
        let n = loaded.len();
        let Self {
            hnsw,
            id_map,
            generation: _,
            dims,
        } = loaded;
        use std::sync::atomic::Ordering;
        self.generation.fetch_add(1, Ordering::AcqRel);
        *lock_write(&self.hnsw) = hnsw.into_inner().expect("fresh loader lock");
        *lock(&self.id_map) = id_map.into_inner().expect("fresh map lock");
        self.dims
            .store(dims.load(Ordering::Acquire), Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        Ok(n)
    }
}

/// Probe a possibly-unbuilt [`HnswIndex`], resolving external ids to the
/// caller keys the index was built with.
///
/// The one shared HNSW-then-brute-force stanza. Returns `Some((key,
/// distance))` pairs in HNSW order (cosine distance, NOT similarity — each
/// site applies its own `1 - dist` mapping), or `None` when the caller must
/// use its exact brute-force fallback: the index is unbuilt, the probe is
/// empty (`k == 0`, malformed query), or no hit resolves through the id map.
///
/// Deliberately lookup-only: the fallback bodies stay call-site code because
/// sort/truncate/re-score/filter semantics differ per store (unifying them
/// would be a behavior change). Compose as
/// `hnsw_lookup(...).map_or_else(fallback, scored)` — see
/// `node_store::knn_search`, `charts::store::search`,
/// `ledger::workflow_store::nearest` for the three production shapes.
pub fn hnsw_lookup(hnsw: &HnswIndex, query: &[f32], k: usize) -> Option<Vec<(i64, f32)>> {
    if !hnsw.is_built() {
        return None;
    }
    if query.is_empty() || k == 0 {
        // Malformed probe: an empty query panics inside the distance kernel
        // (dim assertion), so short-circuit to the brute-force fallback
        // signal instead of touching the index.
        return None;
    }
    // One generation-checked traverse-and-resolve episode (no second full
    // `id_map_snapshot` clone): the lookup resolves against the same map
    // generation it traversed.
    hnsw.search_with_ids(query, k)
}

/// Filtered variant of [`hnsw_lookup`]: only `d_id`s in `allowed` (an
/// allow-list the caller maps from its own file/scope filter before
/// calling) can surface. Same fallback contract: `None` means the
/// caller takes its exact brute-force fallback.
pub fn hnsw_lookup_filtered(
    hnsw: &HnswIndex,
    query: &[f32],
    k: usize,
    ef: usize,
    allowed: Option<&[usize]>,
) -> Option<Vec<(i64, f32)>> {
    if !hnsw.is_built() {
        return None;
    }
    if query.is_empty() || k == 0 {
        return None;
    }
    match allowed {
        Some([]) => None,
        _ => hnsw.search_filtered_with_ids(query, k, ef, allowed),
    }
}

/// [`vector_seam::VectorSearch`] over the cosine graph: the HNSW leg of the
/// backend conformance suite. Distances map to similarity at the seam
/// (`distance_to_similarity`); dimension mismatches skip at the door so a
/// mixed corpus can neither poison nor panic the graph.
impl vector_seam::VectorSearch for HnswIndex {
    fn insert(&self, node_id: i64, embedding: &[f32]) {
        let dims = self.dims();
        if dims != 0 && embedding.len() != dims {
            return;
        }
        HnswIndex::insert(self, node_id, embedding);
    }

    fn search(&self, query: &[f32], k: usize) -> Vec<(i64, f32)> {
        if query.is_empty() || k == 0 {
            return Vec::new();
        }
        let dims = self.dims();
        if dims != 0 && query.len() != dims {
            return Vec::new();
        }
        hnsw_lookup(self, query, k)
            .map(|resolved| crate::math::scored_hits(resolved, crate::math::distance_to_similarity))
            .unwrap_or_default()
    }

    fn len(&self) -> usize {
        HnswIndex::len(self)
    }
}

#[cfg(test)]
#[path = "../tests/hnsw.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/hnsw_persist.rs"]
mod persist_tests;

#[cfg(test)]
#[path = "../tests/hnsw_concurrent.rs"]
mod hnsw_concurrent_tests;

#[cfg(test)]
#[path = "../tests/hnsw_fragment_agreement.rs"]
mod hnsw_fragment_agreement_tests;

#[cfg(test)]
#[path = "../tests/hnsw_delegation.rs"]
mod hnsw_delegation_tests;

#[cfg(test)]
#[path = "../tests/hnsw_policy.rs"]
mod hnsw_policy_tests;

#[cfg(test)]
#[path = "../tests/hnsw_crossover.rs"]
mod hnsw_crossover_probe;

#[cfg(test)]
#[path = "../tests/hnsw_build_params.rs"]
mod hnsw_build_params_probe;

#[cfg(test)]
#[path = "../tests/seam_conformance.rs"]
mod seam_conformance_tests;
