//! Uniform metadata views: one schema for GUI/CLI/REPL/MCP.
//!
//! Each view is stringly plus numbers/bools only so the same
//! `FieldAccess`/`Describable` surface drives every frontend. Real
//! option types keep their rich shapes; views convert losslessly.

use std::collections::HashMap;
use std::time::Duration;

/// Metadata validation failures (task-value, never confidence).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum MetadataError {
    #[error("empty {0}")]
    Empty(&'static str),
    #[error("bad {0}: {1}")]
    Bad(&'static str, String),
    #[error("out of range {0}: {1}")]
    OutOfRange(&'static str, String),
}

fn non_empty(field: &'static str, value: &str) -> Result<(), MetadataError> {
    if value.trim().is_empty() {
        return Err(MetadataError::Empty(field));
    }
    Ok(())
}

fn parse_headers_csv(csv: &str) -> Result<HashMap<String, String>, MetadataError> {
    let mut map = HashMap::new();
    let trimmed = csv.trim();
    if trimmed.is_empty() {
        return Ok(map);
    }
    for part in trimmed.split(',') {
        let (name, value) = part.split_once('=').ok_or_else(|| {
            MetadataError::Bad("extra_headers_csv", "want name=value,...".to_string())
        })?;
        if name.trim().is_empty() {
            return Err(MetadataError::Bad(
                "extra_headers_csv",
                "empty name".to_string(),
            ));
        }
        map.insert(name.trim().to_string(), value.trim().to_string());
    }
    Ok(map)
}

/// Stringly view of `RemoteTextOptions`.
#[derive(Debug, Clone, fluent_wvr::FieldAccess, fluent_wvr::Describable, bon::Builder)]
#[builder(start_fn = new)]
pub struct RemoteTextOptionsView {
    #[field(desc = "API key (empty = unset)")]
    pub api_key: String,
    #[field(desc = "Endpoint override (empty = default)")]
    pub endpoint: String,
    #[field(desc = "Timeout ms", min = 1)]
    pub timeout_ms: u64,
    #[field(desc = "Extra headers as name=value,... (empty = none)")]
    pub extra_headers_csv: String,
}

impl RemoteTextOptionsView {
    pub fn validate(&self) -> Result<(), MetadataError> {
        if self.timeout_ms == 0 {
            return Err(MetadataError::OutOfRange("timeout_ms", "0".into()));
        }
        if !self.endpoint.trim().is_empty() && !self.endpoint.contains("://") {
            return Err(MetadataError::Bad("endpoint", self.endpoint.clone()));
        }
        parse_headers_csv(&self.extra_headers_csv).map(|_| ())
    }

    pub fn to_options(&self) -> Result<crate::remote::RemoteTextOptions, MetadataError> {
        self.validate()?;
        Ok(crate::remote::RemoteTextOptions {
            api_key: (!self.api_key.is_empty()).then(|| self.api_key.clone()),
            endpoint: (!self.endpoint.trim().is_empty()).then(|| self.endpoint.clone()),
            extra_headers: parse_headers_csv(&self.extra_headers_csv)?,
            timeout: Some(Duration::from_millis(self.timeout_ms)),
        })
    }
}

/// Stringly view of `GgufModelOptions`.
#[derive(Debug, Clone, fluent_wvr::FieldAccess, fluent_wvr::Describable, bon::Builder)]
#[builder(start_fn = new)]
pub struct GgufModelOptionsView {
    #[field(desc = "Model cache dir (empty = default)")]
    pub model_cache_dir: String,
    #[field(desc = "Device (auto|cpu|metal|vulkan|cuda)")]
    pub device: String,
}

impl GgufModelOptionsView {
    pub fn validate(&self) -> Result<(), MetadataError> {
        crate::gguf::Device::parse(&self.device)
            .map(|_| ())
            .ok_or_else(|| MetadataError::Bad("device", self.device.clone()))
    }
}

/// Stringly view of `OnnxRoleConfig` timeout/idle subset.
#[derive(Debug, Clone, fluent_wvr::FieldAccess, fluent_wvr::Describable, bon::Builder)]
#[builder(start_fn = new)]
pub struct OnnxRoleConfigView {
    #[field(desc = "Pinned (exempt from eviction)")]
    pub pinned: bool,
    #[field(desc = "Never auto-sleep")]
    pub no_sleep: bool,
    #[field(desc = "Idle seconds override (empty = inherit)")]
    pub sleep_idle_seconds: String,
    #[field(desc = "Total timeout ms (0 = inherit)")]
    pub total_timeout_ms: u64,
    #[field(desc = "Idle timeout ms (0 = inherit)")]
    pub idle_timeout_ms: u64,
}

impl OnnxRoleConfigView {
    pub fn validate(&self) -> Result<(), MetadataError> {
        let trimmed = self.sleep_idle_seconds.trim();
        if !trimmed.is_empty() {
            trimmed.parse::<i32>().map_err(|_| {
                MetadataError::Bad("sleep_idle_seconds", self.sleep_idle_seconds.clone())
            })?;
        }
        Ok(())
    }
}

/// Stringly view of `DecomposerConfig`.
#[derive(Debug, Clone, fluent_wvr::FieldAccess, fluent_wvr::Describable, bon::Builder)]
#[builder(start_fn = new)]
pub struct DecomposerConfigView {
    #[field(desc = "Chat completions base URL")]
    pub api_url: String,
    #[field(desc = "Planner model")]
    pub model: String,
    #[field(desc = "Max subtasks", min = 1, max = 100)]
    pub max_subtasks: u64,
    #[field(desc = "Max depth", min = 0, max = 10)]
    pub max_depth: u64,
}

impl DecomposerConfigView {
    pub fn validate(&self) -> Result<(), MetadataError> {
        if !self.api_url.contains("://") {
            return Err(MetadataError::Bad("api_url", self.api_url.clone()));
        }
        non_empty("model", &self.model)?;
        if self.max_subtasks == 0 || self.max_subtasks > 100 {
            return Err(MetadataError::OutOfRange(
                "max_subtasks",
                self.max_subtasks.to_string(),
            ));
        }
        if self.max_depth > 10 {
            return Err(MetadataError::OutOfRange(
                "max_depth",
                self.max_depth.to_string(),
            ));
        }
        Ok(())
    }
}

/// Stringly view of `CreateModelOptions`.
#[derive(Debug, Clone, fluent_wvr::FieldAccess, fluent_wvr::Describable, bon::Builder)]
#[builder(start_fn = new)]
pub struct CreateModelOptionsView {
    #[field(desc = "API key (empty = unset)")]
    pub api_key: String,
    #[field(desc = "Endpoint override (empty = default)")]
    pub endpoint: String,
    #[field(desc = "Model cache dir (empty = default)")]
    pub model_cache_dir: String,
    #[field(desc = "Device (empty = cpu)")]
    pub device: String,
    #[field(desc = "Timeout ms (0 = default)")]
    pub timeout_ms: u64,
    #[field(desc = "Extra headers as name=value,...")]
    pub extra_headers_csv: String,
}

impl CreateModelOptionsView {
    pub fn validate(&self) -> Result<(), MetadataError> {
        if !self.device.trim().is_empty() {
            crate::gguf::Device::parse(&self.device)
                .map(|_| ())
                .ok_or_else(|| MetadataError::Bad("device", self.device.clone()))?;
        }
        parse_headers_csv(&self.extra_headers_csv).map(|_| ())
    }
}

/// Read-only catalog row view (mutable copy; source stays pinned).
#[derive(Debug, Clone, fluent_wvr::FieldAccess, fluent_wvr::Describable, bon::Builder)]
#[builder(start_fn = new)]
pub struct CatalogEntryView {
    #[field(desc = "Catalog reference")]
    pub reference: String,
    #[field(desc = "Backend (llamacpp|model2vec|transformers-js|remote)")]
    pub backend: String,
    #[field(desc = "Provider")]
    pub provider: String,
    #[field(desc = "Model id")]
    pub model: String,
    #[field(desc = "Dimension", min = 1)]
    pub dimension: u64,
    #[field(desc = "Metric")]
    pub metric: String,
    #[field(desc = "Max batch size", min = 1)]
    pub max_batch_size: u64,
}

impl CatalogEntryView {
    pub fn validate(&self) -> Result<(), MetadataError> {
        non_empty("reference", &self.reference)?;
        match self.backend.as_str() {
            "llamacpp" | "model2vec" | "transformers-js" | "remote" => {}
            _ => return Err(MetadataError::Bad("backend", self.backend.clone())),
        }
        non_empty("provider", &self.provider)?;
        non_empty("model", &self.model)?;
        if self.dimension == 0 {
            return Err(MetadataError::OutOfRange("dimension", "0".into()));
        }
        non_empty("metric", &self.metric)?;
        if self.max_batch_size == 0 {
            return Err(MetadataError::OutOfRange("max_batch_size", "0".into()));
        }
        Ok(())
    }

    pub fn from_entry(entry: &crate::catalog::CatalogEntry) -> Self {
        Self {
            reference: entry.reference.to_string(),
            backend: match entry.backend {
                crate::catalog::EmbeddingBackend::LlamaCpp => "llamacpp".to_string(),
                crate::catalog::EmbeddingBackend::Model2Vec => "model2vec".to_string(),
                crate::catalog::EmbeddingBackend::TransformersJs => "transformers-js".to_string(),
                crate::catalog::EmbeddingBackend::Remote => "remote".to_string(),
            },
            provider: entry.provider.to_string(),
            model: entry.model.to_string(),
            dimension: u64::from(entry.dimension),
            metric: entry.metric.to_string(),
            max_batch_size: entry.max_batch_size as u64,
        }
    }
}

impl fluent_wvr::Validate for RemoteTextOptionsView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        RemoteTextOptionsView::validate(self)
    }
}

impl fluent_wvr::Validate for DecomposerConfigView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        DecomposerConfigView::validate(self)
    }
}

impl fluent_wvr::Validate for GgufModelOptionsView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        GgufModelOptionsView::validate(self)
    }
}

impl fluent_wvr::Validate for OnnxRoleConfigView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        OnnxRoleConfigView::validate(self)
    }
}

impl fluent_wvr::Validate for CreateModelOptionsView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        CreateModelOptionsView::validate(self)
    }
}

impl fluent_wvr::Validate for CatalogEntryView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        CatalogEntryView::validate(self)
    }
}

/// Stringly view of `LlmConfig` (chat-completions client config).
#[derive(Debug, Clone, fluent_wvr::FieldAccess, fluent_wvr::Describable, bon::Builder)]
#[builder(start_fn = new)]
pub struct LlmConfigView {
    #[field(desc = "Chat completions base URL")]
    pub api_url: String,
    #[field(desc = "Model id")]
    pub model: String,
    #[field(desc = "Think override (empty = none, true/false)")]
    pub think: String,
    #[field(desc = "Per-attempt timeout ms (0 = default 2s)")]
    pub timeout_ms: u64,
    #[field(desc = "Debug logging")]
    pub debug: bool,
    #[field(desc = "Print prompts and responses")]
    pub show_prompts: bool,
    #[field(desc = "Extra body params JSON object (empty = none)")]
    pub extra_body_params_json: String,
}

fn parse_optional_bool(field: &'static str, value: &str) -> Result<Option<bool>, MetadataError> {
    match value.trim() {
        "" => Ok(None),
        "true" => Ok(Some(true)),
        "false" => Ok(Some(false)),
        other => Err(MetadataError::Bad(field, other.to_string())),
    }
}

fn parse_extra_body_params_json(raw: &str) -> Result<Option<serde_json::Value>, MetadataError> {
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

impl LlmConfigView {
    pub fn validate(&self) -> Result<(), MetadataError> {
        if !self.api_url.contains("://") {
            return Err(MetadataError::Bad("api_url", self.api_url.clone()));
        }
        non_empty("model", &self.model)?;
        parse_optional_bool("think", &self.think).map(|_| ())?;
        parse_extra_body_params_json(&self.extra_body_params_json).map(|_| ())?;
        Ok(())
    }

    pub fn to_config(&self) -> Result<crate::protocol::LlmConfig, MetadataError> {
        self.validate()?;
        Ok(crate::protocol::LlmConfig {
            api_url: self.api_url.clone(),
            model: self.model.clone(),
            think: parse_optional_bool("think", &self.think)?,
            timeout: if self.timeout_ms == 0 {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(self.timeout_ms)
            },
            extra_body_params: parse_extra_body_params_json(&self.extra_body_params_json)?,
            debug: self.debug,
            show_prompts: self.show_prompts,
        })
    }
}

impl fluent_wvr::Validate for LlmConfigView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        LlmConfigView::validate(self)
    }
}

/// Stringly view of the caller-set ONNX fleet subset.
///
/// Covers only the UI-set knobs (role, task, quantization, residency policy,
/// pinned, sleep override) — not all 17 `OnnxConfig` fields. Model paths,
/// thread counts, sequence lengths, and IO contracts stay in config files.
#[derive(Debug, Clone, fluent_wvr::FieldAccess, fluent_wvr::Describable, bon::Builder)]
#[builder(start_fn = new)]
pub struct OnnxConfigView {
    #[field(desc = "Fleet role (encoder|pii|router|policy|colbert|llm)")]
    pub role: String,
    #[field(
        desc = "Task (fill_mask|zero_shot_routing|zero_shot_token_matching|token_classification|late_interaction|masked_diffusion|causal_lm)"
    )]
    pub task: String,
    #[field(desc = "Quantization (fp32|fp16|fp8|q8|q4)")]
    pub quantization: String,
    #[field(desc = "Residency policy (always|unloadable)")]
    pub policy: String,
    #[field(desc = "Pinned (exempt from eviction)")]
    pub pinned: bool,
    #[field(desc = "Never auto-sleep")]
    pub no_sleep: bool,
}

fn parse_onnx_role(value: &str) -> Result<(), MetadataError> {
    match value.trim() {
        "encoder" | "pii" | "router" | "policy" | "colbert" | "llm" => Ok(()),
        _ => Err(MetadataError::Bad("role", value.to_string())),
    }
}

fn parse_onnx_task(value: &str) -> Result<(), MetadataError> {
    match value.trim() {
        "fill_mask"
        | "zero_shot_routing"
        | "zero_shot_token_matching"
        | "token_classification"
        | "late_interaction"
        | "masked_diffusion"
        | "causal_lm" => Ok(()),
        _ => Err(MetadataError::Bad("task", value.to_string())),
    }
}

fn parse_onnx_quantization(value: &str) -> Result<(), MetadataError> {
    match value.trim() {
        "fp32" | "fp16" | "fp8" | "q8" | "q4" => Ok(()),
        _ => Err(MetadataError::Bad("quantization", value.to_string())),
    }
}

fn parse_onnx_policy(value: &str) -> Result<(), MetadataError> {
    match value.trim() {
        "always" | "unloadable" => Ok(()),
        _ => Err(MetadataError::Bad("policy", value.to_string())),
    }
}

impl OnnxConfigView {
    pub fn validate(&self) -> Result<(), MetadataError> {
        parse_onnx_role(&self.role)?;
        parse_onnx_task(&self.task)?;
        parse_onnx_quantization(&self.quantization)?;
        parse_onnx_policy(&self.policy)?;
        Ok(())
    }
}

impl fluent_wvr::Validate for OnnxConfigView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        OnnxConfigView::validate(self)
    }
}

#[cfg(test)]
#[path = "../tests/metadata_parity.rs"]
mod tests;
