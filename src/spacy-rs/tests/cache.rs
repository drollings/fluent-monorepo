use super::*;
use crate::lang;
use crate::review::CorrectionField;
use crate::vocab::Vocab;

fn doc_from(text: &str) -> Doc {
    static SHARED: std::sync::LazyLock<crate::tokenizer::Tokenizer> =
        std::sync::LazyLock::new(|| {
            let vocab = std::sync::Arc::new(Vocab::new(lang::en::lexicon_config()));
            lang::en::tokenizer(vocab).expect("tokenizer")
        });
    SHARED.tokenize(text).expect("tokenize")
}

/// Shared correction map behind the test seam.
type SharedCorrectionMap =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<u64, Vec<Correction>>>>;

/// A hermetic [`SpanCacheSeam`] over a shared map (test-only double).
/// The ledger owns the production `SpanCache` trait + `InMemorySpanCache`;
/// the ladder only needs these three legs, so tests build the seam directly.
fn test_seam() -> (SpanCacheSeam, SharedCorrectionMap) {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    let map: Arc<Mutex<HashMap<u64, Vec<Correction>>>> = Arc::new(Mutex::new(HashMap::new()));
    let get_h = Arc::clone(&map);
    let put_h = Arc::clone(&map);
    let inv_h = Arc::clone(&map);
    let seam = SpanCacheSeam::new(
        Arc::new(move |key| get_h.lock().expect("lock").get(&key).cloned()),
        Arc::new(move |key, corrections| {
            if key != 0 {
                put_h.lock().expect("lock").insert(key, corrections);
            }
        }),
        Arc::new(move |key| {
            inv_h.lock().expect("lock").remove(&key);
        }),
    );
    (seam, map)
}

#[test]
fn cache_is_content_addressed() {
    let a = doc_from("hello world");
    let b = doc_from("hello world");
    let focus_a = vec![0];
    assert_eq!(span_key(&a, &focus_a), span_key(&b, &focus_a));
    // Different focused orth → different key.
    let c = doc_from("goodbye world");
    assert_ne!(span_key(&a, &focus_a), span_key(&c, &focus_a));
    // Same focused word but different doc tail — same span key (span-level).
    let d = doc_from("hello there");
    assert_eq!(span_key(&a, &focus_a), span_key(&d, &focus_a));
}

#[test]
fn cache_empty_focus_never_cached() {
    let doc = doc_from("hello");
    assert_eq!(span_key(&doc, &[]), 0);
    let (seam, map) = test_seam();
    seam.put(0, vec![]);
    assert!(map.lock().expect("lock").is_empty(), "expected empty");
}

#[test]
fn put_get_invalidate() {
    let (seam, _) = test_seam();
    let key = 42u64;
    let corr = vec![Correction {
        token_index: 0,
        field: CorrectionField::Pos,
        old_value: String::new(),
        new_value: "verb".into(),
    }];
    assert!(seam.get(key).is_none());
    seam.put(key, corr.clone());
    assert_eq!(seam.get(key).unwrap(), corr);
    seam.invalidate(key);
    assert!(seam.get(key).is_none());
}

#[test]
fn lowercasing_is_case_insensitive() {
    let a = doc_from("Hello");
    let b = doc_from("hello");
    let focus = vec![0];
    assert_eq!(span_key(&a, &focus), span_key(&b, &focus));
}

/// M12.1: the `0x1F` join is load-bearing — `"ab"+"c"` and `"a"+"bc"` must
/// key differently (no boundary-merging collisions in the cache).
#[test]
fn separator_prevents_boundary_merging() {
    let a = doc_from("ab c");
    let b = doc_from("a bc");
    // Focus covers both tokens in each doc: joined `"ab\x1Fc"` vs `"a\x1Fbc"`.
    assert_ne!(span_key(&a, &[0, 1]), span_key(&b, &[0, 1]));
    // And the joined form never equals either bare token's key.
    assert_ne!(span_key(&a, &[0, 1]), span_key(&a, &[0]));
}
