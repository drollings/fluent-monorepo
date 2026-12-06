//! spaCy-compatible hashing: MurmurHash64A with seed 1.
//!
//! Single implementation lives in `common_core::hash` (zero-domain home
//! both this crate and `fluent-types` can depend on without a cycle).
//! These names stay as thin delegates so every existing
//! `spacy_rs::hash::` path keeps working unchanged.

/// The fixed seed spaCy passes to `hash64`.
pub const HASH_SEED: u64 = common_core::hash::MURMUR_SEED;

/// MurmurHash64A, matching `murmurhash.mrmr.hash64(data, len, seed)`.
/// Delegates to the single [`common_core::hash::murmur64a`] implementation.
#[must_use]
pub fn murmur64a(data: &[u8], seed: u64) -> u64 {
    common_core::hash::murmur64a(data, seed)
}

/// spaCy's `hash_utf8` / `hash_string`: MurmurHash64A over the UTF-8 bytes
/// with the fixed seed. Delegates to [`common_core::hash::hash_utf8`].
#[must_use]
pub fn hash_utf8(s: &str) -> u64 {
    common_core::hash::hash_utf8(s)
}

#[cfg(test)]
#[path = "../tests/hash.rs"]
mod tests;
