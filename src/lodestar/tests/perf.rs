//! Corpus-generator determinism and RSS-reader tests: the M6
//! benchmark inputs must be reproducible byte-for-byte, or the
//! timing signal is noise.

use super::perf::{gen_corpus, parse_peak_rss, peak_rss_bytes};
use std::collections::BTreeMap;
use std::path::Path;

fn tree_bytes(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .expect("prefix")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, std::fs::read(&path).expect("read"));
            }
        }
    }
    out
}

#[test]
fn gen_corpus_is_deterministic_for_a_seed() {
    let left = tempfile::tempdir().expect("tempdir");
    let right = tempfile::tempdir().expect("tempdir");
    let a = gen_corpus(left.path(), 7, 60).expect("gen");
    let b = gen_corpus(right.path(), 7, 60).expect("gen");
    assert_eq!(a.files, 60);
    assert_eq!(a.files, b.files);
    assert_eq!(a.bytes, b.bytes);
    assert_eq!(tree_bytes(left.path()), tree_bytes(right.path()));
}

#[test]
fn gen_corpus_scales_and_mixes_languages_with_symbols_everywhere() {
    let dir = tempfile::tempdir().expect("tempdir");
    let stats = gen_corpus(dir.path(), 11, 90).expect("gen");
    assert_eq!(stats.files, 90);
    let tree = tree_bytes(dir.path());
    assert_eq!(tree.len(), 90);
    let rust = tree.keys().filter(|p| p.ends_with(".rs")).count();
    let python = tree.keys().filter(|p| p.ends_with(".py")).count();
    assert!(rust > 30, "rust majority, got {rust}");
    assert!(python > 15, "python minority, got {python}");
    let plugins = super::extract::plugins();
    for (rel, bytes) in &tree {
        assert!(!bytes.is_empty(), "{rel} must not be empty");
        let text = std::string::String::from_utf8(bytes.clone()).expect("ascii");
        let table = super::extract::extract_file(&plugins, rel, &text)
            .expect("extract")
            .expect("claimed extension");
        assert!(!table.symbols.is_empty(), "{rel} must yield symbols");
    }
}

#[test]
fn gen_corpus_seeds_differ_in_bytes() {
    let left = tempfile::tempdir().expect("tempdir");
    let right = tempfile::tempdir().expect("tempdir");
    gen_corpus(left.path(), 1, 30).expect("gen");
    gen_corpus(right.path(), 2, 30).expect("gen");
    assert_ne!(tree_bytes(left.path()), tree_bytes(right.path()));
}

#[test]
fn parse_peak_rss_reads_linux_status_format() {
    let status = "Name:\tlodestar\nVmHWM:\t   12345 kB\nVmRSS:\t   12000 kB\n";
    assert_eq!(parse_peak_rss(status), Some(12_345 * 1024));
    assert_eq!(parse_peak_rss("Name:\tx\n"), None);
}

#[cfg(target_os = "linux")]
#[test]
fn peak_rss_live_is_positive_on_linux() {
    let rss = peak_rss_bytes().expect("VmHWM present on Linux");
    assert!(rss > 0);
}
