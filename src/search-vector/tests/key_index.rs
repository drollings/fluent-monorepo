use super::*;

fn h(b: u8) -> [u8; 32] {
    [b; 32]
}

#[test]
fn insert_assigns_sequential_positions_and_round_trips() {
    let mut index = KeyIndex::new();
    assert!(index.is_empty());
    let a = index.insert("frag-a".to_string(), h(1));
    let b = index.insert("frag-b".to_string(), h(2));
    assert_eq!((a, b), (0, 1));
    assert_eq!(index.len(), 2);
    assert_eq!(index.resolve(0), Some(&"frag-a".to_string()));
    assert_eq!(index.resolve(1), Some(&"frag-b".to_string()));
    assert_eq!(index.lookup(&"frag-a".to_string()), Some(0));
    assert_eq!(index.lookup(&"frag-b".to_string()), Some(1));
}

#[test]
fn missing_positions_and_keys_resolve_to_none() {
    let mut index = KeyIndex::new();
    index.insert("only".to_string(), h(9));
    assert_eq!(index.resolve(7), None);
    assert_eq!(index.lookup(&"absent".to_string()), None);
    assert!(!index.hash_matches(7, &h(9)));
}

#[test]
fn hash_check_drops_stale_points() {
    let mut index = KeyIndex::new();
    index.insert("frag-a".to_string(), h(1));
    assert!(index.hash_matches(0, &h(1)));
    assert!(!index.hash_matches(0, &h(2)));
}

#[test]
fn duplicate_insert_supersedes_lookup_but_keeps_positions_stable() {
    let mut index = KeyIndex::new();
    index.insert("frag-a".to_string(), h(1));
    let second = index.insert("frag-a".to_string(), h(2));
    assert_eq!(second, 1);
    // Latest position wins for translation; the old position still
    // resolves (its hash no longer matches, so verify drops it).
    assert_eq!(index.lookup(&"frag-a".to_string()), Some(1));
    assert_eq!(index.resolve(0), Some(&"frag-a".to_string()));
    assert!(index.hash_matches(1, &h(2)));
    assert!(!index.hash_matches(0, &h(2)));
}

#[test]
fn restore_accepts_matched_pairs_and_refuses_mismatched() {
    let mut index = KeyIndex::new();
    assert!(index.restore(vec!["a".to_string(), "b".to_string()], vec![h(1), h(2)]));
    assert_eq!(index.len(), 2);
    assert_eq!(index.lookup(&"b".to_string()), Some(1));
    assert!(index.hash_matches(0, &h(1)));
    let before = index.keys().to_vec();
    assert!(!index.restore(vec!["c".to_string()], vec![h(1), h(2)]));
    // Refusal leaves the installed maps untouched.
    assert_eq!(index.keys(), before.as_slice());
}

#[test]
fn clear_empties_all_three_maps_together() {
    let mut index = KeyIndex::new();
    index.insert("frag-a".to_string(), h(1));
    index.clear();
    assert!(index.is_empty());
    assert_eq!(index.len(), 0);
    assert_eq!(index.resolve(0), None);
    assert_eq!(index.lookup(&"frag-a".to_string()), None);
}

#[test]
fn remove_drops_present_keys_and_compacts_positions() {
    let mut index = KeyIndex::new();
    index.insert("frag-a".to_string(), h(1));
    index.insert("frag-b".to_string(), h(2));
    index.insert("frag-c".to_string(), h(3));
    assert_eq!(index.remove(&"frag-b".to_string()), Some(1));
    assert_eq!(index.len(), 2);
    assert_eq!(index.lookup(&"frag-b".to_string()), None);
    // Swap-remove compacts: the moved key resolves at its new position
    // with its hash intact; iteration order stays deterministic.
    assert_eq!(index.resolve(0), Some(&"frag-a".to_string()));
    assert_eq!(index.resolve(1), Some(&"frag-c".to_string()));
    assert_eq!(index.lookup(&"frag-c".to_string()), Some(1));
    assert!(index.hash_matches(1, &h(3)));
    assert_eq!(
        index.remove(&"frag-b".to_string()),
        None,
        "absent removes nothing"
    );
    assert_eq!(index.remove(&"never".to_string()), None);
    assert_eq!(index.len(), 2);
}

#[test]
fn remove_head_and_tail_keep_the_rest_stable() {
    let mut index = KeyIndex::new();
    index.insert("frag-a".to_string(), h(1));
    index.insert("frag-b".to_string(), h(2));
    assert_eq!(index.remove(&"frag-a".to_string()), Some(0));
    assert_eq!(index.resolve(0), Some(&"frag-b".to_string()));
    assert_eq!(index.lookup(&"frag-b".to_string()), Some(0));
    assert!(index.hash_matches(0, &h(2)));
    assert_eq!(index.remove(&"frag-b".to_string()), Some(0));
    assert!(index.is_empty());
}

#[test]
fn set_hash_updates_latest_position_in_place() {
    let mut index = KeyIndex::new();
    index.insert("frag-a".to_string(), h(1));
    index.insert("frag-b".to_string(), h(2));
    assert_eq!(index.set_hash(&"frag-a".to_string(), h(9)), Some(0));
    // Position stable, lookup unchanged, new hash verifies, old drops.
    assert_eq!(index.len(), 2);
    assert_eq!(index.lookup(&"frag-a".to_string()), Some(0));
    assert!(index.hash_matches(0, &h(9)));
    assert!(!index.hash_matches(0, &h(1)));
    assert_eq!(index.set_hash(&"absent".to_string(), h(3)), None);
}

#[test]
fn repeated_sequences_are_deterministic() {
    let build = || {
        let mut index = KeyIndex::new();
        for i in 0..50_u8 {
            index.insert(format!("frag-{i:02}"), h(i));
        }
        (0..50)
            .map(|d| index.lookup(&format!("frag-{d:02}")))
            .collect::<Vec<_>>()
    };
    let first = build();
    for _ in 0..25 {
        assert_eq!(build(), first);
    }
}
