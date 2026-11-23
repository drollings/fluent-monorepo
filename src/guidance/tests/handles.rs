//! Handle tests: id determinism, slice exactness, digest caps.
//! Included via `#[path]` forwarder, per repo convention. Hermetic.

use super::*;

#[test]
fn handle_ids_are_deterministic_per_kind_and_bytes() {
    assert_eq!(handle_id("grep", b"alpha"), handle_id("grep", b"alpha"));
    assert_ne!(handle_id("grep", b"alpha"), handle_id("grep", b"beta"));
    assert_ne!(handle_id("grep", b"alpha"), handle_id("digest", b"alpha"));
    assert!(handle_id("grep", b"alpha").starts_with(HANDLE_PREFIX));
}

#[test]
fn slices_are_exact_and_clamped() {
    let text = "one\ntwo\nthree\nfour";
    assert_eq!(slice_lines(text, 2, 3), "two\nthree");
    assert_eq!(slice_lines(text, 1, 99), text);
    assert_eq!(slice_lines(text, 9, 12), "");
    assert_eq!(slice_lines(text, 0, 2), "");
    assert_eq!(slice_lines(text, 3, 2), "");
    assert_eq!(slice_lines("", 1, 2), "");
}

#[test]
fn digests_cap_with_an_omission_trailer() {
    use std::fmt::Write as _;
    let mut text = String::new();
    for i in 0..100 {
        let _ = writeln!(text, "line {i}");
    }
    let out = digest("grep", &text);
    assert!(out.starts_with("grep (100 lines)\n"), "{out:?}");
    assert!(out.contains("... 60 more lines"), "{out:?}");
    assert_eq!(out.lines().count(), DIGEST_LINES + 2);
    let short = digest("grep", "a\nb");
    assert_eq!(short, "grep (2 lines)\na\nb");
    assert_eq!(digest("grep", ""), "grep (0 lines)\n");
}
