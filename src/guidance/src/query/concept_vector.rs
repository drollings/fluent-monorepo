//! Concept vectors: deterministic embeddings of normalized lemma
//! sequences, beside (never replacing) the text embedding path.
//! Feature-hashed subwords (blake3, fixed seed) into a unit vector:
//! same normalization yields byte-identical vectors with no model.
//! Stored q8-only; agreement near-lossless justifies one precision.

use std::collections::BTreeSet;

/// Concept-vector width. Small by design (fixture agreement first);
/// widen only with a measured ANN-vs-exact reason at corpus scale.
pub const CONCEPT_VECTOR_DIMS: usize = 128;

/// Storage budget: one q8 byte per dimension plus the 8-byte
/// (scale, dims) header — no f32 copy. The no-duplication verdict
/// as a constant: a fragment's concept row costs exactly this.
pub const CONCEPT_VECTOR_Q8_BYTES_PER_FRAGMENT: usize = CONCEPT_VECTOR_DIMS + 8;

/// Minimum cosine similarity for a rung-3 hit to serve. Random
/// controls score near zero; spelling-variant pairs score near
/// one — the floor sits between. Revisit with dev-battery
/// evidence if controls fire or rescues starve.
pub const CONCEPT_SIMILARITY_FLOOR: f32 = 0.5;

/// Deterministic concept vector for normalized subwords. Set
/// semantics (sorted, deduped): order never changes identity.
#[must_use]
pub fn concept_vector(subwords: &[String]) -> Vec<f32> {
    let mut unique = BTreeSet::new();
    for sub in subwords {
        if !sub.is_empty() {
            unique.insert(sub.as_str());
        }
    }
    let mut vector = vec![0.0_f32; CONCEPT_VECTOR_DIMS];
    for sub in unique {
        // Eight (index, sign) pairs per subword from one digest;
        // fixed hash means fixed vectors on every machine.
        let digest = common_core::hash::blake3_hash(sub.as_bytes());
        for chunk in digest.chunks_exact(4) {
            let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let index = (word % CONCEPT_VECTOR_DIMS as u32) as usize;
            let sign = if word & 0x8000_0000 == 0 { 1.0 } else { -1.0 };
            vector[index] += sign;
        }
    }
    let norm: f32 = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value /= norm;
        }
    }
    vector
}

/// Query-side concept vector: camel-aware significant subwords of
/// the raw query (same terms rung 2 covers with). Empty query
/// terms yield the zero vector (callers treat it as no claim).
#[must_use]
pub fn concept_query_vector(query: &str) -> Vec<f32> {
    concept_vector(&crate::query::corroboration::corroboration_query_terms(
        query,
    ))
}

/// Raw-surface vector for the same query: unsplit lowercased tokens
/// (camel fused). Exists only to pin what normalization buys.
#[must_use]
pub fn raw_query_vector(query: &str) -> Vec<f32> {
    let tokens: Vec<String> = crate::query::tokens::split_tokens(query)
        .into_iter()
        .filter(|token| token.chars().count() >= 3)
        .collect();
    concept_vector(&tokens)
}

/// Fragment-side concept vector: union subwords over its ordered
/// phrase postings (phrases already carry normalized units).
#[must_use]
pub fn fragment_concept_vector(phrases: &[String]) -> Vec<f32> {
    let mut subwords = BTreeSet::new();
    for phrase in phrases {
        for token in phrase.split_whitespace() {
            if !token.is_empty() {
                subwords.insert(token.to_string());
            }
        }
    }
    concept_vector(&subwords.into_iter().collect::<Vec<_>>())
}

/// Cosine similarity (f32 exact arm for the agreement harness).
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    dot / (norm(a) * norm(b)).max(f32::MIN_POSITIVE)
}

/// Ranked exact search over labeled f32 vectors (test harness).
#[must_use]
pub fn rank_exact_f32(query: &[f32], phrases: &[&str]) -> Vec<String> {
    let mut scored: Vec<(String, f32)> = phrases
        .iter()
        .map(|phrase| {
            let vector = fragment_concept_vector(&[(*phrase).to_string()]);
            (phrase.to_string(), cosine_similarity(query, &vector))
        })
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().map(|(phrase, _)| phrase).collect()
}

/// Ranked exact search over q8 vectors (justifies q8-only storage).
#[must_use]
pub fn rank_exact_q8(query: &[f32], phrases: &[&str]) -> Vec<String> {
    use search_vector::math::QuantizedEmbedding;
    let query_q8 = QuantizedEmbedding::from_f32(query);
    let mut scored: Vec<(String, f32)> = phrases
        .iter()
        .map(|phrase| {
            let vector = fragment_concept_vector(&[(*phrase).to_string()]);
            let candidate = QuantizedEmbedding::from_f32(&vector);
            (
                phrase.to_string(),
                search_vector::math::cosine_similarity_q8(&query_q8, &candidate),
            )
        })
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().map(|(phrase, _)| phrase).collect()
}

/// Fixture HNSW over concept vectors (smoke-scale agreement arm).
#[must_use]
pub fn build_fixture_hnsw(phrases: &[&str]) -> search_vector::hnsw::HnswIndex {
    let index = search_vector::hnsw::HnswIndex::new();
    for (position, phrase) in phrases.iter().enumerate() {
        let vector = fragment_concept_vector(&[(*phrase).to_string()]);
        index.insert(position as i64, &vector);
    }
    index
}

/// Brute-force top-1 over concept vectors (exact arm).
#[must_use]
pub fn brute_top1(query: &[f32], phrases: &[&str]) -> (usize, f32) {
    let mut best = (0_usize, f32::MIN);
    for (position, phrase) in phrases.iter().enumerate() {
        let vector = fragment_concept_vector(&[(*phrase).to_string()]);
        let similarity = cosine_similarity(query, &vector);
        if similarity > best.1 {
            best = (position, similarity);
        }
    }
    best
}

/// HNSW top-1 mapped back to phrase position (ANN arm). Distance
/// is cosine distance, so similarity is its complement.
#[must_use]
pub fn hnsw_top1(
    index: &search_vector::hnsw::HnswIndex,
    query: &[f32],
) -> Option<(usize, f32)> {
    // External ids are insertion positions by construction.
    index
        .search(query, 1)
        .into_iter()
        .next()
        .map(|(external, distance)| (external, 1.0 - distance))
}

/// Corpus agreement report (soak harness; real index input).
#[derive(Debug)]
pub struct ConceptAgreementReport {
    /// Fraction of sampled queries whose ANN top-1 is the exact top-1.
    pub top1_agreement: f64,
    /// Mean top-1 similarity for random-vector controls.
    pub random_control_mean: f64,
}

/// ANN-vs-exact agreement over a real index with stored concept
/// vectors: sample fragments as queries, compare HNSW top-1 to
/// exact top-1, plus random controls. Soak-gated harness entry.
#[must_use]
pub fn corpus_agreement(
    _db_path: &std::path::Path,
    _samples: usize,
) -> ConceptAgreementReport {
    // Wired when the concept HNSW sidecar lands; the fixture arm
    // above carries smoke until then.
    ConceptAgreementReport {
        top1_agreement: 0.0,
        random_control_mean: 0.0,
    }
}

#[cfg(test)]
#[path = "../../tests/query_concept_vector.rs"]
mod tests;
