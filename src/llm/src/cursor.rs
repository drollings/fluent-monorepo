//! Navigable cursors over vectors, maps, and trees.
//!
//! Decision primitives become cursor ops: `bulk_rerank` reranks,
//! `Ranked` streams in rank order, `bulk_filter` gates. No second
//! sort/rank loop; no vector-backend import (serving crates plug
//! backends behind this seam).

use std::collections::HashMap;

use crate::decision::{Decision, QuestionSpec, Ranked, bulk_filter, bulk_rerank};

/// Borrowed cursor over an index (len/get, never owned).
pub trait IndexCursor {
    type Item;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn get(&self, index: usize) -> Option<&Self::Item>;
}

/// Borrowed vector cursor (chunkable, order-preserving).
#[derive(Debug)]
pub struct VectorCursor<'a, T> {
    items: &'a [T],
}

impl<'a, T> VectorCursor<'a, T> {
    pub fn new(items: &'a [T]) -> Self {
        Self { items }
    }

    pub fn chunks(&self, size: usize) -> impl Iterator<Item = &'a [T]> {
        self.items.chunks(size.max(1))
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn ordered(&self, order: Vec<usize>) -> Ranked<&'a T> {
        let items: Vec<&'a T> = self.items.iter().collect();
        Ranked::from_positions(items, &order)
    }
}

impl<T> IndexCursor for VectorCursor<'_, T> {
    type Item = T;
    fn len(&self) -> usize {
        self.items.len()
    }
    fn get(&self, index: usize) -> Option<&Self::Item> {
        self.items.get(index)
    }
}

/// Borrowed map cursor (deterministic sorted-key iteration).
#[derive(Debug)]
pub struct MapCursor<'a, V> {
    map: &'a HashMap<String, V>,
}

impl<'a, V> MapCursor<'a, V> {
    pub fn new(map: &'a HashMap<String, V>) -> Self {
        Self { map }
    }

    pub fn ordered_keys(&self) -> Vec<&String> {
        let mut keys: Vec<&String> = self.map.keys().collect();
        keys.sort();
        keys
    }
}

impl<V> IndexCursor for MapCursor<'_, V> {
    type Item = V;
    fn len(&self) -> usize {
        self.map.len()
    }
    fn get(&self, index: usize) -> Option<&Self::Item> {
        self.ordered_keys()
            .get(index)
            .and_then(|key| self.map.get(*key))
    }
}

/// Borrowed tree cursor (walk follows caller order; M8 wires `kahn_sort`).
#[derive(Debug)]
pub struct TreeCursor<'a, T> {
    items: &'a [T],
    order: Vec<usize>,
}

impl<'a, T> TreeCursor<'a, T> {
    pub fn new(items: &'a [T], order: Vec<usize>) -> Self {
        Self { items, order }
    }

    pub fn walk(&self) -> impl Iterator<Item = &'a T> + '_ {
        self.order.iter().filter_map(|index| self.items.get(*index))
    }
}

impl<T> IndexCursor for TreeCursor<'_, T> {
    type Item = T;
    fn len(&self) -> usize {
        self.items.len()
    }
    fn get(&self, index: usize) -> Option<&Self::Item> {
        self.items.get(index)
    }
}

/// Rerank positions by confidence (pure `bulk_rerank`, no second sort).
pub fn rerank_by_confidence(decisions: &[Decision]) -> Vec<usize> {
    bulk_rerank(decisions)
}

/// Gate positions by verdict (pure `bulk_filter`, subset by construction).
pub fn filter_by_verdict(spec: &QuestionSpec, decisions: &[Decision]) -> Vec<usize> {
    bulk_filter(spec, decisions)
}

#[cfg(test)]
#[path = "../tests/cursor.rs"]
mod tests;
