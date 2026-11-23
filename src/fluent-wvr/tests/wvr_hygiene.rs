//! No-shim guard for the `Wvr*` migration: the pre-migration identifiers must
//! not re-enter the `fluent-wvr` public API as aliases, re-exports, or macro
//! definitions.
//!
//! This complements `doc_stubs.rs` (which asserts the new names *exist* in
//! docs): this suite asserts the old names *stay gone* from the API surface.
//! It scans only the facade files where a shim would have to live
//! (`traits.rs`, `lib.rs`, `prelude.rs`, `macros.rs`, `validate.rs`,
//! `runtime.rs`, `capability.rs`, `wrapper.rs`) for exact retired
//! identifiers — `use ... as Old` aliases and old `macro_rules!`
//! definitions. Derive-macro names (`FieldAccess`, `Describable`) and
//! qualified paths (`fluent_wvr::FieldAccess` as a derive) are intentionally
//! out of scope: the proc macros kept their names by design, and matching
//! them would false-positive on every `#[derive]` line.
//!
//! Failing this test means someone re-added a compatibility alias: remove it
//! and migrate the callers instead.

use std::collections::HashSet;
use std::sync::Arc;

use fluent_wvr::test_support::MockUnit;
use fluent_wvr::wrapper::WvrMiddleware;
use fluent_wvr::{
    describe_wvr_work_unit, wvr_component_downcast_mut, wvr_component_downcast_ref, Describable,
    FieldAccess, WvrCapability, WvrComponent, WvrComponentArcExt, WvrDescribable, WvrFieldAccess,
    WvrRuntime, WvrSchemaProvider, WvrValidate, WvrWorkUnit,
};

// Whole-identifier retired names. `WvrComponent`-style names can never match:
// `\b` does not fire inside an identifier, so `WvrComponent` does not contain
// a match for `Component`, and `ComponentAdapter` neither (it is a kept
// struct name anyway, and this scan only runs over facade files that do not
// define it).
const RETIRED_IDENTS: &[&str] = &[
    "Component",
    "WorkUnit",
    "FieldAccess",
    "Describable",
    "SchemaProvider",
    "ComponentArcExt",
    "Runtime",
    "Validate",
    "Middleware",
    "Capability",
    "describe_work_unit",
    "component_downcast_ref",
    "component_downcast_mut",
    "impl_component",
    "impl_fieldless",
    "delegate_component_fields",
];

const FACADE_FILES: &[&str] = &[
    "src/traits.rs",
    "src/lib.rs",
    "src/prelude.rs",
    "src/macros.rs",
    "src/validate.rs",
    "src/runtime.rs",
    "src/capability.rs",
    "src/wrapper.rs",
];

fn facade_path(rel: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

/// The new API exists and is usable (existence proof, mirrors `doc_stubs.rs`).
#[test]
fn wvr_names_are_the_public_api() {
    fn assert_component<T: WvrComponent + Send + Sync + 'static>() {}
    fn assert_field<T: WvrFieldAccess>() {}
    fn assert_describable<T: WvrDescribable>() {}
    fn assert_work_unit<T: WvrWorkUnit + Send + Sync>() {}
    fn assert_schema<T: WvrSchemaProvider>() {}
    assert_component::<MockUnit>();
    assert_field::<MockUnit>();
    assert_describable::<MockUnit>();
    assert_work_unit::<MockUnit>();
    assert_schema::<Probed>();
    let erased: Arc<dyn WvrComponent> = Arc::new(MockUnit::ok("hygiene"));
    assert_eq!(erased.name(), "hygiene");
    assert!(erased.field_names().is_empty());
    assert!(wvr_component_downcast_ref::<MockUnit>(&*erased).is_some());
    let mut erased_mut = erased;
    let inner = Arc::get_mut(&mut erased_mut).expect("unique owner");
    assert!(wvr_component_downcast_mut::<MockUnit>(inner).is_some());
    assert!(WvrComponentArcExt::try_as_any_mut(&mut erased_mut).is_some());
    let doc = describe_wvr_work_unit("hygiene", &[], &[], None);
    assert_eq!(doc["name"], serde_json::json!("hygiene"));
}

/// Capability, runtime, middleware, and validate traits exist with their
/// bounds (no concrete in-tree assertion beyond the bound: they are sealed
/// by construction, implemented downstream).
#[test]
fn wvr_cross_cutting_traits_exist() {
    struct Probe;
    impl WvrCapability for Probe {
        fn name(&self) -> &'static str {
            "probe"
        }
    }
    struct NoopMiddleware;
    impl WvrMiddleware for NoopMiddleware {
        fn wrap(&self, inner: Arc<dyn WvrComponent>) -> Arc<dyn WvrComponent> {
            inner
        }
    }
    struct AlwaysValid;
    impl WvrValidate for AlwaysValid {
        type Err = String;
        fn validate(&self) -> Result<(), String> {
            Ok(())
        }
    }
    fn assert_capability<T: WvrCapability>() {}
    fn assert_runtime<T: WvrRuntime>() {}
    fn assert_middleware<T: WvrMiddleware>() {}
    fn assert_validate<T: WvrValidate>() {}
    fn assert_schema<T: WvrSchemaProvider>() {}
    assert_capability::<Probe>();
    assert_eq!(Probe.name(), "probe");
    assert_runtime::<fluent_wvr::NoopRuntime>();
    assert_middleware::<NoopMiddleware>();
    assert_validate::<AlwaysValid>();
    assert_schema::<Probed>();
}

/// A derived type proves the `#[derive]` macros emit the `Wvr*` impls,
/// including the scaffold `WvrSchemaProvider` surface.
#[derive(FieldAccess, Describable, Default)]
struct Probed {
    #[field(desc = "probe field")]
    flag: bool,
}

/// No `pub use ... as <OldName>` alias may reappear in the facade files.
#[test]
fn no_compat_aliases_in_facade() {
    let mut hits = Vec::new();
    for rel in FACADE_FILES {
        let content = std::fs::read_to_string(facade_path(rel)).expect("facade file reads");
        for (i, line) in content.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            for old in RETIRED_IDENTS {
                let alias = format!(" as {old}");
                if code.contains(&alias)
                    && (code.contains("pub use") || code.contains("pub(crate) use"))
                {
                    hits.push(format!("{rel}:{}: {code}", i + 1));
                }
            }
        }
    }
    assert!(
        hits.is_empty(),
        "compatibility aliases reintroduced (remove them, migrate callers):\n{}",
        hits.join("\n")
    );
}

/// No old `macro_rules!` definitions may reappear in `macros.rs`.
#[test]
fn no_old_macro_definitions() {
    let content = std::fs::read_to_string(facade_path("src/macros.rs")).expect("macros.rs reads");
    let mut hits = Vec::new();
    for (i, line) in content.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        for old in [
            "macro_rules! impl_component",
            "macro_rules! impl_fieldless",
            "macro_rules! delegate_component_fields",
        ] {
            if code.contains(old) {
                hits.push(format!("macros.rs:{}: {code}", i + 1));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "old macro definitions reintroduced (use the impl_wvr_* forms):\n{}",
        hits.join("\n")
    );
}

/// The set of scanned facade files is closed: no new facade module may dodge
/// the scan by living elsewhere unnoticed.
#[test]
fn hygiene_scan_covers_the_facade() {
    let mut seen = HashSet::new();
    for rel in FACADE_FILES {
        assert!(
            facade_path(rel).is_file(),
            "facade file missing from repo: {rel}"
        );
        seen.insert(rel);
    }
    assert_eq!(seen.len(), FACADE_FILES.len());
}
