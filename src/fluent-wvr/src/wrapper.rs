use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use common_core::metrics::LatencyHistogram;
use internment::ArcIntern;
use tracing::info;

use crate::{
    impl_component, impl_fieldless, Component, Describable, FieldAccess, FieldError, MetadataValue,
    WorkContext, WorkError, WorkOutput, WorkUnit,
};

pub struct RetryResult<T> {
    pub result: T,
    pub attempts: usize,
}

/// Retry a synchronous closure with jittered-exponential backoff using
/// `std::thread::sleep`.
///
/// The delay schedule is delegated to `common_core::retry::backoff_ms`
/// (base × 2^(attempt-1) plus 100% jitter). This is the synchronous,
/// explicitly-blocking counterpart to `common_core::retry::retry_async`;
/// it is documented as such and must NOT be called from a `WorkUnit::execute`
/// body (the WorkUnit purity contract — see `WorkUnit`'s doc comment).
pub fn retry_call<F, T, E>(max_attempts: usize, base_ms: u64, f: F) -> Result<RetryResult<T>, E>
where
    F: Fn() -> Result<T, E>,
{
    debug_assert!(max_attempts >= 1);
    let mut attempts = 0;
    loop {
        attempts += 1;
        match f() {
            Ok(v) => {
                return Ok(RetryResult {
                    result: v,
                    attempts,
                })
            }
            Err(e) => {
                if attempts >= max_attempts {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(common_core::retry::backoff_ms(
                    base_ms,
                    attempts as u32,
                    100,
                )));
            }
        }
    }
}

/// Retry a synchronous closure with a fail-fast arm and a per-attempt hook.
///
/// Sibling of [`retry_call`] for callers that must abort at once on one
/// error class (auth/config) while retrying another (transport), and
/// observe each attempt (latency attribution). `op` runs up to
/// `max_attempts` times (must be ≥ 1): `Ok` returns at once; `Err`
/// returns at once when `is_fail_fast` holds; otherwise a retryable
/// error sleeps `backoff_ms(base_ms, attempt, jitter_pct)` before the
/// next attempt, and a non-retryable error or an exhausted budget
/// returns the error. `on_attempt` fires after every attempt with the
/// 1-based attempt number, its start time, and whether it succeeded.
/// Explicitly blocking — never call it from a `WorkUnit::execute` body.
pub fn retry_call_verdict<T, E>(
    max_attempts: u32,
    base_ms: u64,
    jitter_pct: u32,
    is_fail_fast: impl Fn(&E) -> bool,
    is_retryable: impl Fn(&E) -> bool,
    mut on_attempt: impl FnMut(u32, Instant, bool),
    mut op: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    assert!(max_attempts >= 1);
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        let started = Instant::now();
        match op() {
            Ok(value) => {
                on_attempt(attempt, started, true);
                return Ok(value);
            }
            Err(e) => {
                on_attempt(attempt, started, false);
                if is_fail_fast(&e) || attempt >= max_attempts || !is_retryable(&e) {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(common_core::retry::backoff_ms(
                    base_ms, attempt, jitter_pct,
                )));
            }
        }
    }
}

/// A `WorkUnit` wrapper that logs execution timing and optionally records
/// durations into a shared `LatencyHistogram`.
///
/// # Examples
///
/// ```no_run
/// use std::sync::Arc;
/// use fluent_wvr::wrapper::Instrumented;
/// use common_core::metrics::LatencyHistogram;
/// # use fluent_wvr::{WorkUnit, WorkContext, WorkOutput, WorkError};
/// # use internment::ArcIntern;
/// # struct MyUnit;
/// # impl WorkUnit for MyUnit {
/// #     fn name(&self) -> &str { "my_unit" }
/// #     fn depends(&self) -> &[ArcIntern<str>] { &[] }
/// #     fn provides(&self) -> &[ArcIntern<str>] { &[] }
/// #     fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> { Ok(WorkOutput::ok("ok")) }
/// # }
///
/// let hist = Arc::new(LatencyHistogram::new());
/// let unit = Instrumented::with_metrics(MyUnit, "my.unit", hist.clone());
/// // unit.execute(ctx) will log timing and record to hist
/// ```
#[derive(Clone)]
pub struct Instrumented<U> {
    inner: U,
    label: String,
    histogram: Option<Arc<LatencyHistogram>>,
}

impl<U: WorkUnit> Instrumented<U> {
    pub fn new(inner: U, label: impl Into<String>) -> Self {
        Self {
            inner,
            label: label.into(),
            histogram: None,
        }
    }

    /// Build an `Instrumented` wrapper that, in addition to `tracing::info!`
    /// on every `execute`, records the observed execution duration into a
    /// shared `LatencyHistogram`.
    ///
    /// # In-tree consumer
    ///
    /// Coral's `QueueReactor` wraps each tier (`L3GraphUnit`,
    /// `L4SemanticUnit`, `L5FrontierUnit`) in `Instrumented::with_metrics`
    /// before type erasure into `Arc<dyn Component>`. The per-tier
    /// histograms are exposed via the `coral_stats` MCP method.
    pub fn with_metrics(
        inner: U,
        label: impl Into<String>,
        histogram: Arc<LatencyHistogram>,
    ) -> Self {
        Self {
            inner,
            label: label.into(),
            histogram: Some(histogram),
        }
    }

    /// Borrow the wrapped unit.
    ///
    /// Downcasting stops at the outermost wrapper by design — `as_any`
    /// yields the wrapper, never the inner type — so unwrapping a chain
    /// means calling `inner()` one layer at a time:
    ///
    /// ```rust
    /// use std::sync::Arc;
    /// use fluent_wvr::prelude::*;
    /// use fluent_wvr::test_support::MockUnit;
    ///
    /// let erased: Arc<dyn Component> = Arc::new(Instrumented::new(
    ///     ComponentAdapter::new(Arc::new(MockUnit::ok("leaf"))),
    ///     "layer",
    /// ));
    /// // Outermost wins: the leaf is invisible until each layer is peeled.
    /// assert!(fluent_wvr::component_downcast_ref::<MockUnit>(&*erased).is_none());
    /// let outer =
    ///     fluent_wvr::component_downcast_ref::<Instrumented<ComponentAdapter>>(&*erased)
    ///         .expect("outer wrapper");
    /// let mid: &ComponentAdapter = outer.inner();
    /// assert!(
    ///     fluent_wvr::component_downcast_ref::<MockUnit>(&**mid.inner()).is_some(),
    ///     "two inner() hops reach the wrapped component"
    /// );
    /// ```
    pub fn inner(&self) -> &U {
        &self.inner
    }
}

impl<U: WorkUnit> WorkUnit for Instrumented<U> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        self.inner.depends()
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        self.inner.provides()
    }

    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let start = Instant::now();
        let result = self.inner.execute(ctx);
        let elapsed = start.elapsed();
        if let Some(ref hist) = self.histogram {
            hist.observe_duration(start);
        }
        info!(target: "instrumented", label = %self.label, elapsed = ?elapsed, name = %self.inner.name(), "executed");
        result
    }

    fn default_timeout(&self) -> std::time::Duration {
        self.inner.default_timeout()
    }

    fn type_name(&self) -> &'static str {
        self.inner.type_name()
    }
}

impl<U: crate::Component> FieldAccess for Instrumented<U> {
    fn set_field(&mut self, name: &str, value: &str) -> Result<(), FieldError> {
        <U as FieldAccess>::set_field(&mut self.inner, name, value)
    }
    fn get_field(&self, name: &str) -> Result<String, FieldError> {
        <U as FieldAccess>::get_field(&self.inner, name)
    }
    fn field_names(&self) -> &'static [&'static str] {
        <U as FieldAccess>::field_names(&self.inner)
    }
}

impl<U: crate::Component> crate::Describable for Instrumented<U> {
    fn describe(&self) -> serde_json::Value {
        <U as crate::Describable>::describe(&self.inner)
    }
}

impl_component!(generic (U: crate::Component + 'static) for Instrumented<U>);

/// Override for one `Component` facet: runs in place of the inner `execute`.
pub type ExecuteFn = Arc<dyn Fn(&WorkContext) -> Result<WorkOutput, WorkError> + Send + Sync>;

/// A wrapper that adapts any `Arc<dyn Component>` at runtime.
///
/// `ComponentAdapter` lets callers override one or more of the four
/// `Component` facets — `name`, `execute`, and any field — without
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
    inner: Arc<dyn Component>,
    name_override: Option<String>,
    execute_override: Option<ExecuteFn>,
    field_overrides: HashMap<String, String>,
}

impl ComponentAdapter {
    /// Wrap an `Arc<dyn Component>` with no overrides — delegates every
    /// call to the inner component.
    pub fn new(inner: Arc<dyn Component>) -> Self {
        Self {
            inner,
            name_override: None,
            execute_override: None,
            field_overrides: HashMap::new(),
        }
    }

    /// Override the name returned by `WorkUnit::name`. Pass-through to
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
    pub fn inner(&self) -> &Arc<dyn Component> {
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

impl WorkUnit for ComponentAdapter {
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

impl FieldAccess for ComponentAdapter {
    fn set_field(&mut self, name: &str, value: &str) -> Result<(), FieldError> {
        // Fail closed when the inner handle is shared: without exclusive
        // access the write cannot be validated against the inner component,
        // so storing it would fork `get_field` (override) from `execute`
        // (inner). The explicit `with_field_overrides` builder remains the
        // deliberate unchecked path.
        match Arc::get_mut(&mut self.inner) {
            Some(inner) => {
                inner.set_field(name, value)?;
                self.field_overrides.insert(name.into(), value.into());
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

impl Describable for ComponentAdapter {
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

impl_component!(ComponentAdapter);

/// A first-accepted-wins cascade of `Arc<dyn Component>` units.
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
/// The cascade itself is a `Component`, so it can be registered, wrapped, or
/// nested like any other unit. `depends`/`provides` are empty — the cascade
/// is a dispatch container, not a producer of assets.
pub struct ComponentCascade {
    units: Vec<Arc<dyn Component>>,
}

impl ComponentCascade {
    pub fn new() -> Self {
        Self { units: Vec::new() }
    }

    /// Build a cascade from a pre-registered unit list.
    pub fn with_units(units: Vec<Arc<dyn Component>>) -> Self {
        Self { units }
    }

    /// Append a unit to the end of the cascade.
    ///
    /// Canonical insertion name. [`register`](Self::register) is the
    /// backward-compatible alias (it does not build a `WorkContext` or
    /// supervise, unlike `SupervisedBatch::register`).
    pub fn push(&mut self, unit: Arc<dyn Component>) {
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
            |unit: &Arc<dyn Component>| match unit.execute(ctx) {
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

impl WorkUnit for ComponentCascade {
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

impl_fieldless!(ComponentCascade);

impl Describable for ComponentCascade {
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

impl_component!(ComponentCascade);

/// Post-erasure Component wrapper. Unlike the newtype wrappers
/// (`Instrumented`, `ComponentAdapter`), middleware wraps an
/// already-erased `Arc<dyn Component>`.
pub trait Middleware: Send + Sync {
    fn wrap(&self, inner: Arc<dyn Component>) -> Arc<dyn Component>;
}

/// Ordered chain of `Middleware` layers.  `apply` folds the component
/// through each layer: `result = inner; for mw in &middlewares { result = mw.wrap(result); }`.
pub struct MiddlewareChain {
    middlewares: Vec<Box<dyn Middleware>>,
}

impl MiddlewareChain {
    pub fn new() -> Self {
        Self {
            middlewares: Vec::new(),
        }
    }
    #[must_use]
    pub fn push(mut self, m: Box<dyn Middleware>) -> Self {
        self.middlewares.push(m);
        self
    }
    pub fn apply(&self, unit: Arc<dyn Component>) -> Arc<dyn Component> {
        let mut result = unit;
        for mw in &self.middlewares {
            result = mw.wrap(result);
        }
        result
    }
}

impl Default for MiddlewareChain {
    fn default() -> Self {
        Self::new()
    }
}

/// A sequential, fallible step chain.  Steps are applied in registration
/// order.  Optional steps (gated by `.maybe(condition, step)`) are skipped
/// when their condition returns false.
pub struct Pipeline<'a, T: 'a, E> {
    steps: Vec<Step<'a, T, E>>,
}

type StepFn<'a, T, E> = Box<dyn FnMut(&mut T) -> Result<(), E> + Send + Sync + 'a>;
type StepCond<'a, T> = Box<dyn Fn(&T) -> bool + Send + Sync + 'a>;

enum Step<'a, T: 'a, E> {
    Required(StepFn<'a, T, E>),
    Optional {
        condition: StepCond<'a, T>,
        step: StepFn<'a, T, E>,
    },
}

impl<'a, T: 'a, E> Pipeline<'a, T, E> {
    pub fn new() -> Self {
        Self { steps: Vec::new() }
    }

    #[must_use]
    pub fn step(mut self, f: impl FnMut(&mut T) -> Result<(), E> + Send + Sync + 'a) -> Self {
        self.steps.push(Step::Required(Box::new(f)));
        self
    }

    #[must_use]
    pub fn maybe(
        mut self,
        condition: impl Fn(&T) -> bool + Send + Sync + 'a,
        step: impl FnMut(&mut T) -> Result<(), E> + Send + Sync + 'a,
    ) -> Self {
        self.steps.push(Step::Optional {
            condition: Box::new(condition),
            step: Box::new(step),
        });
        self
    }

    pub fn run(&mut self, initial: &mut T) -> Result<(), E> {
        for step in &mut self.steps {
            match step {
                Step::Required(f) => f(initial)?,
                Step::Optional { condition, step } => {
                    if condition(initial) {
                        step(initial)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl<'a, T: 'a, E> Default for Pipeline<'a, T, E> {
    fn default() -> Self {
        Self::new()
    }
}

/// Wraps a `Component` with a name suffix (useful for scatter-gather SupervisedBatch
/// dispatch where the same component type is registered multiple times).
///
/// `execute` merges the batch-supplied runtime (`ctx.rt`) with per-task
/// configuration from `self.ctx`, so the task gets the live runtime but
/// retains its own capabilities and metadata. The scatter suffix additionally
/// travels in the merged context's metadata under `"task_suffix"`, so the
/// inner unit can observe which shard it runs as without any extra channel.
pub struct SuffixedComponent {
    inner: Arc<dyn Component>,
    name: String,
    suffix: String,
    ctx: WorkContext,
}

impl SuffixedComponent {
    pub fn new(inner: Arc<dyn Component>, suffix: impl AsRef<str>, ctx: WorkContext) -> Self {
        let suffix = suffix.as_ref().to_owned();
        let name = format!("{}:{suffix}", inner.name());
        Self {
            inner,
            name,
            suffix,
            ctx,
        }
    }

    /// Borrow the wrapped component. Pairs with `Instrumented::inner` and
    /// `ComponentAdapter::inner` for layer-by-layer unwrapping after
    /// type erasure: each call peels exactly one wrapper.
    pub fn inner(&self) -> &Arc<dyn Component> {
        &self.inner
    }
}

impl WorkUnit for SuffixedComponent {
    fn name(&self) -> &str {
        &self.name
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        self.inner.depends()
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        self.inner.provides()
    }
    fn execute(&self, batch_ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let mut merged = WorkContext {
            rt: Arc::clone(&batch_ctx.rt),
            ..self.ctx.clone()
        };
        merged.metadata.insert(
            "task_suffix".to_owned(),
            MetadataValue::from(self.suffix.as_str()),
        );
        self.inner.execute(&merged)
    }
    fn default_timeout(&self) -> std::time::Duration {
        self.inner.default_timeout()
    }
    fn type_name(&self) -> &'static str {
        self.inner.type_name()
    }
}

impl FieldAccess for SuffixedComponent {
    fn set_field(&mut self, name: &str, value: &str) -> Result<(), FieldError> {
        self.inner.set_field(name, value)
    }
    fn get_field(&self, name: &str) -> Result<String, FieldError> {
        self.inner.get_field(name)
    }
    fn field_names(&self) -> &'static [&'static str] {
        self.inner.field_names()
    }
}

impl Describable for SuffixedComponent {
    fn describe(&self) -> serde_json::Value {
        self.inner.describe()
    }
}

impl_component!(SuffixedComponent);
