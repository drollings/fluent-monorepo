#![allow(unused_imports)]
use fluent_wvr::prelude::*;
#[allow(unused_imports)]
use fluent_wvr::work::*;
use fluent_wvr::{FieldError, WvrComponent, WvrDescribable, WvrFieldAccess, WvrWorkUnit};

#[test]
fn test_work_context_default() {
    let ctx = WorkContext::default();
    assert!(!ctx.dry_run);
    assert_eq!(ctx.timeout, std::time::Duration::from_secs(30));
    assert!(ctx.outputs.is_empty(), "no outputs queued");
}

#[test]
fn work_context_typed_channel_handoff() {
    let mut ctx = WorkContext::default();
    ctx.set("stage", "deterministic".to_string());
    ctx.set("attempt", 1_i32);

    assert_eq!(
        ctx.get::<String>("stage").unwrap().as_str(),
        "deterministic"
    );
    assert_eq!(ctx.get::<i32>("attempt").as_deref(), Some(&1));
    assert_eq!(ctx.get::<u32>("attempt"), None, "wrong type reads None");
    assert_eq!(ctx.get::<i32>("absent"), None);

    let clone = ctx.clone();
    assert_eq!(
        clone.get::<String>("stage").unwrap().as_str(),
        "deterministic",
        "clone shares the typed allocation"
    );
}

#[test]
fn work_context_typed_channel_overwrite() {
    let mut ctx = WorkContext::default();
    ctx.set("verdict", "passed".to_string());
    ctx.set("verdict", "rerouted".to_string());
    assert_eq!(ctx.get::<String>("verdict").unwrap().as_str(), "rerouted");
}

#[test]
fn test_work_output_helpers() {
    assert!(WorkOutput::ok("done").success);
    assert!(!WorkOutput::fail("error").success);
}

#[test]
fn work_output_typed_and_data_paths_roundtrip() {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct MyData {
        x: i32,
        label: String,
    }
    let data = MyData {
        x: 42,
        label: "hello".into(),
    };
    let output = WorkOutput::typed("ok", &data).unwrap();
    assert!(output.success);
    assert_eq!(output.message, "ok");

    let recovered: MyData = output.data_ref().unwrap();
    assert_eq!(recovered, data);
}

#[test]
fn work_output_typed_returns_err_on_unserializable() {
    /// A type whose `Serialize` impl always fails.
    struct AlwaysFails;
    impl serde::Serialize for AlwaysFails {
        fn serialize<S: serde::Serializer>(&self, _s: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("always fails"))
        }
    }
    let result = WorkOutput::typed("fail", &AlwaysFails);
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("execution failed") || msg.contains("serialize"),
        "error message should describe serialization failure, got: {msg}"
    );
}

#[test]
fn work_output_data_take_consumes_self() {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct MyData {
        x: i32,
    }
    let data = MyData { x: 42 };
    let output = WorkOutput::typed("ok", &data).unwrap();

    let recovered: MyData = output.data_take().unwrap();
    assert_eq!(recovered, data);
    // output is consumed — cannot call data_ref anymore
}

#[test]
fn work_output_typed_lossy_roundtrip() {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct MyData {
        x: i32,
    }
    let data = MyData { x: 42 };
    let output = WorkOutput::typed_lossy("ok", &data);
    assert!(output.success);
    let recovered: MyData = output.data_ref().unwrap();
    assert_eq!(recovered, data);
}

#[test]
fn typed_lossy_serializes_ok() {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct MyData {
        x: i32,
    }
    let data = MyData { x: 42 };
    let output = WorkOutput::typed_lossy("ok", &data);
    assert!(output.success);
    let recovered: MyData = output.data_ref().unwrap();
    assert_eq!(recovered, data);
}

#[test]
fn typed_lossy_never_panics_on_unserializable_payload() {
    // A map with non-string keys cannot serialize to JSON: `typed` reports
    // `Err`, while `typed_lossy` stores the error as a string.
    let bad: std::collections::HashMap<Vec<u8>, i32> = [(vec![0u8], 1)].into_iter().collect();
    assert!(WorkOutput::typed::<std::collections::HashMap<Vec<u8>, i32>>("ok", &bad).is_err());
    let output = WorkOutput::typed_lossy("ok", &bad);
    assert!(output.success);
    assert!(output.data.is_string());
}

#[test]
fn work_output_display_ok() {
    let out = WorkOutput::ok("done");
    assert_eq!(format!("{out}"), "OK: done");
}

#[test]
fn work_output_display_fail() {
    let out = WorkOutput::fail("oops");
    assert_eq!(format!("{out}"), "FAIL: oops");
}

#[test]
fn work_error_partial_eq() {
    let a = WorkError::execution_display("boom");
    let b = WorkError::execution_display("boom");
    assert_eq!(a, b);
}

#[test]
fn work_error_is_retryable_classification() {
    // Execution is a permanent failure — never retry.
    assert!(!WorkError::execution_display("boom").is_retryable());
    // Dependency (prerequisite not yet satisfied) is transient — retry.
    assert!(WorkError::Dependency("awaiting asset".into()).is_retryable());
    // Timeout (budget exhausted under load) is transient — retry.
    assert!(
        WorkError::Timeout {
            duration: std::time::Duration::from_millis(100),
            unit: "u".into()
        }
        .is_retryable()
    );
}

#[test]
fn field_error_partial_eq() {
    let a = FieldError::NotFound("x".into());
    let b = FieldError::NotFound("x".into());
    assert_eq!(a, b);
}

#[test]
fn structured_ref_borrows_without_clone() {
    let mut ctx = WorkContext::default();
    assert!(ctx.try_set_structured("request", &serde_json::json!({"q": "hi"})));
    let borrowed = ctx.structured_ref("request").expect("present");
    assert!(std::ptr::eq(
        borrowed,
        ctx.structured.get("request").expect("stored")
    ));
    assert_eq!(borrowed, &serde_json::json!({"q": "hi"}));
    assert!(ctx.structured_ref("absent").is_none());
}

#[test]
fn structured_owned_delegates_to_borrowed() {
    let mut ctx = WorkContext::default();
    assert!(ctx.try_set_structured("n", &42_u32));
    let owned: u32 = ctx.structured("n").expect("reads");
    assert_eq!(owned, 42);
    let missing = ctx.structured::<u32>("absent").unwrap_err().to_string();
    assert!(
        missing.contains("absent"),
        "missing-key error names the key"
    );
    assert!(ctx.try_set_structured("s", &"not-a-number"));
    assert!(ctx.structured::<u32>("s").is_err());
}

#[test]
fn try_set_structured_reports_inserts() {
    struct Unserializable;
    impl serde::Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _s: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("no representation"))
        }
    }
    let mut ctx = WorkContext::default();
    assert!(ctx.try_set_structured("a", &1_u32));
    assert_eq!(ctx.structured::<u32>("a").expect("inserted"), 1);
    // A value with no JSON representation is refused and the previous
    // value survives.
    assert!(!ctx.try_set_structured("a", &Unserializable));
    assert_eq!(ctx.structured::<u32>("a").expect("previous intact"), 1);
    assert!(!ctx.try_set_structured("never-stored", &Unserializable));
    assert!(ctx.structured_ref("never-stored").is_none());
    // The void setter keeps its signature and delegates.
    assert!(ctx.try_set_structured("b", &"x"));
    assert_eq!(ctx.structured::<String>("b").expect("inserted"), "x");
}

#[test]
fn data_ref_agrees_with_owned_paths() {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct Payload {
        n: u32,
    }
    let out = WorkOutput::typed("ok", &Payload { n: 7 }).expect("typed");
    assert_eq!(
        out.data_ref::<Payload>().expect("borrowed"),
        Payload { n: 7 }
    );
    let borrowed_err = out.data_ref::<Vec<u8>>().unwrap_err().to_string();
    let owned_err = out.clone().data_take::<Vec<u8>>().unwrap_err().to_string();
    assert_eq!(borrowed_err, owned_err, "identical error text on all paths");
}

#[test]
fn cancel_signal_propagates_across_clones_without_touching_outputs() {
    let mut ctx = WorkContext::default();
    assert!(!ctx.is_cancelled());
    let clone = ctx.clone();
    ctx.set_cancelled();
    assert!(ctx.is_cancelled());
    assert!(clone.is_cancelled(), "cancel shares across clones");
    assert!(
        ctx.outputs.is_empty(),
        "cancel leaves the typed store alone"
    );
}

#[test]
fn cancel_key_stays_free_for_user_values() {
    let mut ctx = WorkContext::default();
    ctx.set("cancel", "user-value".to_string());
    assert!(!ctx.is_cancelled(), "user data must not read as cancel");
    assert_eq!(ctx.outputs.len(), 1);
    ctx.set_cancelled();
    assert!(ctx.is_cancelled());
    assert_eq!(
        ctx.get::<String>("cancel").unwrap().as_str(),
        "user-value",
        "cancel signal must not clobber the user key"
    );
}

#[test]
fn default_contexts_share_singleton_noop_runtime() {
    let a = WorkContext::default();
    let b = WorkContext::default();
    assert!(
        std::sync::Arc::ptr_eq(&a.rt, &b.rt),
        "default contexts share one NoopRuntime allocation"
    );
    assert!(
        std::sync::Arc::ptr_eq(&a.rt, &fluent_wvr::noop_runtime()),
        "default context reuses the noop_runtime singleton"
    );
}
