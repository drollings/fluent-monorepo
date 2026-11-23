//! Content-addressed handles for large tool outputs: the model gets a
//! compact digest plus exact slice access instead of the whole dump.
//! Pure functions only — no disk, no registry, no expiry. The handle
//! id is a pure function of kind plus bytes, so repeated output
//! reproduces the same handle deterministically.

/// Handle id prefix.
pub const HANDLE_PREFIX: &str = "h:";

/// Digest line budget: digests never exceed this many content lines.
pub const DIGEST_LINES: usize = 40;

/// One handle id (`h:` plus the hex digest of kind and bytes).
/// Length-prefixed so a NUL inside `kind` cannot alias a kind/bytes
/// split. No persisted registry: recomputed from the same bytes every
/// time, so ids change only with this function.
#[must_use]
pub fn handle_id(kind: &str, bytes: &[u8]) -> String {
    let mut input = Vec::with_capacity(16 + kind.len() + bytes.len());
    input.extend_from_slice(&u64::try_from(kind.len()).unwrap_or(u64::MAX).to_le_bytes());
    input.extend_from_slice(kind.as_bytes());
    input.extend_from_slice(&u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
    input.extend_from_slice(bytes);
    format!("{HANDLE_PREFIX}{}", common_core::hash::blake3_hex(&input))
}

/// Slice line windows: 1-based inclusive `[start, end]`, clamped.
/// Out-of-range windows read as empty, never as an error. Lines are
/// the `str::lines` split joined by `\n`: `\r\n` normalizes to `\n`
/// and a trailing newline is not a separate line.
#[must_use]
pub fn slice_lines(text: &str, start: usize, end: usize) -> String {
    if start == 0 || end < start {
        return String::new();
    }
    text.lines()
        .skip(start - 1)
        .take(end - start + 1)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Total line count of one text.
#[must_use]
pub fn line_count(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.lines().count()
}

/// Deterministic digest: kind header, total line count, then the first
/// [`DIGEST_LINES`] lines verbatim with an omission trailer when the
/// output is longer. Recomputed from the same bytes every time. The
/// trailer is ASCII to survive non-UTF8 tooling.
#[must_use]
pub fn digest(kind: &str, text: &str) -> String {
    use std::fmt::Write as _;
    let total = line_count(text);
    let mut out = format!("{kind} ({total} lines)\n");
    let shown: Vec<&str> = text.lines().take(DIGEST_LINES).collect();
    out.push_str(&shown.join("\n"));
    if total > shown.len() {
        let _ = write!(out, "\n... {} more lines", total - shown.len());
    }
    out
}

#[cfg(test)]
#[path = "../tests/handles.rs"]
mod tests;
