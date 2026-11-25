use crate::hnsw::{make_hnsw, HnswParams};
use crate::math::{knn_brute_force, vec_to_bytes};

const DIMS: usize = 768;

fn lcg(state: &mut u64) -> f32 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040883567);
    ((*state >> 33) as f32) / (u32::MAX as f32) - 0.5
}

fn corpus(n: usize, seed: u64) -> Vec<Vec<f32>> {
    let mut state = seed;
    (0..n)
        .map(|_| (0..DIMS).map(|_| lcg(&mut state)).collect())
        .collect()
}

/// M8.3 crossover probe (measurement only, no asserts): per-scale-tier
/// brute-force scan cost vs HNSW build + query cost at 768 dims, f32
/// row-scan shape (nodes) and q8 blob-scan shape (fragments).
/// HNSW build params stay default — M8.4 sweeps those separately.
#[test]
#[ignore = "soak: crossover timing probe (minutes in dev); run explicitly and record the table"]
fn crossover_table() {
    use std::time::Instant;
    for n in [256_usize, 512, 1024, 2048] {
        let vecs = corpus(n, 0xC805 + n as u64);
        let queries: Vec<Vec<f32>> = (0..5).map(|i| vecs[i * 7].clone()).collect();
        // f32 brute force over borrowed slices (nodes row-scan shape).
        let start = Instant::now();
        for q in &queries {
            let _ = knn_brute_force(
                q,
                vecs.iter().enumerate().map(|(i, v)| (i, v.as_slice())),
                10,
            );
        }
        let brute_f32 = start.elapsed() / queries.len() as u32;
        // q8 brute force over quantized blobs (fragments blob-scan shape).
        let quantized: Vec<crate::math::QuantizedEmbedding> = vecs
            .iter()
            .map(|v| crate::math::QuantizedEmbedding::from_f32(v))
            .collect();
        let blobs: Vec<Vec<u8>> = quantized
            .iter()
            .map(crate::math::quantized_to_bytes)
            .collect();
        let start = Instant::now();
        for q in &queries {
            let qq = crate::math::QuantizedEmbedding::from_f32(q);
            let _ = crate::math::knn_brute_force_q8(&qq, quantized.iter().enumerate(), 10);
        }
        let brute_q8 = start.elapsed() / queries.len() as u32;
        // HNSW default-params build + query + agreement vs f32 brute.
        let start = Instant::now();
        let graph = make_hnsw(&HnswParams::default(), n);
        for (i, v) in vecs.iter().enumerate() {
            graph.insert((v, i));
        }
        let build = start.elapsed();
        let start = Instant::now();
        let mut agree = 0_usize;
        for q in &queries {
            let approx: Vec<usize> = graph
                .search(q, 10, crate::hnsw::default_ef(10))
                .into_iter()
                .map(|n| n.d_id)
                .collect();
            let exact: Vec<usize> = knn_brute_force(
                q,
                vecs.iter().enumerate().map(|(i, v)| (i, v.as_slice())),
                10,
            )
            .into_iter()
            .map(|(id, _)| id)
            .collect();
            agree += approx.iter().filter(|id| exact.contains(id)).count();
        }
        let query = start.elapsed() / queries.len() as u32;
        eprintln!(
            "m8.3 N={n}: brute_f32={brute_f32:?}/q brute_q8={brute_q8:?}/q \
             build={build:?} query={query:?}/q agreement={agree}/{}",
            queries.len() * 10,
        );
        drop(blobs);
        let _ = vec_to_bytes(&vecs[0]);
    }
}
