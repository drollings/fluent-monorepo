//! Recall-error taxonomy: the empty-recall signal vs genuine failures.
//!
//! Included via `#[path]` forwarder in `query/plan.rs`. The empty
//! signal marks abstention (serve nothing); every other variant marks
//! a failure the caller must surface.

use super::*;

#[test]
fn empty_signal_marks_only_empty() {
    let empty = RecallError::empty("no rows for probe");
    assert!(empty.is_empty(), "constructed empty must mark");
    for other in [
        RecallError::EmptyRoutes,
        RecallError::Db("database error: sqlite error: busy".to_string()),
        RecallError::Embed("boom".to_string()),
        RecallError::EntityNotFound("missing".to_string()),
    ] {
        assert!(!other.is_empty(), "genuine failure must not mark: {other}");
    }
}

#[test]
fn empty_display_carries_context() {
    let error = RecallError::empty("probe context");
    let text = error.to_string();
    assert!(
        text.contains("probe context"),
        "context travels in the message: {text}"
    );
    assert!(
        !text.contains("No results") && !text.contains("no rows"),
        "typed signal never leans on prose: {text}"
    );
}

#[test]
fn plan_failures_stay_typed_and_coded() {
    let error = RecallError::EmptyRoutes;
    assert!(!error.is_empty());
    assert_eq!(error.code(), Some(codes::EMPTY_ROUTES));
    let empty = RecallError::empty("x");
    assert_eq!(
        empty.code(),
        None,
        "empty is a recall signal, not a plan code"
    );
}
