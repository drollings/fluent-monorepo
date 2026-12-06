use std::collections::HashMap;
use std::sync::Arc;

use internment::ArcIntern;

use crate::{
    FieldError, WorkContext, WorkError, WorkOutput, WvrComponent, WvrDescribable, WvrFieldAccess,
    WvrWorkUnit, impl_wvr_component, impl_wvr_fieldless,
};

/// Override for one `WvrComponent` facet: runs in place of the inner `execute`.
pub type ExecuteFn = Arc<dyn Fn(&WorkContext) -> Result<WorkOutput, WorkError> + Send + Sync>;

/// A wrapper that adapts any `Arc<dyn WvrComponent>` at runtime.
///
/// `ComponentAdapter` lets callers override one or more of the four
/// `WvrComponent` facets — `name`, `execute`, and any field — without
/// subclassing or owning the inner component. Overrides stack in
/// reverse order of insertion (last override wins), so a caller that
/// wraps a component multiple times can layer configuration.
///
/// # When to use
///
/// - **Configuration injection** — wrap a component to set a field
///   that the inner type does not expose.
/// - **Behavior override** — swap `execute` for a test double or a
///   memoized fast-path without touching the inner implementation.
/// - **Renaming** — keep the inner name as the canonical identifier
///   while presenting a stable, user-facing name in error messages
///   or schemas.
///
/// # When NOT to use
///
/// - If you own the inner type, configure it directly — `Arc::get_mut`
///   + `set_field` is the canonical path.
/// - If the override is permanent, add it to the inner type's impl.
#[derive(Clone)]
pub struct ComponentAdapter {
    inner: Arc<dyn WvrComponent>,
    name_override: Option<String>,
    execute_override: Option<ExecuteFn>,
    field_overrides: HashMap<String, String>,
}

impl ComponentAdapter {
    /// Wrap an `Arc<dyn WvrComponent>` with no overrides — delegates every
    /// call to the inner component.
    pub fn new(inner: Arc<dyn WvrComponent>) -> Self {
        Self {
            inner,
            name_override: None,
            execute_override: None,
            field_overrides: HashMap::new(),
        }
    }

    /// Override the name returned by `WvrWorkUnit::name`. Pass-through to
    /// the inner component if no override is set.
    #[must_use]
    pub fn with_name_override(mut self, name: impl Into<String>) -> Self {
        self.name_override = Some(name.into());
        self
    }

    /// Replace the `execute` implementation. Useful for test doubles
    /// and policy enforcement layers (e.g. an audit wrapper around
    /// an existing component).
    #[must_use]
    pub fn with_execute_override(mut self, f: ExecuteFn) -> Self {
        self.execute_override = Some(f);
        self
    }

    /// Borrow the wrapped component.
    pub fn inner(&self) -> &Arc<dyn WvrComponent> {
        &self.inner
    }

    /// Bulk-set field overrides from a pre-built `HashMap`. Existing
    /// overrides for the same keys are replaced (last write wins, whether
    /// across calls or within one map).
    #[must_use]
    pub fn with_field_overrides(mut self, overrides: HashMap<String, String>) -> Self {
        self.field_overrides.extend(overrides);
        self
    }

    /// Remove all field overrides. After calling this, the inner
    /// component is the sole authority for all field values.
    pub fn clear_field_overrides(&mut self) {
        self.field_overrides.clear();
    }
}

impl crate::WvrWorkUnit for ComponentAdapter {
    fn name(&self) -> &str {
        self.name_override
            .as_deref()
            .unwrap_or_else(|| self.inner.name())
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        self.inner.depends()
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        self.inner.provides()
    }

    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        match &self.execute_override {
            Some(f) => f(ctx),
            None => self.inner.execute(ctx),
        }
    }

    fn default_timeout(&self) -> std::time::Duration {
        self.inner.default_timeout()
    }

    fn type_name(&self) -> &'static str {
        self.inner.type_name()
    }
}

impl WvrFieldAccess for ComponentAdapter {
    fn set_field(&mut self, name: &str, value: &str) -> Result<(), FieldError> {
        // Fail closed when the inner handle is shared: without exclusive
        // access the write cannot be validated against the inner component,
        // so storing it would fork `get_field` (override) from `execute`
        // (inner). The explicit `with_field_overrides` builder remains the
        // deliberate unchecked path.
        match Arc::get_mut(&mut self.inner) {
            Some(inner) => {
                inner.set_field(name, value)?;
                // The write validated, so the inner is authoritative: drop
                // any stale display override for this key and let reads fall
                // through to the inner's canonical result instead of echoing
                // the input spelling. Rejected writes return above and leave
                // the prior overlay intact.
                self.field_overrides.remove(name);
                Ok(())
            }
            None => Err(FieldError::ReadOnly(
                name.to_string(),
                "inner Arc has multiple owners; configure before wrapping".into(),
            )),
        }
    }
    fn get_field(&self, name: &str) -> Result<String, FieldError> {
        if let Some(v) = self.field_overrides.get(name) {
            return Ok(v.clone());
        }
        self.inner.get_field(name)
    }
    fn field_names(&self) -> &'static [&'static str] {
        self.inner.field_names()
    }
}

impl WvrDescribable for ComponentAdapter {
    fn describe(&self) -> serde_json::Value {
        let mut schema = self.inner.describe();
        if let Some(name) = &self.name_override {
            schema["name"] = serde_json::Value::String(name.clone());
        }
        if !self.field_overrides.is_empty() {
            let mut pairs: Vec<(&String, &String)> = self.field_overrides.iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            let arr: Vec<Vec<String>> = pairs
                .into_iter()
                .map(|(k, v)| vec![k.clone(), v.clone()])
                .collect();
            schema["field_overrides"] = serde_json::json!(arr);
        }
        schema["adapted"] = serde_json::Value::Bool(true);
        schema
    }
}

impl_wvr_component!(ComponentAdapter);

/// A first-accepted-wins cascade of `Arc<dyn WvrWorkUnit>` units.
///
/// Runs units in registration order and returns the first *accepted*
/// `WorkOutput` (`WorkOutput::is_accept`, the task-value verdict). An
/// `Ok` output with `success == false` advances to the next unit — the
/// last failure verdict is preserved and returned when no unit is
/// accepted. An `Err` from a unit advances through the ladder's error
/// walk (never terminal here); when every unit errors, the last `Err`
/// is returned (falling back to a descriptive error when the cascade
/// is empty).
///
/// The cascade itself is a `WvrComponent`, so it can be registered, wrapped, or
/// nested like any other unit. `depends`/`provides` are empty — the cascade
/// is a dispatch container, not a producer of assets.
///
/// Members are held as bare `WvrWorkUnit` handles: full `WvrComponent`
/// handles coerce in at the boundary, and behavior-only units register
/// without the reflection surface.
pub struct ComponentCascade {
    units: Vec<Arc<dyn WvrWorkUnit>>,
}

impl ComponentCascade {
    pub fn new() -> Self {
        Self { units: Vec::new() }
    }

    /// Build a cascade from a pre-registered unit list.
    pub fn with_units(units: Vec<Arc<dyn WvrComponent>>) -> Self {
        Self {
            units: units
                .into_iter()
                .map(|u| u as Arc<dyn WvrWorkUnit>)
                .collect(),
        }
    }

    /// Build a cascade from behavior-only units (no `WvrFieldAccess` /
    /// `WvrDescribable` impl required). Verdict routing is identical to
    /// [`with_units`](Self::with_units).
    pub fn with_work_units(units: Vec<Arc<dyn WvrWorkUnit>>) -> Self {
        Self { units }
    }

    /// Append a unit to the end of the cascade.
    ///
    /// Canonical insertion name (it does not build a `WorkContext` or
    /// supervise, unlike `SupervisedBatch::register`).
    pub fn push(&mut self, unit: Arc<dyn WvrComponent>) {
        self.units.push(unit as Arc<dyn WvrWorkUnit>);
    }

    /// Append a behavior-only unit to the end of the cascade. Same
    /// verdict routing as [`push`](Self::push).
    pub fn push_work_unit(&mut self, unit: Arc<dyn WvrWorkUnit>) {
        self.units.push(unit);
    }

    /// Number of units in the cascade.
    pub fn len(&self) -> usize {
        self.units.len()
    }

    /// `true` when the cascade holds no units.
    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    /// Run units in order; return the first *accepted* `WorkOutput`.
    ///
    /// `Ok` outputs with `success == true` win immediately; `Ok` outputs
    /// with `success == false` advance (the last failure verdict is
    /// remembered); `Err` advances through the ladder's error walk. Total
    /// failure returns the last `Err`, else the last failure `Ok(fail)`,
    /// else a descriptive empty-cascade error. A failure verdict never
    /// becomes `WorkError::Execution`, so `is_retryable` and supervisor
    /// accounting keep transport failures distinct from task-value verdicts.
    pub fn execute_first_ok(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        if self.units.is_empty() {
            return Err(WorkError::execution_display(
                "component cascade has no units",
            ));
        }
        let mut last_fail: Option<WorkOutput> = None;
        match crate::ladder::first_accept_in_order_sync(
            &self.units,
            |unit: &Arc<dyn WvrWorkUnit>| match unit.execute(ctx) {
                Ok(output) if output.is_accept() => Ok(Some(output)),
                Ok(output) => {
                    last_fail = Some(output);
                    Ok(None)
                }
                Err(e) => Err(e),
            },
            |_: &WorkError| false,
        ) {
            Ok(Some(output)) => Ok(output),
            Ok(None) => match last_fail {
                Some(fail) => Ok(fail),
                // Unreachable: a non-empty cascade always visits at least one
                // unit, which either succeeds (returning above), records
                // `last_fail`, or propagates its error.
                None => unreachable!("non-empty cascade visited no units"),
            },
            Err(e) => Err(e),
        }
    }

    /// First-accepted-wins plus typed `data` extraction. Shared so Coral's
    /// `TierRegistry::execute` (`src/coral/src/tier_units.rs`) does not
    /// hand-roll the one deserialize hop (`WorkOutput::typed` on write,
    /// `data_take` on read) per call site.
    pub fn execute_typed<T: for<'de> serde::Deserialize<'de>>(
        &self,
        ctx: &WorkContext,
    ) -> Result<T, WorkError> {
        let output = self.execute_first_ok(ctx)?;
        output
            .data_take::<T>()
            .map_err(|e| WorkError::execution_display(e.to_string()))
    }
}

impl Default for ComponentCascade {
    fn default() -> Self {
        Self::new()
    }
}

impl crate::WvrWorkUnit for ComponentCascade {
    fn name(&self) -> &str {
        "component_cascade"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        self.execute_first_ok(ctx)
    }
}

impl_wvr_fieldless!(ComponentCascade);

impl WvrDescribable for ComponentCascade {
    fn describe(&self) -> serde_json::Value {
        let units: Vec<String> = self.units.iter().map(|u| u.name().to_string()).collect();
        serde_json::json!({
            "type": "object",
            "properties": {},
            "required": [],
            "cascade": {
                "first_ok": true,
                "units": units,
            },
        })
    }
}

impl_wvr_component!(ComponentCascade);
