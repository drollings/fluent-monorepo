//! Bidirectional external-key index for position-keyed HNSW graphs.
//!
//! `HnswIndex` stays position-keyed (the traversed `d_id` IS the key);
//! this is the reusable identity sidecar any TEXT-keyed (or otherwise
//! keyed) corpus needs: forward positions, reverse lookup for
//! allow-list translation, and per-position content hashes for
//! verify-by-hash. Guidance's fragment maps migrate onto this instead
//! of hand-rolling the triple.

use std::collections::HashMap;
use std::hash::Hash;

/// Position-keyed identity triple: `position -> key`, `key -> position`,
/// `position -> content hash`. Mutations swap as one unit under the
/// caller's guard so readers never see a torn triple.
#[derive(Debug, Default)]
pub struct KeyIndex<K> {
    positions: Vec<K>,
    reverse: HashMap<K, usize>,
    hashes: Vec<[u8; 32]>,
}

impl<K: Eq + Hash + Clone> KeyIndex<K> {
    /// An empty index.
    pub fn new() -> Self {
        Self {
            positions: Vec::new(),
            reverse: HashMap::new(),
            hashes: Vec::new(),
        }
    }

    /// Append `key` with its content `hash`; returns the position
    /// assigned (`len()` before the push). A repeated key supersedes
    /// translation (latest position wins) while old positions keep
    /// resolving — their hashes no longer match, so verify drops them.
    pub fn insert(&mut self, key: K, hash: [u8; 32]) -> usize {
        let position = self.positions.len();
        self.reverse.insert(key.clone(), position);
        self.positions.push(key);
        self.hashes.push(hash);
        position
    }

    /// Key at `position`, or `None` when out of range.
    #[must_use]
    pub fn resolve(&self, position: usize) -> Option<&K> {
        self.positions.get(position)
    }

    /// Latest position for `key`, or `None` when absent (the
    /// allow-list translation miss: skip, never error).
    #[must_use]
    pub fn lookup(&self, key: &K) -> Option<usize> {
        self.reverse.get(key).copied()
    }

    /// True iff the stored hash at `position` equals `hash`
    /// (OOB positions never match — stale, not wrong).
    #[must_use]
    pub fn hash_matches(&self, position: usize, hash: &[u8; 32]) -> bool {
        self.hashes
            .get(position)
            .is_some_and(|stored| stored == hash)
    }

    /// Replace the hash at the latest position for `key` (re-ingest
    /// update-in-place: no growth, position stable). Returns the
    /// position, or `None` when the key is absent (caller inserts).
    pub fn set_hash(&mut self, key: &K, hash: [u8; 32]) -> Option<usize> {
        let position = *self.reverse.get(key)?;
        self.hashes[position] = hash;
        Some(position)
    }

    /// Remove `key` and its position/hash (swap-remove compaction:
    /// the last entry moves into the hole, and its reverse map is
    /// repointed — iteration stays dense and deterministic). Returns
    /// the removed position, or `None` when absent. Callers holding
    /// parallel vectors drop the same position to stay aligned.
    pub fn remove(&mut self, key: &K) -> Option<usize> {
        let position = self.reverse.remove(key)?;
        let last = self.positions.len() - 1;
        self.positions.swap_remove(position);
        self.hashes.swap_remove(position);
        if position != last {
            let moved = self.positions[position].clone();
            self.reverse.insert(moved, position);
        }
        Some(position)
    }

    /// Number of positions held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.positions.len()
    }

    /// True when no positions are held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }

    /// Position-ordered keys (manifest + snapshot source).
    #[must_use]
    pub fn keys(&self) -> &[K] {
        &self.positions
    }

    /// Position-ordered content hashes, parallel to [`KeyIndex::keys`].
    #[must_use]
    pub fn hashes(&self) -> &[[u8; 32]] {
        &self.hashes
    }

    /// Drop all three maps together (never a partial tear-down).
    pub fn clear(&mut self) {
        self.positions.clear();
        self.reverse.clear();
        self.hashes.clear();
    }

    /// Install a validated `(keys, hashes)` pair (persistence
    /// restore path). Length mismatch refuses with `false` and
    /// leaves the installed maps untouched.
    pub fn restore(&mut self, keys: Vec<K>, hashes: Vec<[u8; 32]>) -> bool {
        if keys.len() != hashes.len() {
            return false;
        }
        self.reverse.clear();
        for (position, key) in keys.iter().enumerate() {
            self.reverse.insert(key.clone(), position);
        }
        self.positions = keys;
        self.hashes = hashes;
        true
    }
}

#[cfg(test)]
#[path = "../tests/key_index.rs"]
mod key_index_tests;
