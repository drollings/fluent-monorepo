//! Scalar embedding-vector math — the canonical home of the workspace's
//! zero-dependency vector kernels.
//!
//! This crate has **no dependencies** (not even workspace-internal ones) by
//! design: it sits below every consumer (`fluent-db`, `search-vector`,
//! `fluent-onnx`, `fluent-router`, `common-core`'s deprecated shim), so all
//! of them — including weight-sensitive ones like the deterministic
//! tokenization spine — compose the same kernel without inheriting sqlite,
//! HNSW, or async-runtime weight. Keep it that way: the `leaf` test pins
//! the dependency-free manifest.
//!
//! Byte-identical contract: `0.0` on length mismatch, empty input, or zero
//! magnitude; NaN propagates per IEEE-754.

#![forbid(unsafe_code)]

/// Cosine similarity between two equal-length vectors. Returns `0.0` when the
/// vectors have mismatched lengths or are empty.
pub fn cosine_similarity_f32(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let mag = na.sqrt() * nb.sqrt();
    if mag == 0.0 {
        0.0
    } else {
        dot / mag
    }
}

/// Cosine similarity over int8 slices: the pure quantized kernel behind
/// quantized KNN. Same degenerate contract as the fp32 kernel — `0.0`
/// on length mismatch, empty input, or zero magnitude. Integer dot
/// products accumulate in `i64` (matches the store's historical math
/// bit-for-bit); the final ratio is `f32`.
#[must_use]
pub fn cosine_similarity_q8(a: &[i8], b: &[i8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0i64, 0i64, 0i64);
    for (x, y) in a.iter().zip(b.iter()) {
        let (xi, yi) = (i64::from(*x), i64::from(*y));
        dot += xi * yi;
        na += xi * xi;
        nb += yi * yi;
    }
    let mag = ((na as f64) * (nb as f64)).sqrt();
    if mag == 0.0 {
        0.0
    } else {
        (dot as f64 / mag) as f32
    }
}

/// Hamming distance between one-bit quantized embeddings: popcount of
/// the XOR. Length mismatch reads as `u32::MAX` (never a false near
/// hit); two empty slices read as `0`.
#[must_use]
pub fn hamming_distance(a: &[u64], b: &[u64]) -> u32 {
    if a.len() != b.len() {
        return u32::MAX;
    }
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| (x ^ y).count_ones())
        .sum()
}

/// Raw int8 dot product of one flat-slab row: `slab[row*dims..(row+1)*dims]`
/// against `query`. Out-of-range rows and zero dims read as `0`.
#[must_use]
pub fn dot_q8_flat(slab: &[i8], dims: usize, row: usize, query: &[i8]) -> i64 {
    if dims == 0 || query.len() != dims {
        return 0;
    }
    let Some(start) = row.checked_mul(dims) else {
        return 0;
    };
    let Some(end) = start.checked_add(dims) else {
        return 0;
    };
    if end > slab.len() {
        return 0;
    }
    slab[start..end]
        .iter()
        .zip(query.iter())
        .map(|(x, y)| i64::from(*x) * i64::from(*y))
        .sum()
}

/// Top-k rows of a contiguous `[n x dims]` int8 slab by raw dot product:
/// `(row, dot)` sorted descending, id-asc tiebreak, truncated to `k`.
#[must_use]
pub fn top_k_q8_slab(
    slab: &[i8],
    dims: usize,
    rows: usize,
    query: &[i8],
    k: usize,
) -> Vec<(usize, i64)> {
    if dims == 0 || rows == 0 || k == 0 || query.len() != dims {
        return Vec::new();
    }
    if slab.len() < rows.saturating_mul(dims) {
        return Vec::new();
    }
    let mut scored: Vec<(usize, i64)> = (0..rows)
        .map(|row| (row, dot_q8_flat(slab, dims, row, query)))
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(k);
    scored
}

#[cfg(test)]
#[path = "tests/math.rs"]
mod math_tests;

#[cfg(test)]
#[path = "tests/binary.rs"]
mod binary_tests;

#[cfg(test)]
#[path = "tests/leaf.rs"]
mod leaf_tests;
