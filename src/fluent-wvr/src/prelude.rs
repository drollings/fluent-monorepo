//! The fluent-wvr prelude — import this in every consumer for the 80% case.
//!
//! ```rust
//! use fluent_wvr::prelude::*;
//! ```

pub use crate::check_for_execute;
// Re-export the derive macros so `#[derive(FieldAccess, Describable)]`
// keeps working through a single prelude glob (the proc-macro names are
// unchanged; only the traits they implement were renamed to `Wvr*`).
pub use crate::wrapper::{
    retry_call, retry_call_verdict, ComponentAdapter, ComponentCascade, ExecuteFn, Instrumented,
    MiddlewareChain, Pipeline, SuffixedComponent, WvrMiddleware,
};
pub use crate::{
    boundary::{
        decode_boundary, decode_boundary_typed, extract_members, repair_boundary, BoundaryError,
        BoundaryOptions,
    },
    describe_wvr_work_unit,
    validate::WvrValidate,
    wvr_component_downcast_mut, wvr_component_downcast_ref, CapabilitySet, DynamicComponent,
    DynamicExecutor, FieldError, MetadataValue, OutputStore, WorkContext, WorkError, WorkOutput,
    WvrCapability, WvrComponent, WvrComponentArcExt, WvrDescribable, WvrFieldAccess, WvrWorkUnit,
};
pub use crate::{delegate_wvr_component_fields, impl_wvr_component, impl_wvr_fieldless};
pub use fluent_wvr_macros::{Describable, FieldAccess};
pub use internment::ArcIntern;
