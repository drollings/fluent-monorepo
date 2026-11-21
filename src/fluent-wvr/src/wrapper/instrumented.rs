use std::sync::Arc;
use std::time::Instant;

use common_core::metrics::LatencyHistogram;
use internment::ArcIntern;
use tracing::info;

use crate::{
    impl_component, Component, Describable, FieldAccess, FieldError, WorkContext, WorkError,
    WorkOutput, WorkUnit,
};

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

impl<U: Component> FieldAccess for Instrumented<U> {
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

impl<U: Component> Describable for Instrumented<U> {
    fn describe(&self) -> serde_json::Value {
        <U as Describable>::describe(&self.inner)
    }
}

impl_component!(generic (U: Component + 'static) for Instrumented<U>);
