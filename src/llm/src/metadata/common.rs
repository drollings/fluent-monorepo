//! Single codec homes for the stringly metadata views.
//!
//! One definition per boundary-string shape (`DurationMs`, `HeadersCsv`,
//! `JsonObject`) plus the shared parse/format functions the views in
//! [`super`] delegate to. Behavior is identical to the historical inline
//! helpers; the views keep their existing method names and only forward.

use std::collections::HashMap;
use std::fmt::Display;
use std::str::FromStr;
use std::time::Duration;

use super::MetadataError;

/// Default remote timeout in ms (mirrors [`crate::timeouts::RemoteDefault`]).
pub const DEFAULT_REMOTE_TIMEOUT_MS: u64 = crate::timeouts::RemoteDefault::MILLIS;
/// Default per-attempt timeout in ms (mirrors [`crate::timeouts::PerAttemptTimeout`]).
pub const DEFAULT_LLM_TIMEOUT_MS: u64 = crate::timeouts::PerAttemptTimeout::MILLIS;

/// Format a [`Duration`] as whole milliseconds (saturates, truncates sub-ms).
#[must_use]
pub fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Parse whole milliseconds for `field` from a boundary string.
pub fn parse_duration_ms(field: &'static str, raw: &str) -> Result<u64, MetadataError> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| MetadataError::Bad(field, format!("want whole milliseconds, got {raw:?}")))
}

/// Format headers as sorted `name=value,...` (empty map is `""`).
#[must_use]
pub fn headers_to_csv(headers: &HashMap<String, String, impl core::hash::BuildHasher>) -> String {
    let mut pairs: Vec<(&String, &String)> = headers.iter().collect();
    pairs.sort_by(|left, right| left.0.cmp(right.0));
    pairs
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Parse `name=value,...` for `field` (empty/blank is the empty map).
pub fn parse_headers_csv(
    field: &'static str,
    csv: &str,
) -> Result<HashMap<String, String>, MetadataError> {
    let mut map = HashMap::new();
    let trimmed = csv.trim();
    if trimmed.is_empty() {
        return Ok(map);
    }
    for part in trimmed.split(',') {
        let (name, value) = part
            .split_once('=')
            .ok_or_else(|| MetadataError::Bad(field, "want name=value,...".to_string()))?;
        if name.trim().is_empty() {
            return Err(MetadataError::Bad(field, "empty name".to_string()));
        }
        map.insert(name.trim().to_string(), value.trim().to_string());
    }
    Ok(map)
}

/// Reject blank values for `field`.
pub fn non_empty(field: &'static str, value: &str) -> Result<(), MetadataError> {
    if value.trim().is_empty() {
        return Err(MetadataError::Empty(field));
    }
    Ok(())
}

/// Parse `""`/`true`/`false` for `field` at the boundary.
pub fn parse_optional_bool(
    field: &'static str,
    value: &str,
) -> Result<Option<bool>, MetadataError> {
    match value.trim() {
        "" => Ok(None),
        "true" => Ok(Some(true)),
        "false" => Ok(Some(false)),
        other => Err(MetadataError::Bad(field, other.to_string())),
    }
}

/// Parse a JSON-object boundary string (`""` is `None`).
pub fn parse_extra_body_params_json(raw: &str) -> Result<Option<serde_json::Value>, MetadataError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value = serde_json::from_str(trimmed)
        .map_err(|_| MetadataError::Bad("extra_body_params_json", raw.to_string()))?;
    if value.is_object() {
        Ok(Some(value))
    } else {
        Err(MetadataError::Bad(
            "extra_body_params_json",
            "want a JSON object".to_string(),
        ))
    }
}

/// Whole-millisecond timeout at the boundary (view range rules stay on the
/// views; the codec itself accepts any `u64`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DurationMs(pub u64);

impl Display for DurationMs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for DurationMs {
    type Err = MetadataError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_duration_ms("duration_ms", s).map(Self)
    }
}

impl fluent_wvr::WvrValidate for DurationMs {
    type Err = MetadataError;

    fn validate(&self) -> Result<(), Self::Err> {
        // No codec-level range: zero vs non-zero is a per-view rule.
        Ok(())
    }
}

/// `name=value,...` headers at the boundary.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeadersCsv(pub HashMap<String, String>);

impl Display for HeadersCsv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&headers_to_csv(&self.0))
    }
}

impl FromStr for HeadersCsv {
    type Err = MetadataError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_headers_csv("extra_headers_csv", s).map(Self)
    }
}

impl fluent_wvr::WvrValidate for HeadersCsv {
    type Err = MetadataError;

    fn validate(&self) -> Result<(), Self::Err> {
        for name in self.0.keys() {
            non_empty("extra_headers_csv", name)?;
        }
        Ok(())
    }
}

/// Optional JSON-object boundary string (`""` is `None`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JsonObject(pub Option<serde_json::Value>);

impl Display for JsonObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(value) => f.write_str(&value.to_string()),
            None => Ok(()),
        }
    }
}

impl FromStr for JsonObject {
    type Err = MetadataError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_extra_body_params_json(s).map(Self)
    }
}

impl fluent_wvr::WvrValidate for JsonObject {
    type Err = MetadataError;

    fn validate(&self) -> Result<(), Self::Err> {
        match &self.0 {
            None => Ok(()),
            Some(value) if value.is_object() => Ok(()),
            Some(_) => Err(MetadataError::Bad(
                "extra_body_params_json",
                "want a JSON object".to_string(),
            )),
        }
    }
}

/// Uniform view contract: one schema drives every frontend, one conversion
/// pair reaches the rich option type. Implemented additively alongside the
/// existing inherent `from_*`/`to_*` methods (which keep their names and
/// behavior; the impls below delegate to them).
pub trait View:
    fluent_wvr::WvrValidate<Err = MetadataError>
    + fluent_wvr::WvrFieldAccess
    + fluent_wvr::WvrDescribable
{
    /// Rich option/config type this view edits.
    type Source: core::fmt::Debug;
    /// Lossy-spot docs live on the inherent `from_*` constructor.
    fn from_source(source: &Self::Source) -> Self;
    /// Validates first; `Err` names the rejecting field.
    fn to_source(&self) -> Result<Self::Source, MetadataError>;
}

/// Assert a view round-trips through its source: `to_source` succeeds, and
/// converting back and forth again is stable (compared via `Debug` so views
/// without `PartialEq` still pin the contract). The view type is explicit
/// so the [`View`] impl resolves without inference.
#[macro_export]
macro_rules! assert_view_roundtrip {
    ($view:expr, $view_ty:ty) => {{
        let __view: $view_ty = $view;
        let __src = <$view_ty as $crate::metadata::common::View>::to_source(&__view)
            .expect("view to_source must succeed");
        let __back = <$view_ty as $crate::metadata::common::View>::from_source(&__src);
        let __src2 = <$view_ty as $crate::metadata::common::View>::to_source(&__back)
            .expect("view round-trip to_source must succeed");
        assert_eq!(
            format!("{__src:?}"),
            format!("{__src2:?}"),
            "view round-trip must be stable"
        );
    }};
}
