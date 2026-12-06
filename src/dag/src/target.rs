use bitvec::vec::BitVec;
use bon::Builder;
use common_core::registry::KeyedRegistry;
pub use fluent_types::{ExecutorKind, TargetType};
use internment::ArcIntern;
use std::collections::{HashMap, HashSet};

use crate::error::RegistryError;

/// Resolver-plane record: bitset capabilities plus identity.
///
/// `depends`/`provides` are `BitVec` indexed by [`CapabilityInterner`]
/// bit index (compact, O(1) membership). Execution-plane [`WvrWorkUnit`]s use
/// `Vec<ArcIntern<str>>` for the same names instead.
/// `executor` records the intended runtime (`Native` for yamake-loaded
/// targets); dispatch reads it, the resolver itself does not execute.
#[derive(Debug, Clone, Builder)]
#[builder(start_fn = new)]
pub struct Target {
    pub id: i64,
    pub name: ArcIntern<str>,
    pub target_type: TargetType,
    pub executor: ExecutorKind,
    pub depends: BitVec,
    pub provides: BitVec,
    #[builder(default)]
    pub command: String,
    #[builder(default = false)]
    pub essential: bool,
}

#[derive(Debug, Clone)]
pub struct TargetRegistry {
    targets: Vec<Target>,
    by_name: KeyedRegistry<ArcIntern<str>, usize>,
    by_bit_index: HashMap<usize, usize>,
    providers: HashMap<usize, Vec<usize>>,
}

impl TargetRegistry {
    pub fn new() -> Self {
        Self {
            targets: Vec::new(),
            by_name: KeyedRegistry::new(),
            by_bit_index: HashMap::new(),
            providers: HashMap::new(),
        }
    }

    pub fn register(&mut self, target: Target) -> Result<(), RegistryError> {
        // First-wins via `KeyedRegistry::try_insert`: check and store are one
        // map operation so a duplicate can never overwrite the winner.
        // `id as usize` would silently wrap a negative id into a huge index.
        if target.id < 0 {
            return Err(RegistryError::NegativeTargetId(target.id));
        }
        let bit_idx = target.id as usize;
        // `insert` would silently overwrite the previous owner.
        if let Some(&existing) = self.by_bit_index.get(&bit_idx) {
            return Err(RegistryError::DuplicateBitIndex {
                index: bit_idx,
                name: self.targets[existing].name.to_string(),
            });
        }
        let idx = self.targets.len();
        if self.by_name.try_insert(target.name.clone(), idx).is_err() {
            return Err(RegistryError::DuplicateTarget {
                name: target.name.to_string(),
            });
        }
        self.by_bit_index.insert(bit_idx, idx);
        // Store Vec position (not target id): capability and target-id spaces
        // are both `usize` and must never be conflated.
        for cap_idx in target.provides.iter_ones() {
            self.providers.entry(cap_idx).or_default().push(idx);
        }
        self.targets.push(target);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&Target> {
        let interned: ArcIntern<str> = ArcIntern::from(name);
        self.by_name.get(&interned).map(|&idx| &self.targets[idx])
    }

    pub fn get_by_bit_index(&self, bit_idx: usize) -> Option<&Target> {
        // `bit_idx` is `id as usize` (sparse); Vec positions must never be
        // passed here — there is no `get_by_index` by design.
        self.by_bit_index
            .get(&bit_idx)
            .map(|&idx| &self.targets[idx])
    }

    pub fn get_providers(&self, capability_bit_index: usize) -> Vec<&Target> {
        self.providers
            .get(&capability_bit_index)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|idx| self.targets.get(*idx))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn find_providers(&self, required: &BitVec) -> Vec<&Target> {
        // Intersect the `providers` posting lists (smallest first) instead of
        // scanning every target: the work is proportional to the candidate
        // set, and no `BitVec` is cloned. An empty requirement matches every
        // target (vacuous superset). A required bit with no posting list is
        // unsatisfiable (strict superset semantics — out-of-range bits
        // disqualify rather than being silently dropped).
        let mut bits: Vec<usize> = required.iter_ones().collect();
        if bits.is_empty() {
            return self.targets.iter().collect();
        }
        if bits
            .iter()
            .any(|b| self.providers.get(b).is_none_or(Vec::is_empty))
        {
            return Vec::new();
        }
        bits.sort_by_key(|b| self.providers.get(b).map_or(0, Vec::len));
        let mut candidates: HashSet<usize> = self
            .providers
            .get(&bits[0])
            .map(|post| post.iter().copied().collect())
            .unwrap_or_default();
        for b in &bits[1..] {
            if let Some(post) = self.providers.get(b) {
                // `post` is a Vec posting list; build a set once so the
                // retain is O(candidates) instead of O(candidates × post).
                let post_set: HashSet<usize> = post.iter().copied().collect();
                candidates.retain(|c| post_set.contains(c));
            }
            if candidates.is_empty() {
                return Vec::new();
            }
        }
        // Insertion order, without scanning unrelated targets: the matched
        // registry positions sort to insertion order (positions are
        // insertion indices), and the per-candidate superset check is the
        // same zero-alloc verification of the posting-list invariant as
        // before (it also tolerates provides vectors shorter than the
        // requirement — `get` returns `None` instead of panicking).
        let mut positions: Vec<usize> = candidates.into_iter().collect();
        positions.sort_unstable();
        positions
            .into_iter()
            .filter(|idx| {
                self.targets
                    .get(*idx)
                    .is_some_and(|t| bits.iter().all(|b| t.provides.get(*b).is_some_and(|x| *x)))
            })
            .filter_map(|idx| self.targets.get(idx))
            .collect()
    }

    pub fn list_names(&self) -> Vec<ArcIntern<str>> {
        self.targets.iter().map(|t| t.name.clone()).collect()
    }

    pub fn essential_targets(&self) -> Vec<&Target> {
        self.targets.iter().filter(|t| t.essential).collect()
    }

    pub fn abstract_targets(&self) -> Vec<&Target> {
        self.targets
            .iter()
            .filter(|t| t.target_type == TargetType::Abstract)
            .collect()
    }

    pub fn len(&self) -> usize {
        self.targets.len()
    }
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }
}

impl Default for TargetRegistry {
    fn default() -> Self {
        Self::new()
    }
}

pub use common_core::interner::CapabilityInterner;

#[cfg(test)]
#[path = "../tests/target.rs"]
mod tests;
