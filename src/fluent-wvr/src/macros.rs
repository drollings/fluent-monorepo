/// Eliminates the 7-line `as_any`/`as_any_mut` boilerplate that every
/// `WvrComponent` implementor must write.
///
/// The `WvrComponent` trait (see above) requires `as_any` and `as_any_mut`
/// for runtime type identification after `Arc<dyn WvrComponent>` erasure.
/// Every implementor writes the same stanza; this macro restores the
/// "blanket-impl feel" of the original design.
///
/// # Usage
///
/// ```text
/// // #[derive(FieldAccess, Describable)]
/// // struct MyConfig { port: u16 }
/// // impl WvrWorkUnit for MyConfig { ... }
/// // impl_wvr_component!(MyConfig);
/// ```
///
/// Place `impl_wvr_component!(MyConfig);` after the `WvrFieldAccess`,
/// `WvrDescribable`, and `WvrWorkUnit` impls.
///
/// # Generic types
///
/// For generic types, use the generic form:
///
/// ```text
/// // impl_wvr_component!(generic (U: WvrComponent + 'static) for Instrumented<U>);
/// ```
#[macro_export]
macro_rules! impl_wvr_component {
    // Generic form: `generic (bounds) for Type<...>`
    (generic ( $($generics:tt)* ) for $type:ty) => {
        impl < $($generics)* > $crate::WvrComponent for $type {
            fn as_any(&self) -> &dyn ::std::any::Any {
                self
            }
            fn as_any_mut(&mut self) -> &mut dyn ::std::any::Any {
                self
            }
        }
    };
    // Concrete type (no generics)
    ($type:ty) => {
        impl $crate::WvrComponent for $type {
            fn as_any(&self) -> &dyn ::std::any::Any {
                self
            }
            fn as_any_mut(&mut self) -> &mut dyn ::std::any::Any {
                self
            }
        }
    };
}

/// Eliminates the `WvrFieldAccess` no-op trio for components that expose no
/// configurable fields: `set_field`/`get_field` → `FieldError::NotFound`,
/// `field_names` → `&[]`.
///
/// Mirrors `impl_wvr_component!`'s two arms (concrete + generic). The `NotFound`
/// message derives from `stringify!($type)`, so it stays
/// `"<TypeName> has no configurable fields"` for concrete types.
///
/// # Usage
///
/// ```text
/// // struct MyConfig { ... }   // no `#[derive(FieldAccess)]`
/// impl_wvr_fieldless!(MyConfig);
/// ```
///
/// Do **not** use this on types with real fields (`CommandUnit`, WASM
/// components) — those must derive or hand-implement `WvrFieldAccess`.
#[macro_export]
macro_rules! impl_wvr_fieldless {
    // Generic form: `generic (bounds) for Type<...>`
    (generic ( $($generics:tt)* ) for $type:ty) => {
        impl < $($generics)* > $crate::WvrFieldAccess for $type {
            fn set_field(&mut self, _name: &str, _value: &str) -> Result<(), $crate::FieldError> {
                Err($crate::FieldError::NotFound(format!(
                    "{} has no configurable fields",
                    stringify!($type)
                )))
            }
            fn get_field(&self, _name: &str) -> Result<String, $crate::FieldError> {
                Err($crate::FieldError::NotFound(format!(
                    "{} has no configurable fields",
                    stringify!($type)
                )))
            }
            fn field_names(&self) -> &'static [&'static str] {
                &[]
            }
        }
    };
    // Concrete type (no generics)
    ($type:ty) => {
        impl $crate::WvrFieldAccess for $type {
            fn set_field(&mut self, _name: &str, _value: &str) -> Result<(), $crate::FieldError> {
                Err($crate::FieldError::NotFound(format!(
                    "{} has no configurable fields",
                    stringify!($type)
                )))
            }
            fn get_field(&self, _name: &str) -> Result<String, $crate::FieldError> {
                Err($crate::FieldError::NotFound(format!(
                    "{} has no configurable fields",
                    stringify!($type)
                )))
            }
            fn field_names(&self) -> &'static [&'static str] {
                &[]
            }
        }
    };
}

/// Transparent field delegation for wrapper components: forwards
/// `set_field`/`get_field`/`field_names`/`describe` to one inner field.
/// `Instrumented<U>` stays hand-written (generic `U: WvrComponent` bound);
/// this macro covers concrete wrappers like `PineRuntime`.
#[macro_export]
macro_rules! delegate_wvr_component_fields {
    ($type:ty, $field:ident) => {
        impl $crate::WvrFieldAccess for $type {
            fn set_field(&mut self, name: &str, value: &str) -> Result<(), $crate::FieldError> {
                $crate::WvrFieldAccess::set_field(&mut self.$field, name, value)
            }
            fn get_field(&self, name: &str) -> Result<String, $crate::FieldError> {
                $crate::WvrFieldAccess::get_field(&self.$field, name)
            }
            fn field_names(&self) -> &'static [&'static str] {
                $crate::WvrFieldAccess::field_names(&self.$field)
            }
        }
        impl $crate::WvrDescribable for $type {
            fn describe(&self) -> serde_json::Value {
                $crate::WvrDescribable::describe(&self.$field)
            }
        }
    };
}
