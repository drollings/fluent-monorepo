//! Deterministic corpus generation plus peak-RSS reading: the shared
//! input to the bulk and parser benchmarks (two in-tree consumers).
//! Seeded generation keeps every timing run on identical bytes, so a
//! move is a move and never a corpus accident.

use std::io;
use std::path::Path;

/// Walker fan-out: generated corpora nest into this many subdirs.
pub const CORPUS_DIRS: usize = 16;

/// What one generation produced: counts, never timings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorpusStats {
    /// Files written.
    pub files: usize,
    /// Total content bytes.
    pub bytes: u64,
}

/// One xorshift64* step: dependency-free, reproducible everywhere.
fn rng_next(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

/// Valid Rust body: free functions plus, on most files, a struct with
/// one method calling back into the first function.
fn rust_file(index: usize, n_fns: usize, has_type: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for fn_index in 0..n_fns {
        let _ = writeln!(
            out,
            "fn f{index}_{fn_index}(x: u64) -> u64 {{\n    h{index}_{fn_index}(x).wrapping_add(x)\n}}"
        );
    }
    if has_type {
        let _ = writeln!(
            out,
            "struct S{index} {{\n    value: u64,\n}}\nimpl S{index} {{\n    fn bump{index}(&self, x: u64) -> u64 {{\n        f{index}_0(x).wrapping_add(self.value)\n    }}\n}}"
        );
    }
    out
}

/// Valid Python body: module functions plus, on most files, a class
/// with one method calling back into the first function.
fn python_file(index: usize, n_fns: usize, has_type: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for fn_index in 0..n_fns {
        let _ = writeln!(
            out,
            "def f{index}_{fn_index}(x):\n    return h{index}_{fn_index}(x) + x"
        );
    }
    if has_type {
        let _ = writeln!(
            out,
            "class C{index}:\n    def bump{index}(self, x):\n        return f{index}_0(x)"
        );
    }
    out
}

/// Write `n_files` of valid Rust/Python under `root`, deterministically
/// from `seed`: same seed, same tree byte-for-byte. Roughly two Rust
/// files per Python file so both grammars earn their keep.
pub fn gen_corpus(root: &Path, seed: u64, n_files: usize) -> io::Result<CorpusStats> {
    let mut rng = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    if rng == 0 {
        rng = 1;
    }
    let mut bytes = 0u64;
    for index in 0..n_files {
        let ext_choice = rng_next(&mut rng);
        let n_fns = 1 + rng_next(&mut rng) % 5;
        let has_type = rng_next(&mut rng) % 4 != 0;
        let ext = if ext_choice % 3 == 0 { "py" } else { "rs" };
        let dir = root.join(format!("pkg{:02}", (index / 25) % CORPUS_DIRS));
        std::fs::create_dir_all(&dir)?;
        let body = if ext == "rs" {
            rust_file(index, n_fns as usize, has_type)
        } else {
            python_file(index, n_fns as usize, has_type)
        };
        bytes += body.len() as u64;
        std::fs::write(dir.join(format!("mod{index:04}.{ext}")), body)?;
    }
    Ok(CorpusStats {
        files: n_files,
        bytes,
    })
}

/// Parse `VmHWM` (peak RSS, kB) out of `/proc/self/status` text.
/// Pure so tests pin it without depending on the live file.
#[must_use]
pub fn parse_peak_rss(status: &str) -> Option<u64> {
    for line in status.lines() {
        let (name, value) = line.split_once(':')?;
        if name.trim() == "VmHWM" {
            let kb: u64 = value.trim().strip_suffix("kB")?.trim().parse().ok()?;
            return kb.checked_mul(1024);
        }
    }
    None
}

/// Live peak RSS of this process, or `None` off Linux.
#[must_use]
pub fn peak_rss_bytes() -> Option<u64> {
    parse_peak_rss(&std::fs::read_to_string("/proc/self/status").ok()?)
}
