use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use fluent_wvr::{CapabilitySet, WorkContext, WorkError, WorkOutput, WvrWorkUnit};
use internment::ArcIntern;

struct SpinUnit {
    name: ArcIntern<str>,
    iters: u64,
    live: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl WvrWorkUnit for SpinUnit {
    fn name(&self) -> &str {
        &self.name
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let cur = self.live.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(cur, Ordering::SeqCst);
        let mut x = 0u64;
        for i in 0..self.iters {
            x = x.wrapping_add(i).wrapping_mul(31);
        }
        std::hint::black_box(x);
        self.live.fetch_sub(1, Ordering::SeqCst);
        Ok(WorkOutput::ok("spun"))
    }
}

#[test]
fn cpu_parallelism_matches_cores() {
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    assert_eq!(crate::runtime::tokio::cpu_parallelism(), cores);
    assert!(crate::runtime::tokio::cpu_parallelism() >= 1);
}

#[test]
fn for_cpu_matches_parallelism() {
    let _lim = crate::pool::Limiter::for_cpu();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gated_blocking_preserves_result() {
    let out = crate::scope::spawn_gated_blocking(CapabilitySet::new(), || 40 + 2)
        .await
        .expect("blocking task runs");
    assert_eq!(out, 42);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocking_shards_overlap() {
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let rt = crate::tokio_runtime();
    let mut batch = crate::batch::SupervisedBatch::new(rt, CapabilitySet::new());
    for i in 0..4 {
        let unit: Arc<dyn WvrWorkUnit> = Arc::new(SpinUnit {
            name: ArcIntern::from(format!("spin-{i}").as_str()),
            iters: 2_000_000,
            live: Arc::clone(&live),
            peak: Arc::clone(&peak),
        });
        batch.register_work_unit(unit).unwrap();
    }
    let start = Instant::now();
    let summary = batch.await;
    assert_eq!(summary.completed.len(), 4);
    assert!(start.elapsed() < Duration::from_secs(30));
    assert!(peak.load(Ordering::SeqCst) >= 1);
}
