#![forbid(unsafe_code)]

//! ## Fluent WVR — control-plane traits + combinators
//!
//! The shared control plane: `WvrComponent`/`WvrWorkUnit` traits plus the
//! combinators built on them (ladder, cascade, validation, output store,
//! runtime seam, capability gating). Domain logic lives in consumer crates,
//! never here — but the combinators themselves are real implementation,
//! composed by `fluent-dag`, `fluent-llm`, `guidance`, the router, and tests.
//!
//! Stays free of domain dependencies (no rusqlite, no LLM, no domain crates).

extern crate self as fluent_wvr;

pub mod boundary;
pub mod capability;
pub mod coerce;
pub mod dynamic;
pub mod ladder;
pub mod macros;
pub mod metadata;
pub mod runtime;
pub mod store;
pub mod traits;
pub mod validate;
pub mod work;

pub mod prelude;
pub mod wrapper;

pub use boundary::{
    BoundaryError, BoundaryOptions, BoundaryRepair, BoundarySchema, decode_boundary,
    decode_boundary_typed, extract_members, repair_boundary,
};
pub use capability::{
    BlockingJoinError, CURRENT_CAPS, CapabilityError, CapabilitySet, FsCapability, WvrCapability,
    check_capability, run_gated_blocking,
};
pub use coerce::{
    Coercion, LiteralKind, coerce, escape_control_chars, escaped_char, literal_kind, parse_bool,
    parse_int, parse_number, split_top_level, strip_outer_quotes,
};
pub use dynamic::{DynamicComponent, DynamicExecutor};
pub use fluent_wvr_macros::{Describable, FieldAccess};
pub use internment::ArcIntern;
pub use metadata::MetadataValue;
pub use runtime::{NoopRuntime, WvrRuntime, noop_runtime};
pub use store::OutputStore;
pub use traits::{
    FieldError, FieldSchema, WvrComponent, WvrComponentArcExt, WvrDescribable, WvrFieldAccess,
    WvrSchemaProvider, WvrWorkUnit, describe_wvr_work_unit, wvr_component_downcast_mut,
    wvr_component_downcast_ref,
};
pub use validate::{WvrValidate, check_for_execute};
pub use work::{ExecutionFailure, ExecutionKind, WorkContext, WorkError, WorkOutput};

// Re-export string utilities from common-core for use in derive macros and consumers.
pub use common_core::string::{
    contains_ident_word, contains_ignore_case, contains_word, looks_like_identifier, slugify,
    strip_html, truncate_at_sentence,
};

use std::any::Any;
use std::sync::Arc;

impl WvrWorkUnit for Arc<dyn WvrWorkUnit> {
    fn name(&self) -> &str {
        (**self).name()
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        (**self).depends()
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        (**self).provides()
    }
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        (**self).execute(ctx)
    }
    fn default_timeout(&self) -> std::time::Duration {
        (**self).default_timeout()
    }
    fn type_name(&self) -> &'static str {
        (**self).type_name()
    }
}

impl WvrWorkUnit for Arc<dyn WvrComponent> {
    fn name(&self) -> &str {
        (**self).name()
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        (**self).depends()
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        (**self).provides()
    }
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        (**self).execute(ctx)
    }
    fn default_timeout(&self) -> std::time::Duration {
        (**self).default_timeout()
    }
    fn type_name(&self) -> &'static str {
        (**self).type_name()
    }
}

impl WvrFieldAccess for Arc<dyn WvrComponent> {
    fn set_field(&mut self, name: &str, value: &str) -> Result<(), FieldError> {
        Arc::get_mut(self)
            .ok_or_else(|| {
                FieldError::ReadOnly(
                    name.to_string(),
                    "Arc has multiple owners; configure before wrapping".into(),
                )
            })?
            .set_field(name, value)
    }
    fn get_field(&self, name: &str) -> Result<String, FieldError> {
        (**self).get_field(name)
    }
    fn field_names(&self) -> &'static [&'static str] {
        (**self).field_names()
    }
}

impl WvrDescribable for Arc<dyn WvrComponent> {
    fn describe(&self) -> serde_json::Value {
        (**self).describe()
    }
}

impl WvrComponent for Arc<dyn WvrComponent> {
    fn as_any(&self) -> &dyn Any {
        (**self).as_any()
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        // Asymmetric by necessity: `&mut` cannot reach the inner component
        // through a shared `Arc`. When uniquely owned, delegate to the inner
        // component (unchanged behavior). When shared, hand out the `Arc`
        // handle itself as `&mut dyn Any` — sound because
        // `Arc<dyn WvrComponent>: Any` — so a downcast on a shared handle yields
        // the `Arc`, not the inner. Use `WvrComponentArcExt::try_as_any_mut`
        // for fallible inner access.
        // (Two `get_mut` probes: the first borrow ends before the second
        // begins, so the shared-`None` arm can reborrow `self`.)
        if Arc::get_mut(self).is_some() {
            Arc::get_mut(self).expect("probed unique").as_any_mut()
        } else {
            self as &mut dyn Any
        }
    }
}

pub mod test_support;

#[cfg(test)]
mod tests;
