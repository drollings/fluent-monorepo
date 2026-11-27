use crate::hnsw::{HnswParams, make_hnsw};
use crate::math::knn_brute_force;

const DIMS: usize = 768;
const N: usize = 1000;

fn lcg(state: &mut u64) -> f32 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040883567);
    ((*state >> 33) as f32) / (u32::MAX as f32) - 0.5
}

/// M8.4 build-params probe (measurement only, no asserts): recall vs
/// build time at 768 dims for narrow/default/wide
/// (connections, layers, ef_construction). The sweep drives
/// `make_hnsw` directly — no new `hnsw_rs` imports outside the seam.
#[test]
#[ignore = "soak: build-params sweep (minutes in dev); run explicitly and record the table"]
fn build_params_table() {
    use std::time::Instant;
    let mut state = 0x8E14u64;
    let vecs: Vec<Vec<f32>> = (0..N)
        .map(|_| (0..DIMS).map(|_| lcg(&mut state)).collect())
        .collect();
    let queries: Vec<Vec<f32>> = (0..10).map(|i| vecs[i * 13].clone()).collect();
    let ground: Vec<Vec<usize>> = queries
        .iter()
        .map(|q| {
            knn_brute_force(
                q,
                vecs.iter().enumerate().map(|(i, v)| (i, v.as_slice())),
                10,
            )
            .into_iter()
            .map(|(id, _)| id)
            .collect()
        })
        .collect();
    let variants: &[(&str, HnswParams)] = &[
        (
            "narrow",
            HnswParams {
                max_nb_connection: 8,
                max_layer: 8,
                ef_construction: 100,
                initial_capacity: 512,
            },
        ),
        ("default", HnswParams::default()),
        (
            "wide",
            HnswParams {
                max_nb_connection: 32,
                max_layer: 32,
                ef_construction: 400,
                initial_capacity: 2048,
            },
        ),
    ];
    for (name, params) in variants {
        let start = Instant::now();
        let graph = make_hnsw(params, N);
        for (i, v) in vecs.iter().enumerate() {
            graph.insert((v, i));
        }
        let build = start.elapsed();
        let start = Instant::now();
        let mut agree = 0_usize;
        for (q, exact) in queries.iter().zip(ground.iter()) {
            let approx: Vec<usize> = graph
                .search(q, 10, crate::hnsw::default_ef(10))
                .into_iter()
                .map(|n| n.d_id)
                .collect();
            agree += approx.iter().filter(|id| exact.contains(id)).count();
        }
        let query = start.elapsed() / queries.len() as u32;
        eprintln!(
            "m8.4 {name}: build={build:?} query={query:?}/q agreement={agree}/{}",
            queries.len() * 10,
        );
    }
}
