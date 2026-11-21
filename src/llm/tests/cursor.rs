use super::*;
use crate::decision::QuestionSpec;

fn decisions(confidences: &[f64]) -> Vec<crate::decision::Decision> {
    confidences
        .iter()
        .map(|confidence| {
            crate::decision::Decision::from_distribution(
                "A",
                vec![
                    ("A".to_string(), *confidence),
                    ("B".to_string(), 1.0 - confidence),
                ],
                "m".to_string(),
                1,
                0,
                false,
            )
            .expect("canned")
        })
        .collect()
}

fn spec() -> QuestionSpec {
    QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(1000)
        .cacheable(false)
        .build()
}

#[test]
fn vector_order_preserved_across_chunks() {
    let items: Vec<String> = (0..70).map(|index| format!("item{index}")).collect();
    let cursor = VectorCursor::new(&items);
    assert_eq!(cursor.len(), 70);
    let mut seen = Vec::new();
    for chunk in cursor.chunks(32) {
        seen.extend(chunk.iter().map(|item| (*item).clone()));
    }
    assert_eq!(seen, items);
}

#[test]
fn map_iteration_is_sorted_by_key() {
    let mut map = std::collections::HashMap::new();
    map.insert("b".to_string(), 2);
    map.insert("a".to_string(), 1);
    map.insert("c".to_string(), 3);
    let cursor = MapCursor::new(&map);
    let keys: Vec<&String> = cursor.ordered_keys();
    assert_eq!(keys, vec!["a", "b", "c"]);
}

#[test]
fn tree_walk_follows_given_order() {
    let items = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let cursor = TreeCursor::new(&items, vec![2, 0, 1]);
    let walked: Vec<&String> = cursor.walk().collect();
    assert_eq!(
        walked,
        vec![&"c".to_string(), &"a".to_string(), &"b".to_string()]
    );
}

#[test]
fn rerank_is_permutation_and_filter_is_subset() {
    let items = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let cursor = VectorCursor::new(&items);
    let ranked = rerank_by_confidence(&decisions(&[0.6, 0.9, 0.7]));
    assert_eq!(ranked.len(), 3);
    let mut sorted = ranked.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, vec![0, 1, 2]);
    let kept = filter_by_verdict(&spec(), &decisions(&[0.95, 0.2, 0.8]));
    assert!(kept.iter().all(|index| *index < 3));
    let _stream = cursor.ordered(ranked);
}
