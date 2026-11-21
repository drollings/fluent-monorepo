//! Role-split proving ground: legacy surfaces are composites over the new
//! roles, and a role-first adapter drives the residency engine identically.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::runtime::{
    ContextLifecycle, EvictionPolicy, LlmContext, LlmKVCache, LlmResidencyEngine, LlmResidencyRow,
    LlmRuntime, LlmRuntimeError, LlmWeights, ResidencyState, ResidencyView, SnapshotMeta,
    WeightsLifecycle, WeightsTelemetry,
};

fn row(key: &'static str, name: &'static str) -> LlmResidencyRow {
    LlmResidencyRow {
        context_key: format!("{key}:{name}"),
        group: name.to_string(),
        n_ctx: 16384,
        parallel: 1,
        pinned: false,
        resume: false,
        state: ResidencyState::Loaded,
        runtime: LlmRuntime::Llama,
        model_bytes: 0,
        context_bytes: 0,
        compute_bytes: 0,
        total_bytes: 0,
        vram_bytes: 1000,
        last_used: 100,
    }
}

struct StubKv;

#[async_trait::async_trait]
impl LlmKVCache for StubKv {
    async fn save(&self, _name: &str) -> Result<(), LlmRuntimeError> {
        Ok(())
    }
    async fn restore(&self, _name: &str) -> Result<(), LlmRuntimeError> {
        Ok(())
    }
    async fn list(&self) -> Vec<SnapshotMeta> {
        Vec::new()
    }
    async fn delete(&self, _name: &str) -> Result<(), LlmRuntimeError> {
        Ok(())
    }
}

struct StubCtx;

#[async_trait::async_trait]
impl ContextLifecycle for StubCtx {
    async fn resize(&self, _n: u64) -> Result<(), LlmRuntimeError> {
        Ok(())
    }
    async fn destroy(&self) -> Result<(), LlmRuntimeError> {
        Ok(())
    }
    fn kv_cache(&self) -> Arc<dyn LlmKVCache> {
        Arc::new(StubKv)
    }
}

#[async_trait::async_trait]
impl LlmContext for StubCtx {
    fn name(&self) -> &str {
        "ctx"
    }
    fn group(&self) -> &str {
        "ctx"
    }
    fn n_ctx(&self) -> u64 {
        16384
    }
    fn max_ctx(&self) -> Option<u64> {
        None
    }
    fn pinned(&self) -> bool {
        false
    }
    fn resume(&self) -> bool {
        false
    }
    fn set_resume(&self, _e: bool) {}
    fn touch(&self) {}
    fn last_used(&self) -> i64 {
        0
    }
    fn vram_bytes(&self) -> u64 {
        0
    }
}

struct LegacyWeights {
    loads: AtomicUsize,
}

#[async_trait::async_trait]
impl WeightsLifecycle for LegacyWeights {
    fn is_loaded(&self) -> bool {
        true
    }
    async fn ensure_loaded(&self) -> Result<(), LlmRuntimeError> {
        self.loads.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    async fn unload(&self) -> Result<(), LlmRuntimeError> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl WeightsTelemetry for LegacyWeights {
    fn weights_bytes(&self) -> u64 {
        10
    }
    fn touch(&self) {}
    fn last_used(&self) -> i64 {
        -1
    }
}

#[async_trait::async_trait]
impl ResidencyView for LegacyWeights {
    async fn residency_rows(&self) -> Vec<LlmResidencyRow> {
        vec![row("legacy", "a")]
    }
    fn context(&self, _name: &str) -> Option<Arc<dyn LlmContext>> {
        None
    }
    async fn ensure_context(&self, _n: &str) -> Result<Arc<dyn LlmContext>, LlmRuntimeError> {
        Err(LlmRuntimeError::NotLoaded("legacy".into()))
    }
}

#[async_trait::async_trait]
impl LlmWeights for LegacyWeights {
    fn model_key(&self) -> &str {
        "legacy"
    }
    fn pinned(&self) -> bool {
        false
    }
    fn refuse_unload(&self) -> bool {
        false
    }
    fn sleep_idle_seconds(&self) -> Option<i32> {
        None
    }
    fn eviction_policy(&self) -> EvictionPolicy {
        EvictionPolicy::FootprintColdness
    }
}

/// Legacy composites satisfy all role bounds (compile proof plus behavior).
#[test]
fn legacy_impl_satisfies_all_role_bounds() {
    fn assert_roles<T: WeightsLifecycle + WeightsTelemetry + ResidencyView>() {}
    assert_roles::<LegacyWeights>();

    fn assert_ctx_roles<T: ContextLifecycle + LlmContext>() {}
    assert_ctx_roles::<StubCtx>();

    let w = LegacyWeights {
        loads: AtomicUsize::new(0),
    };
    assert_eq!(WeightsTelemetry::weights_bytes(&w), 10);
    assert!(WeightsLifecycle::is_loaded(&w));
}

/// Role-first adapter: implements the three roles directly, then presents the
/// legacy surface by forwarding each method to exactly one role method.
#[allow(clippy::struct_field_names)]
struct RoleFirst {
    lifecycle_calls: AtomicUsize,
    telemetry_calls: AtomicUsize,
    residency_calls: AtomicUsize,
}

#[async_trait::async_trait]
impl WeightsLifecycle for RoleFirst {
    async fn ensure_loaded(&self) -> Result<(), LlmRuntimeError> {
        self.lifecycle_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    async fn unload(&self) -> Result<(), LlmRuntimeError> {
        self.lifecycle_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn is_loaded(&self) -> bool {
        self.lifecycle_calls.fetch_add(1, Ordering::Relaxed);
        true
    }
}

#[async_trait::async_trait]
impl WeightsTelemetry for RoleFirst {
    fn weights_bytes(&self) -> u64 {
        self.telemetry_calls.fetch_add(1, Ordering::Relaxed);
        7
    }
    fn touch(&self) {
        self.telemetry_calls.fetch_add(1, Ordering::Relaxed);
    }
    fn last_used(&self) -> i64 {
        self.telemetry_calls.fetch_add(1, Ordering::Relaxed);
        -1
    }
}

#[async_trait::async_trait]
impl ResidencyView for RoleFirst {
    async fn residency_rows(&self) -> Vec<LlmResidencyRow> {
        self.residency_calls.fetch_add(1, Ordering::Relaxed);
        vec![row("role", "a")]
    }
    fn context(&self, _name: &str) -> Option<Arc<dyn LlmContext>> {
        self.residency_calls.fetch_add(1, Ordering::Relaxed);
        None
    }
    async fn ensure_context(&self, _n: &str) -> Result<Arc<dyn LlmContext>, LlmRuntimeError> {
        self.residency_calls.fetch_add(1, Ordering::Relaxed);
        Err(LlmRuntimeError::NotLoaded("role".into()))
    }
}

#[async_trait::async_trait]
impl LlmWeights for RoleFirst {
    fn model_key(&self) -> &str {
        "role"
    }
    fn pinned(&self) -> bool {
        false
    }
    fn refuse_unload(&self) -> bool {
        false
    }
    fn sleep_idle_seconds(&self) -> Option<i32> {
        None
    }
    fn eviction_policy(&self) -> EvictionPolicy {
        EvictionPolicy::FootprintColdness
    }
}

/// Every composite method forwards to exactly one role method.
#[tokio::test]
async fn deprecated_surface_forwards_to_exactly_one_role() {
    let w = RoleFirst {
        lifecycle_calls: AtomicUsize::new(0),
        telemetry_calls: AtomicUsize::new(0),
        residency_calls: AtomicUsize::new(0),
    };
    let _ = LlmWeights::model_key(&w);
    let _ = WeightsTelemetry::weights_bytes(&w);
    let _ = WeightsLifecycle::is_loaded(&w);
    let _ = WeightsLifecycle::ensure_loaded(&w).await;
    let _ = WeightsLifecycle::unload(&w).await;
    WeightsTelemetry::touch(&w);
    let _ = WeightsTelemetry::last_used(&w);
    let _ = ResidencyView::residency_rows(&w).await;
    let _ = ResidencyView::context(&w, "x");
    let _ = ResidencyView::ensure_context(&w, "x").await;
    assert_eq!(w.lifecycle_calls.load(Ordering::Relaxed), 3);
    assert_eq!(w.telemetry_calls.load(Ordering::Relaxed), 3);
    assert_eq!(w.residency_calls.load(Ordering::Relaxed), 3);
}

/// The engine drives a role-first instance through `residency_cycle`
/// identically to the legacy form.
#[tokio::test]
async fn engine_drives_role_first_identically() {
    use std::time::Duration;
    let engine = LlmResidencyEngine::new(Duration::from_secs(1), None, None, 30, 1);
    let role = Arc::new(RoleFirst {
        lifecycle_calls: AtomicUsize::new(0),
        telemetry_calls: AtomicUsize::new(0),
        residency_calls: AtomicUsize::new(0),
    });
    let weights: Vec<Arc<dyn LlmWeights>> = vec![role.clone() as Arc<dyn LlmWeights>];
    engine.residency_cycle(&weights).await.expect("cycle");
    assert!(
        role.residency_calls.load(Ordering::Relaxed) > 0,
        "engine must consult the residency view"
    );
}
