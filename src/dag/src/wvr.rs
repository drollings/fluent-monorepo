//! Fluent WVR integration for DAG crate.
//!
//! This module implements the `WvrComponent`, `WvrWorkUnit`, `WvrFieldAccess`, and
//! `WvrDescribable` traits from `fluent-wvr` for DAG-specific types.
//!
//! If you add a new DAG type that needs Fluent WVR integration, add it here.

pub use fluent_wvr::{
    FieldError, WorkContext, WorkError, WorkOutput, WvrComponent, WvrDescribable, WvrFieldAccess,
    WvrWorkUnit,
};
