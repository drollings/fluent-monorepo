//! Hashing utilities: `blake3_*`, `sha256_*`, `fnv1a64`, `HashState`, `hash_file`/`hash_batch`.

use blake3::Hasher;
use sha2::{Digest, Sha256, Sha512};
use std::io::Read;
use std::num::NonZeroU64;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashAlgorithm {
    Sha256,
    Sha512,
    Blake3,
}

impl HashAlgorithm {
    pub fn digest_length(self) -> usize {
        match self {
            HashAlgorithm::Sha512 => 64,
            HashAlgorithm::Sha256 | HashAlgorithm::Blake3 => 32,
        }
    }
}

/// sha256 hex of raw bytes. The family splits by input kind so call sites
/// read unambiguously: [`sha256_hex`] (bytes) vs [`sha256_str`] (a path-ID
/// string, hashed as bytes) vs [`sha256_file`] (file contents, fail-open
/// `None`) vs [`sha256_digest`] (raw 32-byte digest, no hex).
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    hex_encode(&result)
}

/// sha256 hex of a string's bytes (file-id domain: ids hash path strings,
/// not file contents).
///
/// # Examples
///
/// ```
/// use common_core::hash::sha256_str;
///
/// assert_eq!(
///     sha256_str("hello"),
///     "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
/// );
/// ```
#[must_use]
pub fn sha256_str(data: &str) -> String {
    sha256_hex(data.as_bytes())
}

/// sha256 hex of a file's bytes; `None` when the file cannot be read
/// (fail-open: callers treat unreadable files as changed, never as
/// current). Streams through the shared [`hash_file`] engine, so the
/// digest is byte-identical to [`sha256_hex`] over the full contents.
/// See also [`sha256_digest`] for the raw-byte (non-hex) form.
///
/// # Examples
///
/// ```no_run
/// use std::path::Path;
/// use common_core::hash::sha256_file;
///
/// let hash = sha256_file(Path::new("Cargo.toml"));
/// assert!(hash.is_some());
/// ```
#[must_use]
pub fn sha256_file(path: &Path) -> Option<String> {
    hash_file(path, HashAlgorithm::Sha256).ok()
}

pub fn blake3_hash(data: &[u8]) -> [u8; 32] {
    blake3::hash(data).into()
}

/// Compute a BLAKE3 content hash and return it as a lowercase hex string.
///
/// # Examples
///
/// ```
/// use common_core::hash::blake3_hex;
///
/// let hash = blake3_hex(b"hello world");
/// assert_eq!(hash.len(), 64); // 32 bytes = 64 hex chars
/// assert!(!hash.is_empty());
/// ```
pub fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

pub fn fnv1a64(input: &[u8]) -> u64 {
    const OFFSET: u64 = 14_695_981_039_346_656_037;
    const PRIME: u64 = 1_099_511_628_211;
    let mut hash: u64 = OFFSET;
    for &byte in input {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Seed for the spaCy-compatible [`hash_utf8`] (MurmurHash64A seed 1,
/// matching `spacy/strings.pyx:67-68`). Single home for the workspace's
/// content-addressing hash: `spacy-rs` and `fluent-types` compose this
/// rather than carrying private copies.
pub const MURMUR_SEED: u64 = 1;

/// MurmurHash64A (seeded): the content-addressing hash behind spaCy's
/// `hash_utf8`/`hash_string`. Byte-exact with the authoritative C
/// implementation; pinned by goldens in `tests/hash.rs`.
#[must_use]
pub fn murmur64a(data: &[u8], seed: u64) -> u64 {
    const M: u64 = 0xc6a4_a793_5bd1_e995;
    const R: u32 = 47;
    let len = data.len();
    let mut h = seed ^ (len as u64).wrapping_mul(M);
    let mut i = 0;
    while i + 8 <= len {
        let mut k = u64::from_le_bytes(data[i..i + 8].try_into().unwrap());
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        h ^= k;
        h = h.wrapping_mul(M);
        i += 8;
    }
    let mut tail = 0u64;
    let remaining = len - i;
    if remaining >= 7 {
        tail |= u64::from(data[i + 6]) << 48;
    }
    if remaining >= 6 {
        tail |= u64::from(data[i + 5]) << 40;
    }
    if remaining >= 5 {
        tail |= u64::from(data[i + 4]) << 32;
    }
    if remaining >= 4 {
        tail |= u64::from(data[i + 3]) << 24;
    }
    if remaining >= 3 {
        tail |= u64::from(data[i + 2]) << 16;
    }
    if remaining >= 2 {
        tail |= u64::from(data[i + 1]) << 8;
    }
    if remaining >= 1 {
        tail |= u64::from(data[i]);
    }
    if remaining != 0 {
        h ^= tail;
        h = h.wrapping_mul(M);
    }
    h ^= h >> R;
    h = h.wrapping_mul(M);
    h ^= h >> R;
    h
}

/// spaCy's `hash_utf8`: MurmurHash64A over UTF-8 bytes with [`MURMUR_SEED`].
#[must_use]
pub fn hash_utf8(s: &str) -> u64 {
    murmur64a(s.as_bytes(), MURMUR_SEED)
}

/// Constant-time byte-slice equality: no content-dependent branch.
///
/// Iterates the longer input once, folding the length difference and
/// every byte difference into one accumulator. Differing lengths fail
/// without leaking where (or whether) the content matches. Timing is
/// a function of the longer length only — never assert on durations
/// (flaky by nature); correctness is pinned by the equality matrix.
#[must_use]
pub fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    let mut diff = (left.len() ^ right.len()) as u64;
    let longest = left.len().max(right.len());
    for index in 0..longest {
        let x = left.get(index).copied().unwrap_or(0);
        let y = right.get(index).copied().unwrap_or(0);
        diff |= u64::from(x ^ y);
    }
    diff == 0
}

/// Fingerprint of a JSON-serializable value: `serde_json::to_vec` bytes
/// hashed once through [`fnv1a64`]. An encode failure hashes the empty
/// encoding (the `unwrap_or_default` fail-soft the terminal config
/// fingerprint has always used) — a cache key that follows every edit,
/// never a refusal.
#[must_use]
pub fn fingerprint_json<T: serde::Serialize>(value: &T) -> u64 {
    fnv1a64(&serde_json::to_vec(value).unwrap_or_default())
}

/// Canonical JSON for a serializable value: `serde_json::to_string` with a
/// loud in-payload refusal on serialization failure (never an empty object).
#[must_use]
pub fn canonical_json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|e| {
        format!(
            "{{\"serialization_error\":{}}}",
            serde_json::to_string(&e.to_string()).unwrap_or_else(|_| "\"unencodable\"".to_owned())
        )
    })
}

/// Fingerprint of sorted length-framed `(name, payload)` pairs: names sort
/// ascending, each frame is `u64 little-endian name length + name bytes +
/// raw payload bytes`, hashed once through [`fnv1a64`]. This is the exact
/// outer-loop byte layout the parameter fingerprint and the pane cache key
/// already share — both delegate here, so the bytes on the wire never
/// change. Payloads must be self-delimiting (fixed-width words or
/// internally length-prefixed values): the frame carries no payload
/// length, so a payload that is not self-delimiting would fork the
/// framing. Fixed-width word streams without names (content hashes) keep
/// their own layout and only share [`fnv1a64`], never this builder.
#[must_use]
pub fn fingerprint_framed(pairs: &[(&str, &[u8])]) -> u64 {
    let mut ordered: Vec<(&str, &[u8])> = pairs.to_vec();
    ordered.sort_by(|left, right| left.0.cmp(right.0));
    let mut bytes = Vec::new();
    for (name, payload) in ordered {
        bytes.extend_from_slice(&(name.len() as u64).to_le_bytes());
        bytes.extend_from_slice(name.as_bytes());
        bytes.extend_from_slice(payload);
    }
    fnv1a64(&bytes)
}

pub fn content_hash_with_model(content: &str, model: &str) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(model.as_bytes());
    hasher.update(b"\x00");
    hasher.update(content.as_bytes());
    let result = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&result[..16]);
    out
}

enum HashStateInner {
    Sha256(Sha256),
    Sha512(Sha512),
    Blake3(Box<Hasher>),
}

pub struct HashState {
    inner: HashStateInner,
}

impl HashState {
    pub fn new(algorithm: HashAlgorithm) -> Self {
        match algorithm {
            HashAlgorithm::Sha256 => Self {
                inner: HashStateInner::Sha256(Sha256::new()),
            },
            HashAlgorithm::Sha512 => Self {
                inner: HashStateInner::Sha512(Sha512::new()),
            },
            HashAlgorithm::Blake3 => Self {
                inner: HashStateInner::Blake3(Box::new(Hasher::new())),
            },
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        match &mut self.inner {
            HashStateInner::Sha256(h) => h.update(data),
            HashStateInner::Sha512(h) => h.update(data),
            HashStateInner::Blake3(h) => {
                h.update(data);
            }
        }
    }

    pub fn finalize(&self) -> Vec<u8> {
        match &self.inner {
            HashStateInner::Sha256(h) => h.clone().finalize().to_vec(),
            HashStateInner::Sha512(h) => h.clone().finalize().to_vec(),
            HashStateInner::Blake3(h) => h.clone().finalize().as_bytes().to_vec(),
        }
    }

    pub fn digest_hex(&self) -> String {
        hex_encode(&self.finalize())
    }
}

#[derive(Debug, Clone)]
pub struct BatchHashResult {
    pub path: String,
    pub hash: Option<String>,
}

pub fn hash_file(path: &Path, algorithm: HashAlgorithm) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = HashState::new(algorithm);
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.digest_hex())
}

/// Outcome of a size-then-SHA-256 file verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileVerification {
    /// Both the pinned size (when supplied) and the digest agree.
    Match,
    /// The file exists but its length differs; it was not hashed.
    SizeMismatch {
        /// Observed file length in bytes.
        actual: u64,
        /// Pinned length in bytes.
        expected: u64,
    },
    /// The length agreed (or was not pinned) but the digest differs.
    HashMismatch {
        /// Observed lowercase hex digest.
        actual: String,
        /// Pinned lowercase hex digest.
        expected: String,
    },
}

/// Verify a file by its pinned length, then by its SHA-256 digest.
///
/// `metadata` runs first: when `expected_size` is `Some` and differs, the
/// result is [`FileVerification::SizeMismatch`] and the file is never opened
/// for hashing. `None` skips the size check (callers map a zero-byte pin to
/// `None`). A readable file whose bytes differ yields
/// [`FileVerification::HashMismatch`], never an error; I/O failures are
/// returned unchanged so each caller can map them to its own error shape.
pub fn verify_sha256_file(
    path: &Path,
    expected_size: Option<NonZeroU64>,
    expected_hex: &str,
) -> std::io::Result<FileVerification> {
    let actual_size = std::fs::metadata(path)?.len();
    if let Some(expected) = expected_size
        && actual_size != expected.get()
    {
        return Ok(FileVerification::SizeMismatch {
            actual: actual_size,
            expected: expected.get(),
        });
    }
    let actual = hash_file(path, HashAlgorithm::Sha256)?;
    if actual == expected_hex {
        Ok(FileVerification::Match)
    } else {
        Ok(FileVerification::HashMismatch {
            actual,
            expected: expected_hex.to_string(),
        })
    }
}

pub fn hash_batch(paths: &[std::path::PathBuf], algorithm: HashAlgorithm) -> Vec<BatchHashResult> {
    paths
        .iter()
        .map(|path| {
            let hash = hash_file(path, algorithm).ok();
            BatchHashResult {
                path: path.to_string_lossy().to_string(),
                hash,
            }
        })
        .collect()
}

/// Raw 32-byte sha256 digest of `data` (no hex encoding). Prefer
/// [`sha256_hex`] for display/cache keys; use this only where the caller
/// needs the bytes (HMAC, truncation to 16 bytes as in
/// [`content_hash_with_model`]).
pub fn sha256_digest(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

pub fn hex_encode(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(data.len() * 2);
    for byte in data {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 15) as usize] as char);
    }
    encoded
}

/// HMAC-SHA-256 (RFC 2104) over `message` under `key`: the shared keyed-hash
/// home (grants today; artifact signing / webhook verification next). Keys
/// longer than the 64-byte block are hashed first, per the RFC.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut normalized = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        normalized[..32].copy_from_slice(&digest);
    } else {
        normalized[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| -> Vec<u8> { normalized.iter().map(|key| key ^ byte).collect() };
    let inner = pad(0x36);
    let outer = pad(0x5c);
    let mut inner_hasher = Sha256::new();
    inner_hasher.update(&inner);
    inner_hasher.update(message);
    let inner_digest = inner_hasher.finalize();
    let mut outer_hasher = Sha256::new();
    outer_hasher.update(&outer);
    outer_hasher.update(inner_digest);
    outer_hasher.finalize().into()
}

/// Generate a time-based pseudo-UUID v4 string.
///
/// Uses `SystemTime` nanoseconds, process ID, and `fastrand` for entropy.
/// Formatted as `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` (36 chars, 4 dashes).
pub fn uuid_v4() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let nanos = now.as_nanos();
    let pid = u64::from(std::process::id());
    let rng = fastrand::u64(..);
    let time_hi = (nanos >> 32) as u32;
    let time_mid = (nanos >> 16) as u32 & 0xFFFF;
    let time_lo = nanos as u32 & 0xFFFF;
    let version = (u64::from(pid as u32 & 0xFFF)) as u32 | 0x4000;
    let variant = (((pid >> 12) ^ rng) as u32 & 0x3FFF) | 0x8000;
    let node = (rng >> 32) as u32;
    format!("{time_hi:08x}-{time_mid:04x}-{time_lo:04x}-{version:04x}-{variant:04x}{node:08x}")
}
