//! Concept-vector storage contract: round-trip, covering search
//! at scale, and q8-only shape. Included via `#[path]` forwarder in
//! `query/search_db/concepts.rs`, per repo convention.

use crate::query::concept_vector::{concept_query_vector, CONCEPT_VECTOR_DIMS};
use crate::query::search_db::GuidanceSearchDb;
use std::sync::Arc;

fn seed_file(db: &GuidanceSearchDb, file: &str) {
    use crate::query::search_db::FileRecord;
    db.upsert_fragments(
        &FileRecord {
            id: file.to_string(),
            absolute_path: format!("/repo/{file}.rs"),
            relative_path: format!("{file}.rs"),
            root_path: String::new(),
            size_bytes: 64,
            last_modified_time: 100,
            kind: Some("code".to_string()),
            format: "rust".to_string(),
            content_hash: None,
            index_status: Some("indexed".to_string()),
            fail_count: 0,
            last_error: None,
        },
        &[crate::query::search_db::FragmentRecord {
            id: format!("{file}#frag"),
            group: None,
            file_id: file.to_string(),
            range_json: "{\"kind\":\"file\"}".to_string(),
            content_kind: "code".to_string(),
            content_text: Some(format!("pub fn probe_{file}() {{}}")),
            cjk_text: String::new(),
            symbol_type: Some("function".to_string()),
            symbol_name: Some(format!("probe_{file}")),
            scope: None,
            signature: None,
            doc: None,
            modifiers: String::new(),
            heading: None,
            heading_level: None,
            embedding: None,
        }],
        &[],
    )
    .expect("upsert file");
}

#[test]
fn concept_vectors_replace_per_file_and_decode() {
    use crate::query::concept_vector::fragment_concept_vector;
    use crate::query::search_db::ConceptVectorRow;
    use search_vector::math::{quantized_from_bytes, QuantizedEmbedding};
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    seed_file(&db, "a");
    let row = |text: &str| {
        let vector = fragment_concept_vector(&[text.to_string()]);
        ConceptVectorRow {
            file_id: "a".to_string(),
            fragment_id: "a#frag".to_string(),
            q8: search_vector::math::quantized_to_bytes(&QuantizedEmbedding::from_f32(&vector)),
        }
    };
    let wrote = db
        .replace_concept_vectors(&[row("alpha helper")])
        .expect("replace");
    assert_eq!(wrote, 1);
    let back = db.concept_vectors_for_file("a").expect("read back");
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].q8.len(), CONCEPT_VECTOR_DIMS + 8);
    assert!(quantized_from_bytes(&back[0].q8).is_some(), "decodes");
    // Per-file replace scope: a second write supersedes the first.
    let wrote = db
        .replace_concept_vectors(&[row("beta runner")])
        .expect("replace again");
    assert_eq!(wrote, 1);
    let back = db.concept_vectors_for_file("a").expect("read again");
    assert_eq!(back.len(), 1);
}

#[test]
fn concept_search_finds_covering_entity_at_scale_within_budget() {
    use crate::query::search_db::ConceptVectorRow;
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    // Two thousand distractors plus one target: the exact scan stays
    // interactive and the target ranks first by normalization.
    const DISTRACTORS: usize = 2000;
    let mut rows = Vec::with_capacity(DISTRACTORS + 1);
    for index in 0..DISTRACTORS {
        let name = format!("d{index}");
        seed_file(&db, &name);
        let vector =
            crate::query::concept_vector::fragment_concept_vector(&[format!("zeta zeta {index}")]);
        rows.push(ConceptVectorRow {
            file_id: name.clone(),
            fragment_id: format!("{name}#frag"),
            q8: search_vector::math::quantized_to_bytes(
                &search_vector::math::QuantizedEmbedding::from_f32(&vector),
            ),
        });
    }
    seed_file(&db, "target");
    let target_vector =
        crate::query::concept_vector::fragment_concept_vector(&["alpha helper".to_string()]);
    rows.push(ConceptVectorRow {
        file_id: "target".to_string(),
        fragment_id: "target#frag".to_string(),
        q8: search_vector::math::quantized_to_bytes(
            &search_vector::math::QuantizedEmbedding::from_f32(&target_vector),
        ),
    });
    // One file per replace call would be 2001 transactions; batch by
    // file is already the writer contract, so batch here too.
    for chunk in rows.chunks(250) {
        // concept replace is per-file scoped; chunked writes keep the
        // last write per file, so write each file's rows alone.
        for row in chunk {
            db.replace_concept_vectors(std::slice::from_ref(row))
                .expect("replace");
        }
    }
    let query = concept_query_vector("alpha helper");
    let started = std::time::Instant::now();
    let found = db
        .concept_vectors_filtered(None)
        .expect("scan")
        .into_iter()
        .map(|(id, q8)| {
            let sim = search_vector::math::cosine_similarity_q8(
                &search_vector::math::QuantizedEmbedding::from_f32(&query),
                &q8,
            );
            (id, sim)
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .expect("nonempty");
    let elapsed = started.elapsed();
    assert_eq!(found.0, "target#frag", "covering entity ranks first");
    assert!(
        elapsed.as_millis() < 2000,
        "2k-row exact scan stays interactive: {elapsed:?}"
    );
}

#[test]
fn storage_search_concepts_ranks_covering_entity_first() {
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::RecallStorage;
    use crate::search_types::StorageFilter;
    // End to end through the writer: phrases and concept rows commit
    // together, and the recall storage impl serves the covering
    // entity top-1 with a floor-passing score.
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let write = |file: &str, frag: &str, name: &str, doc: &str, text: &str| {
        let fragment = crate::extractor::PreparedFragment {
            id: frag.to_string(),
            content_text: text.to_string(),
            embedding_text: None,
            range: crate::extractor::FragmentRange {
                start_line: 1,
                end_line: 3,
                start_offset: 0,
                end_offset: 10,
            },
            group: None,
            calls: vec![],
            metadata: Some(crate::extractor::FragmentMetadata::Code {
                symbol_type: crate::search_types::CodeSymbolType::Function,
                symbol_name: Some(name.to_string()),
                scope: None,
                node_type: "function_item".to_string(),
                signature: Some(format!("fn {name}()")),
                doc: Some(doc.to_string()),
                modifiers: vec![],
            }),
        };
        crate::query::writer::FragmentWriter::write_items(
            &db,
            &crate::query::search_db::FileRecord {
                id: file.to_string(),
                absolute_path: format!("/repo/{file}.rs"),
                relative_path: format!("{file}.rs"),
                root_path: "/repo".to_string(),
                size_bytes: 64,
                last_modified_time: 100,
                kind: Some("code".to_string()),
                format: "rust".to_string(),
                content_hash: None,
                index_status: Some("indexed".to_string()),
                fail_count: 0,
                last_error: None,
            },
            crate::search_types::FileKind::Code,
            std::slice::from_ref(&fragment),
            &[],
            &[],
            None,
            crate::query::writer::VectorPolicy::Optional,
        )
        .expect("commit");
    };
    write("f", "fa", "alpha", "Adds one", "fn alpha() {}");
    write("g", "gb", "beta", "Removes two", "fn beta() {}");
    let storage = GuidanceDbStorage::new(&db);
    let query = crate::query::concept_vector::concept_query_vector("alpha adds");
    let hits = storage
        .search_concepts(&query, 10, &StorageFilter::default())
        .expect("search");
    assert!(!hits.is_empty(), "covering entity serves");
    assert_eq!(hits[0].fragment.id, "fa", "alpha ranks first: {hits:?}");
    assert!(
        hits[0].score
            >= f64::from(crate::query::concept_vector::CONCEPT_SIMILARITY_FLOOR),
        "floor-passing score: {}",
        hits[0].score
    );
}
