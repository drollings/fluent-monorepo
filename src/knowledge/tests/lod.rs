use super::*;

#[test]
fn lod_values_and_order() {
    assert_eq!(Lod::LOD0.as_u8(), 0);
    assert_eq!(Lod::LOD5.as_u8(), 5);
    assert!(Lod::LOD0 < Lod::LOD5);
    assert_eq!(Lod::try_from(3).unwrap(), Lod::LOD3);
    assert_eq!(Lod::try_from(6).unwrap_err(), 6);
    assert_eq!(Lod::LOD2.to_string(), "LOD2");
    assert_eq!(LOD0_FULL_TEXT, 0);
    assert_eq!(LOD5_LABEL, 5);
    assert!(LAZY_LOD_RANGE.contains(&2));
    assert!(!LAZY_LOD_RANGE.contains(&5));
}

#[test]
fn lod_text_or_last_prefers_requested_tier() {
    let lod = vec!["detail".to_string(), "summary".to_string()];
    assert_eq!(lod_text_or_last(&lod, "name", 0), "detail");
    assert_eq!(lod_text_or_last(&lod, "name", 1), "summary");
}

#[test]
fn lod_text_or_last_skips_empty_requested_tier() {
    // Empty selected tier falls through to the last non-empty tier —
    // this differs from a naive index-then-last lookup, which would
    // return the empty string. Pinned: empty text is useless for packing.
    let lod = vec![String::new(), "summary".to_string()];
    assert_eq!(lod_text_or_last(&lod, "name", 0), "summary");
}

#[test]
fn lod_text_or_last_out_of_range_uses_last_non_empty() {
    let lod = vec!["detail".to_string(), String::new()];
    assert_eq!(lod_text_or_last(&lod, "name", 5), "detail");
}

#[test]
fn lod_text_or_last_all_empty_falls_back_to_name() {
    // All tiers empty (or no tiers at all): the node name is the answer,
    // never an empty string.
    let lod = vec![String::new(), String::new()];
    assert_eq!(lod_text_or_last(&lod, "fallback", 0), "fallback");
    let empty: Vec<String> = vec![];
    assert_eq!(lod_text_or_last(&empty, "fallback", 0), "fallback");
}
