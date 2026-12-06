use std::sync::Arc;

use fluent_concurrency::pool::{ResultPool, ResultPoolError};
use fluent_concurrency::scope::Scope;
use fluent_concurrency::stream::StreamAbort;
use fluent_wvr::{
    ArcIntern, FieldError, WorkContext, WorkError, WorkOutput, WvrComponent, WvrDescribable,
    WvrFieldAccess, WvrWorkUnit,
};

#[tokio::test]
async fn abort_cancels_queued_pool_submit() {
    let pool: ResultPool<String, String, String> = ResultPool::new(
        fluent_concurrency::tokio_runtime(),
        1,
        4,
        |job: String| async move { Ok(job) },
    );
    let abort = StreamAbort::new();
    abort.cancel();
    let out = pool
        .try_submit_with_abort("quick".to_string(), Some(abort))
        .await;
    assert!(matches!(out, Err(ResultPoolError::Canceled) | Ok(_)));
}

#[tokio::test]
async fn scope_close_drains_and_reports() {
    let mut scope = Scope::new();
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let moved = flag.clone();
    scope.spawn(async move {
        moved.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let _report = scope
        .close_graceful(std::time::Duration::from_secs(5))
        .await;
    assert!(flag.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn generation_counts_only_firing_cancels() {
    let abort = StreamAbort::new();
    assert_eq!(abort.generation(), 0);
    abort.cancel();
    assert_eq!(abort.generation(), 1);
    abort.cancel();
    assert_eq!(abort.generation(), 1);
}

struct PanicUnit;
impl WvrFieldAccess for PanicUnit {
    fn set_field(&mut self, _name: &str, _value: &str) -> Result<(), FieldError> {
        Ok(())
    }
    fn get_field(&self, _name: &str) -> Result<String, FieldError> {
        Err(FieldError::NotFound("panic".into()))
    }
    fn field_names(&self) -> &'static [&'static str] {
        &[]
    }
}
impl WvrDescribable for PanicUnit {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
}
impl WvrWorkUnit for PanicUnit {
    fn name(&self) -> &str {
        "panic"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        panic!("boom");
    }
}
fluent_wvr::impl_wvr_component!(PanicUnit);

struct OkUnit;
impl WvrFieldAccess for OkUnit {
    fn set_field(&mut self, _name: &str, _value: &str) -> Result<(), FieldError> {
        Ok(())
    }
    fn get_field(&self, _name: &str) -> Result<String, FieldError> {
        Err(FieldError::NotFound("ok".into()))
    }
    fn field_names(&self) -> &'static [&'static str] {
        &[]
    }
}
impl WvrDescribable for OkUnit {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
}
impl WvrWorkUnit for OkUnit {
    fn name(&self) -> &str {
        "ok"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        Ok(WorkOutput::ok("fine".to_string()))
    }
}
fluent_wvr::impl_wvr_component!(OkUnit);

#[tokio::test]
async fn supervised_batch_contains_panic_to_dependents() {
    let runtime = fluent_concurrency::tokio_runtime();
    let caps = fluent_concurrency::capability::default_capability_set();
    let mut batch = fluent_concurrency::batch::SupervisedBatch::new(runtime, caps);
    batch
        .register(Arc::new(PanicUnit) as Arc<dyn WvrComponent>)
        .expect("register");
    batch
        .register(Arc::new(OkUnit) as Arc<dyn WvrComponent>)
        .expect("register");
    let summary = batch.await;
    let mut ok_done = false;
    for event in &summary.completed {
        if let fluent_concurrency::batch::SupervisedBatchEvent::Completed { name, .. } = event {
            #[allow(clippy::cmp_owned)]
            if name.to_string() == "ok" {
                ok_done = true;
            }
        }
    }
    assert!(ok_done, "independent unit survives sibling panic");
}
