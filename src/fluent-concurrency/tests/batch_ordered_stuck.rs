use std::sync::Arc;

use fluent_wvr::CapabilitySet;
use fluent_wvr_testutil::StubComponent;

fn ordered_batch() -> crate::batch::SupervisedBatch {
    crate::batch::SupervisedBatch::new_with_config(
        crate::tokio_runtime(),
        CapabilitySet::new(),
        crate::batch::SupervisedBatchConfig {
            execution_order: crate::batch::ExecutionOrder::DependencyOrdered,
            ..crate::batch::SupervisedBatchConfig::default()
        },
    )
}

#[tokio::test(start_paused = true)]
async fn stuck_pending_missing_asset_reports_aborted() {
    // Root A succeeds; B waits on an asset no unit ever provides. The batch
    // must terminate and report B as Aborted — never drop it silently.
    let mut batch = ordered_batch();
    batch
        .register(Arc::new(StubComponent::ok("a").with_provides("asset-a")))
        .unwrap();
    batch
        .register(Arc::new(
            StubComponent::ok("b")
                .with_dep("asset-a")
                .with_dep("never_provided"),
        ))
        .unwrap();
    let summary = batch.await;
    assert_eq!(summary.completed.len(), 1, "root still completes");
    assert_eq!(summary.failed.len(), 0);
    assert_eq!(summary.cancelled.len(), 1, "stuck unit is reported");
    #[allow(clippy::cmp_owned)]
    {
        assert!(
            matches!(
                &summary.cancelled[0],
                crate::batch::SupervisedBatchEvent::Cancelled {
                    name,
                    reason: crate::batch::CancelReason::Aborted,
                } if name.to_string() == "b"
            ),
            "missing-asset pending unit reports Aborted, got {:?}",
            summary.cancelled
        );
    }
}

#[tokio::test(start_paused = true)]
async fn stuck_pending_cycle_reports_aborted() {
    // B and C wait on each other; neither ever becomes ready. Both must
    // surface as Aborted while the independent root completes.
    let mut batch = ordered_batch();
    batch
        .register(Arc::new(StubComponent::ok("a").with_provides("asset-a")))
        .unwrap();
    batch
        .register(Arc::new(
            StubComponent::ok("b")
                .with_dep("asset-a")
                .with_dep("asset-c")
                .with_provides("asset-b"),
        ))
        .unwrap();
    batch
        .register(Arc::new(
            StubComponent::ok("c")
                .with_dep("asset-b")
                .with_provides("asset-c"),
        ))
        .unwrap();
    let summary = batch.await;
    assert_eq!(summary.completed.len(), 1, "root still completes");
    assert_eq!(summary.cancelled.len(), 2, "both cyclic units are reported");
    for event in &summary.cancelled {
        assert!(
            matches!(
                event,
                crate::batch::SupervisedBatchEvent::Cancelled {
                    reason: crate::batch::CancelReason::Aborted,
                    ..
                }
            ),
            "cyclic pending units report Aborted, got {event:?}"
        );
    }
}
