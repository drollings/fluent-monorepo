//! Uniform metadata views: one schema for GUI/CLI/REPL/MCP.
//!
//! Each view is stringly plus numbers/bools only so the same
//! `WvrFieldAccess`/`WvrDescribable` surface drives every frontend. Real
//! option types keep their rich shapes; views convert losslessly.
//!
//! Boundary-string codecs live in [`common`] (single source of truth);
//! the helpers below delegate there so behavior stays identical.

pub mod common;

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
    common::non_empty(field, value)
}

/// Validate a boundary URL with the same strict rule the transport
/// enforces ([`crate::url::validate_https_or_local_http`]: `https`
/// anywhere, `http` only on a local host, SSRF ranges refused), mapped
/// into [`MetadataError::Bad`]. Settings-time validation can no longer
/// accept what the send boundary refuses; empty is rejected by the strict
/// rule itself, so required-vs-optional stays at the call site (optional
/// fields skip the call on blank, mapping blank to "unset").
fn validate_url(field: &'static str, raw: &str) -> Result<(), MetadataError> {
    crate::url::validate_https_or_local_http(raw.trim())
        .map_err(|error| MetadataError::Bad(field, error.to_string()))
}

fn parse_headers_csv(csv: &str) -> Result<HashMap<String, String>, MetadataError> {
    common::parse_headers_csv("extra_headers_csv", csv)
}

/// Default remote timeout in ms (mirrors [`crate::timeouts::RemoteDefault`]).
const DEFAULT_REMOTE_TIMEOUT_MS: u64 = common::DEFAULT_REMOTE_TIMEOUT_MS;
/// Default per-attempt timeout in ms (mirrors [`crate::timeouts::PerAttemptTimeout`]).
const DEFAULT_LLM_TIMEOUT_MS: u64 = common::DEFAULT_LLM_TIMEOUT_MS;

fn duration_ms(duration: Duration) -> u64 {
    common::duration_ms(duration)
}

fn headers_to_csv(headers: &HashMap<String, String>) -> String {
    common::headers_to_csv(headers)
}

#[cfg(feature = "local-inference")]
fn device_name(device: crate::gguf::Device) -> String {
    // Single spelling home is `Device::as_str`; this adapter only owns the
    // `String` boundary shape.
    device.as_str().to_string()
}

/// Device spelling without the local feature: the vocabulary home is
/// `gguf::Device::parse`, replicated here so the remote-options view
/// validates without opting into weight loading.
#[cfg(not(feature = "local-inference"))]
fn parse_device_spelling(value: &str) -> bool {
    matches!(
        value.trim().to_lowercase().as_str(),
        "auto" | "cpu" | "metal" | "vulkan" | "cuda"
    )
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
    /// Lossy spots: `timeout: None` (use default) maps to `60000`; empty
    /// strings map to `None`; sub-millisecond precision is truncated.
    pub fn from_options(options: &crate::remote::RemoteTextOptions) -> Self {
        Self {
            api_key: options.api_key.clone().unwrap_or_default(),
            endpoint: options.endpoint.clone().unwrap_or_default(),
            timeout_ms: options
                .timeout
                .map_or(DEFAULT_REMOTE_TIMEOUT_MS, duration_ms),
            extra_headers_csv: headers_to_csv(&options.extra_headers),
        }
    }

    pub fn validate(&self) -> Result<(), MetadataError> {
        if self.timeout_ms == 0 {
            return Err(MetadataError::OutOfRange("timeout_ms", "0".into()));
        }
        if !self.endpoint.trim().is_empty() {
            validate_url("endpoint", &self.endpoint)?;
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

/// Stringly view of `GgufModelOptions`. Local weights only: built
/// with the `local-inference` feature.
#[cfg(feature = "local-inference")]
#[derive(Debug, Clone, fluent_wvr::FieldAccess, fluent_wvr::Describable, bon::Builder)]
#[builder(start_fn = new)]
pub struct GgufModelOptionsView {
    #[field(desc = "Model cache dir (empty = default)")]
    pub model_cache_dir: String,
    #[field(desc = "Device (auto|cpu|metal|vulkan|cuda)")]
    pub device: String,
}

#[cfg(feature = "local-inference")]
impl GgufModelOptionsView {
    /// Lossy spot: `model_cache_dir: None` maps to `""`.
    pub fn from_options(options: &crate::gguf::GgufModelOptions) -> Self {
        Self {
            model_cache_dir: options
                .model_cache_dir
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            device: device_name(options.device),
        }
    }

    pub fn validate(&self) -> Result<(), MetadataError> {
        crate::gguf::Device::parse(&self.device)
            .map(|_| ())
            .ok_or_else(|| MetadataError::Bad("device", self.device.clone()))
    }

    /// Round-trips through [`Self::validate`]; empty dir maps to `None`.
    pub fn to_options(&self) -> Result<crate::gguf::GgufModelOptions, MetadataError> {
        self.validate()?;
        let device = crate::gguf::Device::parse(&self.device)
            .ok_or_else(|| MetadataError::Bad("device", self.device.clone()))?;
        let trimmed = self.model_cache_dir.trim();
        Ok(crate::gguf::GgufModelOptions {
            model_cache_dir: (!trimmed.is_empty()).then(|| std::path::PathBuf::from(trimmed)),
            device,
        })
    }
}

/// Stringly view of `OnnxRoleConfig` timeout/idle subset. Local
/// fleet only: built with the `local-inference` feature.
#[cfg(feature = "local-inference")]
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

#[cfg(feature = "local-inference")]
impl OnnxRoleConfigView {
    /// Lossy spots: `sleep_idle_seconds: None` maps to `""`; `params`,
    /// `instances`, and the flattened model block are not covered.
    pub fn from_config(config: &crate::onnx_config::OnnxRoleConfig) -> Self {
        Self {
            pinned: config.pinned,
            no_sleep: config.no_sleep,
            sleep_idle_seconds: config
                .sleep_idle_seconds
                .map(|value| value.to_string())
                .unwrap_or_default(),
            total_timeout_ms: duration_ms(config.total_timeout),
            idle_timeout_ms: duration_ms(config.idle_timeout),
        }
    }

    pub fn validate(&self) -> Result<(), MetadataError> {
        let trimmed = self.sleep_idle_seconds.trim();
        if !trimmed.is_empty() {
            trimmed.parse::<i32>().map_err(|_| {
                MetadataError::Bad("sleep_idle_seconds", self.sleep_idle_seconds.clone())
            })?;
        }
        Ok(())
    }

    /// Round-trips the covered subset through [`Self::validate`]; `0`
    /// timeouts mean inherit, `params`/`instances`/model use defaults.
    ///
    /// Fabricates the uncovered block (defaults) by design — kept for
    /// backward compatibility. Prefer [`Self::try_to_config_partial`],
    /// which patches a caller-held base so no field is fabricated.
    ///
    /// Deprecated: new code must use [`Self::try_to_config_partial`].
    #[deprecated(
        note = "fabricates uncovered fields; use `try_to_config_partial` on a caller-held base"
    )]
    pub fn to_config(&self) -> Result<crate::onnx_config::OnnxRoleConfig, MetadataError> {
        self.validate()?;
        let trimmed = self.sleep_idle_seconds.trim();
        let sleep_idle_seconds = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.parse::<i32>().map_err(|_| {
                MetadataError::Bad("sleep_idle_seconds", self.sleep_idle_seconds.clone())
            })?)
        };
        Ok(crate::onnx_config::OnnxRoleConfig {
            pinned: self.pinned,
            no_sleep: self.no_sleep,
            sleep_idle_seconds,
            total_timeout: Duration::from_millis(self.total_timeout_ms),
            idle_timeout: Duration::from_millis(self.idle_timeout_ms),
            params: None,
            instances: None,
            model: crate::onnx_config::OnnxConfig {
                model_path: std::path::PathBuf::new(),
                tokenizer_path: None,
                task: crate::onnx_config::OnnxTask::FillMask,
                execution_provider: "cpu".to_string(),
                intra_threads: 1,
                optimization_level: "all".to_string(),
                quantization: crate::onnx_config::Quant::Q8,
                resident: true,
                label_source: None,
                policy_labels: None,
                max_seq_len: 1024,
                dims: None,
                annotation_heads: None,
                max_gen_tokens: 512,
                resident_bytes: None,
                llm_io: None,
                max_ctx: None,
            },
        })
    }

    /// Patch the covered subset onto a caller-held base: `pinned`,
    /// `no_sleep`, `sleep_idle_seconds`, and the two timeouts come from
    /// the view; `params`/`instances`/model stay exactly as `base` holds
    /// them, so uncovered fields are never fabricated and never reset.
    /// `0` timeouts mean inherit (copied from `base`).
    pub fn try_to_config_partial(
        &self,
        base: &crate::onnx_config::OnnxRoleConfig,
    ) -> Result<crate::onnx_config::OnnxRoleConfig, MetadataError> {
        self.validate()?;
        let trimmed = self.sleep_idle_seconds.trim();
        let sleep_idle_seconds = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.parse::<i32>().map_err(|_| {
                MetadataError::Bad("sleep_idle_seconds", self.sleep_idle_seconds.clone())
            })?)
        };
        let mut merged = base.clone();
        merged.pinned = self.pinned;
        merged.no_sleep = self.no_sleep;
        merged.sleep_idle_seconds = sleep_idle_seconds;
        if self.total_timeout_ms != 0 {
            merged.total_timeout = Duration::from_millis(self.total_timeout_ms);
        }
        if self.idle_timeout_ms != 0 {
            merged.idle_timeout = Duration::from_millis(self.idle_timeout_ms);
        }
        Ok(merged)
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
    /// Lossy spot: only `api_url`/`model` survive from `llm`; think, timeout,
    /// extra body, and debug flags reset to defaults in [`Self::to_config`].
    pub fn from_config(config: &crate::decomposer::DecomposerConfig) -> Self {
        Self {
            api_url: config.llm.api_url.clone(),
            model: config.llm.model.clone(),
            max_subtasks: config.max_subtasks as u64,
            max_depth: u64::from(config.max_depth),
        }
    }

    pub fn validate(&self) -> Result<(), MetadataError> {
        validate_url("api_url", &self.api_url)?;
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

    /// Round-trips through [`Self::validate`]; non-view `llm` knobs reset to
    /// defaults (think `None`, 2s timeout, no extra body, no debug flags).
    pub fn to_config(&self) -> Result<crate::decomposer::DecomposerConfig, MetadataError> {
        self.validate()?;
        let max_subtasks = usize::try_from(self.max_subtasks).map_err(|_| {
            MetadataError::OutOfRange("max_subtasks", self.max_subtasks.to_string())
        })?;
        let max_depth = u8::try_from(self.max_depth)
            .map_err(|_| MetadataError::OutOfRange("max_depth", self.max_depth.to_string()))?;
        Ok(crate::decomposer::DecomposerConfig {
            llm: crate::protocol::LlmConfig {
                api_url: self.api_url.clone(),
                model: self.model.clone(),
                think: None,
                timeout: Duration::from_millis(DEFAULT_LLM_TIMEOUT_MS),
                extra_body_params: None,
                debug: false,
                show_prompts: false,
            },
            max_subtasks,
            max_depth,
        })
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
    /// Lossy spots: every empty string maps to `None`; `timeout_ms: 0` maps
    /// to `None` (use default); device keeps its spelling (parse is
    /// case-insensitive, so `"CPU"` comes back as `"cpu"` only after a
    /// `to_options` + `from_options` pass through `Device`).
    pub fn from_options(options: &crate::factory::CreateModelOptions) -> Self {
        Self {
            api_key: options.api_key.clone().unwrap_or_default(),
            endpoint: options.endpoint.clone().unwrap_or_default(),
            model_cache_dir: options
                .model_cache_dir
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            device: options.device.clone().unwrap_or_default(),
            timeout_ms: options.timeout.map_or(0, duration_ms),
            extra_headers_csv: headers_to_csv(&options.extra_headers),
        }
    }

    pub fn validate(&self) -> Result<(), MetadataError> {
        if !self.device.trim().is_empty() {
            #[cfg(feature = "local-inference")]
            crate::gguf::Device::parse(&self.device)
                .map(|_| ())
                .ok_or_else(|| MetadataError::Bad("device", self.device.clone()))?;
            #[cfg(not(feature = "local-inference"))]
            if !parse_device_spelling(&self.device) {
                return Err(MetadataError::Bad("device", self.device.clone()));
            }
        }
        parse_headers_csv(&self.extra_headers_csv).map(|_| ())
    }

    /// Round-trips through [`Self::validate`]; empty strings become `None`
    /// and `timeout_ms: 0` means the backend default.
    pub fn to_options(&self) -> Result<crate::factory::CreateModelOptions, MetadataError> {
        self.validate()?;
        let device = self.device.trim();
        let cache_dir = self.model_cache_dir.trim();
        let endpoint = self.endpoint.trim();
        Ok(crate::factory::CreateModelOptions {
            api_key: (!self.api_key.is_empty()).then(|| self.api_key.clone()),
            endpoint: (!endpoint.is_empty()).then(|| endpoint.to_string()),
            model_cache_dir: (!cache_dir.is_empty()).then(|| std::path::PathBuf::from(cache_dir)),
            device: (!device.is_empty()).then(|| device.to_string()),
            timeout: (self.timeout_ms != 0).then(|| Duration::from_millis(self.timeout_ms)),
            extra_headers: parse_headers_csv(&self.extra_headers_csv)?,
        })
    }
}

/// Read-only catalog row view (mutable copy; source stays pinned).
///
/// Deliberately *not* a [`common::View`]: the source pins registry data
/// (`&'static str` fields, artifact slices) that no view can reconstruct,
/// so there is no honest `to_source`. GUIs render it via `describe()` only.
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

impl fluent_wvr::WvrValidate for RemoteTextOptionsView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        RemoteTextOptionsView::validate(self)
    }
}

impl fluent_wvr::WvrValidate for DecomposerConfigView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        DecomposerConfigView::validate(self)
    }
}

#[cfg(feature = "local-inference")]
impl fluent_wvr::WvrValidate for GgufModelOptionsView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        GgufModelOptionsView::validate(self)
    }
}

#[cfg(feature = "local-inference")]
impl fluent_wvr::WvrValidate for OnnxRoleConfigView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        OnnxRoleConfigView::validate(self)
    }
}

impl fluent_wvr::WvrValidate for CreateModelOptionsView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        CreateModelOptionsView::validate(self)
    }
}

impl fluent_wvr::WvrValidate for CatalogEntryView {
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
    common::parse_optional_bool(field, value)
}

fn parse_extra_body_params_json(raw: &str) -> Result<Option<serde_json::Value>, MetadataError> {
    common::parse_extra_body_params_json(raw)
}

impl LlmConfigView {
    /// Lossy spots: `timeout` of exactly `0` cannot occur on the config
    /// side (`Duration` is non-negative, `0` maps back to the 2s default);
    /// `extra_body_params` re-serializes to canonical compact JSON.
    pub fn from_config(config: &crate::protocol::LlmConfig) -> Self {
        Self {
            api_url: config.api_url.clone(),
            model: config.model.clone(),
            think: config
                .think
                .map(|value| value.to_string())
                .unwrap_or_default(),
            timeout_ms: duration_ms(config.timeout),
            debug: config.debug,
            show_prompts: config.show_prompts,
            extra_body_params_json: config
                .extra_body_params
                .as_ref()
                .map(serde_json::Value::to_string)
                .unwrap_or_default(),
        }
    }

    pub fn validate(&self) -> Result<(), MetadataError> {
        validate_url("api_url", &self.api_url)?;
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
                Duration::from_millis(DEFAULT_LLM_TIMEOUT_MS)
            } else {
                Duration::from_millis(self.timeout_ms)
            },
            extra_body_params: parse_extra_body_params_json(&self.extra_body_params_json)?,
            debug: self.debug,
            show_prompts: self.show_prompts,
        })
    }
}

impl fluent_wvr::WvrValidate for LlmConfigView {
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
///
/// Deliberately *not* a [`common::View`]: the covered subset cannot
/// reconstruct its source (same fabrication problem as the deprecated
/// [`OnnxRoleConfigView::to_config`]), so there is no honest `to_source`.
/// GUIs render it via `describe()` and write back knob-by-knob.
/// Local fleet only: built with the `local-inference` feature.
#[cfg(feature = "local-inference")]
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

#[cfg(feature = "local-inference")]
fn parse_onnx_role(value: &str) -> Result<(), MetadataError> {
    match value.trim() {
        "encoder" | "pii" | "router" | "policy" | "colbert" | "llm" => Ok(()),
        _ => Err(MetadataError::Bad("role", value.to_string())),
    }
}

#[cfg(feature = "local-inference")]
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

#[cfg(feature = "local-inference")]
fn parse_onnx_quantization(value: &str) -> Result<(), MetadataError> {
    match value.trim() {
        "fp32" | "fp16" | "fp8" | "q8" | "q4" => Ok(()),
        _ => Err(MetadataError::Bad("quantization", value.to_string())),
    }
}

#[cfg(feature = "local-inference")]
fn parse_onnx_policy(value: &str) -> Result<(), MetadataError> {
    match value.trim() {
        "always" | "unloadable" => Ok(()),
        _ => Err(MetadataError::Bad("policy", value.to_string())),
    }
}

#[cfg(feature = "local-inference")]
impl OnnxConfigView {
    pub fn validate(&self) -> Result<(), MetadataError> {
        parse_onnx_role(&self.role)?;
        parse_onnx_task(&self.task)?;
        parse_onnx_quantization(&self.quantization)?;
        parse_onnx_policy(&self.policy)?;
        Ok(())
    }
}

#[cfg(feature = "local-inference")]
impl fluent_wvr::WvrValidate for OnnxConfigView {
    type Err = MetadataError;
    fn validate(&self) -> Result<(), Self::Err> {
        OnnxConfigView::validate(self)
    }
}

/// Uniform view contract over the existing inherent constructors (additive:
/// `from_options`/`to_options` keep their names; this only spells the
/// shared [`common::View`] surface on top of them).
impl common::View for RemoteTextOptionsView {
    type Source = crate::remote::RemoteTextOptions;

    fn from_source(source: &Self::Source) -> Self {
        Self::from_options(source)
    }

    fn to_source(&self) -> Result<Self::Source, MetadataError> {
        self.to_options()
    }
}

/// Uniform view contract over the existing inherent constructors (additive:
/// `from_*`/`to_*` keep their names and behavior; this only spells the
/// shared [`common::View`] surface on top of them).
#[cfg(feature = "local-inference")]
impl common::View for GgufModelOptionsView {
    type Source = crate::gguf::GgufModelOptions;

    fn from_source(source: &Self::Source) -> Self {
        Self::from_options(source)
    }

    fn to_source(&self) -> Result<Self::Source, MetadataError> {
        self.to_options()
    }
}

/// Uniform view contract over the existing inherent constructors (additive:
/// `from_config`/`try_to_config_partial` are the honest paths — see the
/// `to_config` deprecation; this only spells the shared [`common::View`]
/// surface on top of them).
//
// `to_source` necessarily covers the view subset: callers needing
// full-fidelity writes use `try_to_config_partial` directly.
#[allow(deprecated)]
#[cfg(feature = "local-inference")]
impl common::View for OnnxRoleConfigView {
    type Source = crate::onnx_config::OnnxRoleConfig;

    fn from_source(source: &Self::Source) -> Self {
        Self::from_config(source)
    }

    fn to_source(&self) -> Result<Self::Source, MetadataError> {
        self.to_config()
    }
}

/// Uniform view contract over the existing inherent constructors (additive:
/// `from_*`/`to_*` keep their names and behavior; this only spells the
/// shared [`common::View`] surface on top of them).
impl common::View for DecomposerConfigView {
    type Source = crate::decomposer::DecomposerConfig;

    fn from_source(source: &Self::Source) -> Self {
        Self::from_config(source)
    }

    fn to_source(&self) -> Result<Self::Source, MetadataError> {
        self.to_config()
    }
}

/// Uniform view contract over the existing inherent constructors (additive:
/// `from_*`/`to_*` keep their names and behavior; this only spells the
/// shared [`common::View`] surface on top of them).
impl common::View for CreateModelOptionsView {
    type Source = crate::factory::CreateModelOptions;

    fn from_source(source: &Self::Source) -> Self {
        Self::from_options(source)
    }

    fn to_source(&self) -> Result<Self::Source, MetadataError> {
        self.to_options()
    }
}

/// Uniform view contract over the existing inherent constructors (additive:
/// `from_config`/`to_config` keep their names; this only spells the shared
/// [`common::View`] surface on top of them).
impl common::View for LlmConfigView {
    type Source = crate::protocol::LlmConfig;

    fn from_source(source: &Self::Source) -> Self {
        Self::from_config(source)
    }

    fn to_source(&self) -> Result<Self::Source, MetadataError> {
        self.to_config()
    }
}

#[cfg(all(test, feature = "local-inference"))]
#[path = "../tests/metadata_parity.rs"]
mod tests;
