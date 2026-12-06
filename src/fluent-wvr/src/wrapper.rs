use std::sync::Arc;

use internment::ArcIntern;

use crate::{
    FieldError, MetadataValue, WorkContext, WorkError, WorkOutput, WvrComponent, WvrDescribable,
    WvrFieldAccess, WvrWorkUnit, impl_wvr_component,
};

// Structural split (backward-compatible facade): retry helpers,
// `Instrumented`, and the cascade adapters live in their own files;
// everything is re-exported here so `fluent_wvr::wrapper::{retry_call,
// Instrumented, ComponentAdapter, ComponentCascade, ...}` keeps working.
pub mod cascade;
pub mod instrumented;
pub mod retry;

pub use self::cascade::{ComponentAdapter, ComponentCascade, ExecuteFn};
pub use self::instrumented::Instrumented;
pub use self::retry::{RetryResult, retry_call, retry_call_verdict};

/// Post-erasure WvrComponent wrapper. Unlike the newtype wrappers
/// (`Instrumented`, `ComponentAdapter`), middleware wraps an
/// already-erased `Arc<dyn WvrComponent>`.
pub trait WvrMiddleware: Send + Sync {
    fn wrap(&self, inner: Arc<dyn WvrComponent>) -> Arc<dyn WvrComponent>;
}

/// Ordered chain of `WvrMiddleware` layers.  `apply` folds the component
/// through each layer: `result = inner; for mw in &middlewares { result = mw.wrap(result); }`.
pub struct MiddlewareChain {
    middlewares: Vec<Box<dyn WvrMiddleware>>,
}

impl MiddlewareChain {
    pub fn new() -> Self {
        Self {
            middlewares: Vec::new(),
        }
    }
    #[must_use]
    pub fn push(mut self, m: Box<dyn WvrMiddleware>) -> Self {
        self.middlewares.push(m);
        self
    }
    pub fn apply(&self, unit: Arc<dyn WvrComponent>) -> Arc<dyn WvrComponent> {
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

/// Wraps a `WvrComponent` with a name suffix (useful for scatter-gather SupervisedBatch
/// dispatch where the same component type is registered multiple times).
///
/// `execute` merges the batch-supplied runtime (`ctx.rt`) with per-task
/// configuration from `self.ctx`, so the task gets the live runtime but
/// retains its own capabilities and metadata. The scatter suffix additionally
/// travels in the merged context's metadata under `"task_suffix"`, so the
/// inner unit can observe which shard it runs as without any extra channel.
pub struct SuffixedComponent {
    inner: Arc<dyn WvrComponent>,
    name: String,
    suffix: String,
    ctx: WorkContext,
}

impl SuffixedComponent {
    pub fn new(inner: Arc<dyn WvrComponent>, suffix: impl AsRef<str>, ctx: WorkContext) -> Self {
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
    pub fn inner(&self) -> &Arc<dyn WvrComponent> {
        &self.inner
    }
}

impl WvrWorkUnit for SuffixedComponent {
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

impl WvrFieldAccess for SuffixedComponent {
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

impl WvrDescribable for SuffixedComponent {
    fn describe(&self) -> serde_json::Value {
        self.inner.describe()
    }
}

impl_wvr_component!(SuffixedComponent);
