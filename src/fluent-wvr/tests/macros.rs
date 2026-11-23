#![allow(unused_imports)]
#[allow(unused_imports)]
use fluent_wvr::macros::*;
use fluent_wvr::prelude::*;
use fluent_wvr::{FieldError, WvrComponent, WvrDescribable, WvrFieldAccess, WvrWorkUnit};

use fluent_wvr::prelude::*;
use fluent_wvr::wvr_component_downcast_mut;
use fluent_wvr::wvr_component_downcast_ref;
use internment::ArcIntern;
use std::sync::Arc;

// A concrete component for the concrete `impl_wvr_component!` arm.
struct DemoUnit {
    name: String,
}
impl WvrWorkUnit for DemoUnit {
    fn name(&self) -> &str {
        &self.name
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _: &WorkContext) -> Result<WorkOutput, WorkError> {
        Ok(WorkOutput::ok("demo"))
    }
}
impl WvrFieldAccess for DemoUnit {
    fn set_field(&mut self, _: &str, _: &str) -> Result<(), FieldError> {
        Ok(())
    }
    fn get_field(&self, _: &str) -> Result<String, FieldError> {
        Err(FieldError::NotFound("none".into()))
    }
    fn field_names(&self) -> &'static [&'static str] {
        &[]
    }
}
impl WvrDescribable for DemoUnit {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}
impl_wvr_component!(DemoUnit);

#[test]
fn impl_wvr_component_concrete_enables_downcast() {
    let comp: Arc<dyn WvrComponent> = Arc::new(DemoUnit {
        name: "demo".into(),
    });
    assert!(wvr_component_downcast_ref::<DemoUnit>(&*comp).is_some());
    assert!(wvr_component_downcast_ref::<String>(&*comp).is_none());
    assert_eq!(comp.name(), "demo");
    let out = comp.execute(&WorkContext::default()).expect("execute");
    assert_eq!(out.message, "demo");
}

#[test]
fn impl_wvr_component_concrete_mut_downcast() {
    let mut comp: Arc<dyn WvrComponent> = Arc::new(DemoUnit { name: "d".into() });
    let down = wvr_component_downcast_mut::<DemoUnit>(&mut comp).expect("downcast");
    down.name = "renamed".into();
    assert_eq!(
        wvr_component_downcast_ref::<DemoUnit>(&*comp)
            .expect("ref")
            .name,
        "renamed"
    );
}

// A fieldless unit for the concrete `impl_wvr_fieldless!` arm.
struct Fieldless;
impl WvrWorkUnit for Fieldless {
    fn name(&self) -> &str {
        "fieldless"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _: &WorkContext) -> Result<WorkOutput, WorkError> {
        Ok(WorkOutput::ok("fieldless"))
    }
}
impl WvrDescribable for Fieldless {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}
impl_wvr_component!(Fieldless);
impl_wvr_fieldless!(Fieldless);

#[test]
fn impl_wvr_fieldless_rejects_all_fields() {
    let mut f = Fieldless;
    assert!(matches!(
        f.set_field("x", "y"),
        Err(FieldError::NotFound(_))
    ));
    assert!(matches!(f.get_field("x"), Err(FieldError::NotFound(_))));
    assert!(f.field_names().is_empty(), "fieldless struct names nothing");
}

// A generic wrapper for the generic `impl_wvr_component!` arm.
struct Wrap<U>(U);
impl<U: WvrComponent> WvrWorkUnit for Wrap<U> {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        self.0.depends()
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        self.0.provides()
    }
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        self.0.execute(ctx)
    }
}
impl<U: WvrComponent> WvrFieldAccess for Wrap<U> {
    fn set_field(&mut self, n: &str, v: &str) -> Result<(), FieldError> {
        self.0.set_field(n, v)
    }
    fn get_field(&self, n: &str) -> Result<String, FieldError> {
        self.0.get_field(n)
    }
    fn field_names(&self) -> &'static [&'static str] {
        self.0.field_names()
    }
}
impl<U: WvrComponent> WvrDescribable for Wrap<U> {
    fn describe(&self) -> serde_json::Value {
        self.0.describe()
    }
}
impl_wvr_component!(generic (U: WvrComponent + 'static) for Wrap<U>);

#[test]
fn impl_wvr_component_generic_expands_for_wrapper() {
    let inner: Arc<dyn WvrComponent> = Arc::new(DemoUnit {
        name: "inner".into(),
    });
    let comp: Arc<dyn WvrComponent> = Arc::new(Wrap(Arc::clone(&inner)));
    assert!(wvr_component_downcast_ref::<Wrap<Arc<dyn WvrComponent>>>(&*comp).is_some());
    assert_eq!(comp.name(), "inner");
}

struct Inner {
    val: String,
}
impl WvrFieldAccess for Inner {
    fn set_field(&mut self, n: &str, v: &str) -> Result<(), FieldError> {
        assert_eq!(n, "k");
        v.clone_into(&mut self.val);
        Ok(())
    }
    fn get_field(&self, n: &str) -> Result<String, FieldError> {
        assert_eq!(n, "k");
        Ok(self.val.clone())
    }
    fn field_names(&self) -> &'static [&'static str] {
        &["k"]
    }
}
impl WvrDescribable for Inner {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({"inner": true})
    }
}
struct Outer {
    config: Inner,
}
fluent_wvr::delegate_wvr_component_fields!(Outer, config);

#[test]
fn delegate_wvr_component_fields_forwards_verbatim() {
    let mut o = Outer {
        config: Inner { val: "a".into() },
    };
    o.set_field("k", "b").expect("forwards");
    assert_eq!(o.get_field("k").expect("forwards"), "b");
    assert_eq!(o.field_names(), &["k"]);
    assert_eq!(o.describe(), serde_json::json!({"inner": true}));
}
