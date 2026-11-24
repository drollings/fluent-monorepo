use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("IO error: {0}")]
    Io(#[from] common_core::error::IoError),
    #[error("JSON parse error: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("config not found")]
    NotFound,
}

/// Path standards (single home — no other module hard-codes these;
/// callers compose the resolvers below and the config file overrides
/// every default when found).
///
/// Lookup order for the config file itself: the workspace-level file
/// first, then the per-user file under the OS-idiomatic config dir
/// (`~/.config` on Linux), then built-in defaults.
/// Default derived layout (all workspace-relative): the SQLite index
/// at `.guidance-context/guidance.db` with the sidecar mirror,
/// manifests, journal, and state beside it under `.guidance-context/`.
pub const WORKSPACE_CONFIG_FILENAME: &str = ".guidance-context.json";
/// Directory holding the per-user config under the OS config dir.
pub const USER_CONFIG_DIR_NAME: &str = "guidance-context";
/// Per-user config filename inside [`USER_CONFIG_DIR_NAME`].
pub const USER_CONFIG_FILENAME: &str = "guidance-context.json";
/// Default guidance metadata directory (workspace-relative).
pub const DEFAULT_GUIDANCE_DIR: &str = ".guidance-context";
/// Default SQLite index path (workspace-relative).
pub const DEFAULT_DB_PATH: &str = ".guidance-context/guidance.db";
/// Default journal directory (workspace-relative).
pub const DEFAULT_JOURNAL_DIR: &str = ".guidance-context/journal";
/// Default state directory (workspace-relative).
pub const DEFAULT_STATE_DIR: &str = ".guidance-context/state";
/// Default calibration registry path (workspace-relative).
pub const DEFAULT_CALIBRATION_PATH: &str = ".guidance-context/state/calibration.json";

/// Join one configured path onto the workspace: absolute paths win,
/// relative paths resolve under the workspace, and a missing value
/// falls back to the workspace-level default. Shared by the config
/// resolvers below and by CLI flag resolution (explicit flags stay
/// verbatim; only absent values fall through to config and default).
#[must_use]
pub fn resolve_configured_or_default(
    configured: Option<&PathBuf>,
    workspace: &Path,
    default_rel: &str,
) -> PathBuf {
    match configured {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => workspace.join(path),
        None => workspace.join(default_rel),
    }
}

/// Resolve the guidance metadata directory: the configured
/// `guidance_dir` (absolute or workspace-relative) wins; the default
/// is [`DEFAULT_GUIDANCE_DIR`].
#[must_use]
pub fn resolve_guidance_dir(config: &ProjectConfig, workspace: &Path) -> PathBuf {
    let path = &config.guidance_dir;
    if path.is_absolute() {
        path.clone()
    } else {
        workspace.join(path)
    }
}

/// Resolve the SQLite index path: the configured `db_path` (absolute
/// or workspace-relative) wins; the default is [`DEFAULT_DB_PATH`].
#[must_use]
pub fn resolve_db_path(config: &ProjectConfig, workspace: &Path) -> PathBuf {
    resolve_configured_or_default(config.db_path.as_ref(), workspace, DEFAULT_DB_PATH)
}

/// Resolve one calibration registry path: a configured path
/// (absolute or workspace-relative) wins; the default is
/// [`DEFAULT_CALIBRATION_PATH`].
#[must_use]
pub fn resolve_calibration_path(registry: Option<&PathBuf>, workspace: &Path) -> PathBuf {
    resolve_configured_or_default(registry, workspace, DEFAULT_CALIBRATION_PATH)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provider {
    pub base_url: String,
    pub chat_endpoint: String,
    /// Kill switch for every model served through this provider.
    /// Absent means disabled (fail-closed, same as model roles).
    #[serde(default = "default_role_enabled")]
    pub enabled: bool,
    #[serde(
        default = "default_role_timeout",
        rename = "timeout_ms",
        with = "common_core::duration_ms"
    )]
    pub timeout: std::time::Duration,
    /// Default generation budget for chat calls through this provider.
    /// `None` leaves the caller's budget untouched.
    #[serde(default)]
    pub max_tokens: Option<u64>,
    /// Wire protocol this provider speaks. Generative synthesis
    /// requires [`ModelTransport::Chat`].
    #[serde(default)]
    pub transport: ModelTransport,
}

/// The top-level `"embed": {"dims", "cache_limit"}` object the default
/// config writes. (The flat `embedding_dims` / `embedding_cache_limit`
/// fields below are the legacy alternative shape; the object wins.)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EmbedConfig {
    #[serde(default)]
    pub dims: Option<usize>,
    #[serde(default)]
    pub cache_limit: Option<usize>,
}

/// Which wire protocol a role speaks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelTransport {
    /// OpenAI-compatible chat completions; text generation.
    #[default]
    Chat,
    /// Native `/v1/systemone`; bounded choice/score/noul judgment.
    SystemOne,
}

/// Embedding cost policy: explicit opt-in, never a relevance gate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbedPolicy {
    /// No embedding on normal sync (default).
    #[default]
    Off,
    /// Embed changed units only.
    Changed,
    /// Embed all units.
    All,
}

/// One independently-addressable model role: its own endpoint, model,
/// timeout, transport, and kill switch. A disabled role resolves to no
/// endpoint, which is the fail-closed signal: callers fall through to the
/// deterministic path, never to a silent answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRole {
    #[serde(default = "default_role_base_url")]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(
        default = "default_role_timeout",
        rename = "timeout_ms",
        with = "common_core::duration_ms"
    )]
    pub timeout: std::time::Duration,
    #[serde(default = "default_role_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub transport: ModelTransport,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub thinking: Option<bool>,
}

fn default_role_base_url() -> String {
    String::new()
}

pub(crate) fn default_role_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(30)
}

/// Default lane budgets for model calls (single home: `model_lanes`).
pub use crate::model_lanes::default_lane_config;

fn default_role_enabled() -> bool {
    false
}

/// Decision-role defaults: fail-closed, never a baked-in endpoint or
/// model. Real values arrive from the workspace
/// `.guidance-context.json` (`models.decision` plus providers).
#[must_use]
pub fn default_decision_role() -> ModelRole {
    ModelRole {
        base_url: default_role_base_url(),
        model: String::new(),
        timeout: default_role_timeout(),
        enabled: false,
        transport: ModelTransport::SystemOne,
        max_tokens: None,
        thinking: None,
    }
}

/// Resolved generative endpoint: the model chosen by the `models`
/// record plus the capacity carried by its provider. `Some` means
/// enabled and fully configured; `None` is the fail-closed signal —
/// callers fall through to the deterministic path.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedGenerative {
    /// Provider base URL, as stored (consumers derive the versioned
    /// chat URL through the shared `fluent_llm::url` single home).
    pub base_url: String,
    /// Model name from the `models` record.
    pub model: String,
    /// Per-call timeout from the serving provider.
    pub timeout: std::time::Duration,
    /// Generation budget from the serving provider, when set.
    pub max_tokens: Option<u64>,
}

/// Resolve the generative endpoint from providers plus the `models`
/// record (`models.default`, the code model). Single home: every
/// synthesis, summary, and draft call site composes this instead of
/// reading role-shaped config.
///
/// Precedence: a non-blank `models.default` decides — its provider
/// must exist, be enabled, speak [`ModelTransport::Chat`], and carry
/// a non-blank base URL and model name, else this is `None` (explicit
/// but unusable is fail-closed, never a silent fallback). Only when
/// the record is blank does the deprecated legacy `generative` object
/// apply (warned once per process).
#[must_use]
pub fn generative_endpoint(config: &ProjectConfig) -> Option<ResolvedGenerative> {
    let reference = code_model_ref(config);
    if !reference.trim().is_empty() {
        let parsed = fluent_types::model_ref::ModelRef::parse(&reference);
        let provider = config.providers.get(parsed.provider.as_str())?;
        if !provider.enabled
            || provider.transport != ModelTransport::Chat
            || provider.base_url.trim().is_empty()
            || parsed.model.trim().is_empty()
        {
            return None;
        }
        return Some(ResolvedGenerative {
            base_url: provider.base_url.clone(),
            model: parsed.model,
            timeout: provider.timeout,
            max_tokens: provider.max_tokens,
        });
    }
    match config.legacy_generative.as_ref() {
        Some(role)
            if role.enabled
                && !role.base_url.trim().is_empty()
                && !role.model.trim().is_empty() =>
        {
            tracing::warn!(
                "deprecated `generative` object honored (models record is blank); move capacity to providers[] and select the model via models.default"
            );
            Some(ResolvedGenerative {
                base_url: role.base_url.clone(),
                model: role.model.clone(),
                timeout: role.timeout,
                max_tokens: role.max_tokens,
            })
        }
        _ => None,
    }
}

impl ModelRole {
    /// Resolve to an (endpoint, model) pair, or `None` when disabled
    /// or unconfigured. Blank base or blank model never resolves:
    /// callers fall through to the deterministic path.
    #[must_use]
    pub fn endpoint(&self) -> Option<(&str, &str)> {
        if !self.enabled || self.base_url.trim().is_empty() || self.model.trim().is_empty() {
            return None;
        }
        Some((self.base_url.as_str(), self.model.as_str()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, bon::Builder)]
pub struct ProjectConfig {
    #[serde(default = "default_guidance_dir")]
    #[builder(default = default_guidance_dir())]
    pub guidance_dir: PathBuf,

    #[serde(default)]
    pub json_base: Option<PathBuf>,

    #[serde(default)]
    pub skills_dir: Option<PathBuf>,

    #[serde(default)]
    pub inbox_dir: Option<PathBuf>,

    #[serde(default)]
    pub db_path: Option<PathBuf>,

    #[serde(default)]
    pub embedding_provider: Option<String>,

    #[serde(default)]
    pub embedding_model: Option<String>,

    #[serde(default)]
    pub embedding_dims: Option<usize>,

    /// External capability corpus directory (`corpus.json` manifest;
    /// consumed by `sync`, never generated). Absent means orientation
    /// answers use project cards alone.
    #[serde(default)]
    pub capabilities_dir: Option<PathBuf>,

    #[serde(default)]
    #[builder(default)]
    pub src_dirs: Vec<PathBuf>,

    #[serde(default)]
    #[builder(default)]
    pub providers: HashMap<String, Provider>,

    #[serde(default)]
    pub model_default: Option<String>,

    #[serde(default)]
    pub model_fast: Option<String>,

    #[serde(default)]
    pub model_thinking: Option<String>,

    #[serde(default)]
    #[builder(default)]
    pub test_commands: HashMap<String, Vec<String>>,

    #[serde(default)]
    #[builder(default)]
    pub lint_commands: HashMap<String, Vec<String>>,

    #[serde(default)]
    #[builder(default)]
    pub fmt_commands: HashMap<String, Vec<String>>,

    #[serde(default)]
    pub embedding_cache_limit: Option<usize>,

    /// Top-level `"embed"` object (`dims`, `cache_limit`). Preferred over
    /// the flat legacy `embedding_*` fields when both are present.
    #[serde(default)]
    pub embed: Option<EmbedConfig>,

    /// Deserializes the `"models"` map from the JSON config.
    /// Keys are role names ("default", "fast", "thinking", "batch", "embed"),
    /// values are model references like `"llama:code"`.
    #[serde(default)]
    #[builder(default)]
    pub models: HashMap<String, String>,

    /// Decision-model role: semantic judgment only, independently
    /// addressable from provider-selected generative models
    /// (see [`generative_endpoint`]).
    #[serde(default = "default_decision_role")]
    #[builder(default = default_decision_role())]
    pub decision: ModelRole,

    /// Legacy generative role object (deprecated): honored only when the
    /// `models` record resolves nothing. New configs express generative
    /// capacity on the serving provider (`providers[].enabled`,
    /// `timeout_ms`, `max_tokens`, `transport`) and select the model via
    /// `models.default`; see [`generative_endpoint`]. Never serialized
    /// back: round-tripping a config drops this object.
    #[serde(default, rename = "generative", skip_serializing)]
    pub legacy_generative: Option<ModelRole>,

    /// Per-decision-point thresholds keyed by point name ("intent",
    /// "sufficiency", "excerpt", "staleness"). Absent entries fail
    /// closed to shadow-only.
    #[serde(default)]
    #[builder(default)]
    pub decision_thresholds: HashMap<String, fluent_llm::decision::ThresholdSet>,

    /// Calibration registry location. `None` (or a missing file) means
    /// the seed-empty registry: every point authorizes shadow-only.
    #[serde(default)]
    pub calibration_registry: Option<PathBuf>,

    /// Model-call priority lanes: interactive queries first, background
    /// maintenance defers. Defaults preserve direct-call behavior.
    #[serde(default = "crate::model_lanes::default_lane_config")]
    #[builder(default = crate::model_lanes::default_lane_config())]
    pub lanes: crate::model_lanes::LaneConfig,

    /// Versioned maintenance policy: scope, mechanical classes,
    /// human-owned documents, attempt limits, approvals. The version is
    /// a staleness input — changing it re-derives affected work.
    #[serde(default)]
    #[builder(default)]
    pub policy: crate::policy::MaintenancePolicy,

    /// Documentation tree for explain's doc paragraphs,
    /// workspace-relative (`doc` by default).
    #[serde(default = "default_docs_dir")]
    #[builder(default = default_docs_dir())]
    pub docs_dir: PathBuf,

    /// Include repo-root `README.md` and `AGENTS.md` in explain's doc
    /// scope alongside `docs_dir`. Opt out with `"root_docs": false`.
    #[serde(default = "default_root_docs")]
    #[builder(default = default_root_docs())]
    pub root_docs: bool,

    /// Decision-model fingerprint authorizing filtering (M7). Absent
    /// means shadow-only: labels render, nothing filters.
    #[serde(default)]
    pub decision_fingerprint: Option<String>,

    /// Embedding cost policy (default off; `--embed` or config enables).
    /// Enabling is measured on a paraphrase corpus, never a relevance gate.
    #[serde(default)]
    #[builder(default)]
    pub embed_policy: EmbedPolicy,

    /// Max source chars per L3 model-draft request. Larger files skip
    /// the rung with a recorded reason instead of filling the model
    /// window. `None` falls back to the built-in default (sized for a
    /// 131072-context code model).
    #[serde(default)]
    pub model_draft_max_chars: Option<usize>,
}

fn default_guidance_dir() -> PathBuf {
    PathBuf::from(DEFAULT_GUIDANCE_DIR)
}

fn default_docs_dir() -> PathBuf {
    PathBuf::from("doc")
}

fn default_root_docs() -> bool {
    true
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            guidance_dir: default_guidance_dir(),
            json_base: None,
            skills_dir: None,
            inbox_dir: None,
            db_path: None,
            embedding_provider: None,
            embedding_model: None,
            embedding_dims: None,
            capabilities_dir: None,
            src_dirs: vec![],
            providers: HashMap::new(),
            model_default: None,
            model_fast: None,
            model_thinking: None,
            test_commands: HashMap::new(),
            lint_commands: HashMap::new(),
            fmt_commands: HashMap::new(),
            embedding_cache_limit: None,
            embed: None,
            models: HashMap::new(),
            decision: default_decision_role(),
            legacy_generative: None,
            decision_thresholds: HashMap::new(),
            calibration_registry: None,
            lanes: crate::model_lanes::LaneConfig::default(),
            policy: crate::policy::MaintenancePolicy::default(),
            docs_dir: default_docs_dir(),
            root_docs: default_root_docs(),
            decision_fingerprint: None,
            embed_policy: EmbedPolicy::Off,
            model_draft_max_chars: None,
        }
    }
}

/// Strip provider prefix from model reference.
/// e.g. "ollama:llama3" -> "llama3", "model" -> "model"
/// Delegates to the canonical `fluent_types::model_ref::model_name`.
pub fn model_name(model_ref: &str) -> &str {
    fluent_types::model_ref::model_name(model_ref)
}

/// Resolve a model reference for a given role.
///
/// Checks the `"models"` map first (e.g. `models["fast"]` → `"llama:code"`),
/// then falls back to the flat config fields (`model_fast`, `model_default`).
/// Returns an empty string when unconfigured: callers treat blank as
/// fail-closed, never a baked-in model name.
pub fn resolve_model_ref(config: &ProjectConfig, role: &str) -> String {
    // 1. Check the nested "models" map from the JSON config.
    if let Some(val) = config.models.get(role) {
        return val.clone();
    }
    // 2. Fall back to flat fields for backwards compatibility.
    match role {
        "fast" => config
            .model_fast
            .clone()
            .or_else(|| config.model_default.clone())
            .unwrap_or_default(),
        _ => config.model_default.clone().unwrap_or_default(),
    }
}

/// Configured decision-model reference (`models.decision`): the only
/// model a judgment backend may use. Blank when unconfigured.
#[must_use]
pub fn decision_model_ref(config: &ProjectConfig) -> String {
    resolve_model_ref(config, "decision")
}

/// Configured fast-model reference (`models.fast`): simple generated
/// text only. Blank when unconfigured.
#[must_use]
pub fn fast_model_ref(config: &ProjectConfig) -> String {
    resolve_model_ref(config, "fast")
}

/// Configured code-model reference (`models.default`): any complex
/// query or synthesis. Blank when unconfigured.
#[must_use]
pub fn code_model_ref(config: &ProjectConfig) -> String {
    resolve_model_ref(config, "default")
}

/// Resolve a model reference into (api_url, model_name, is_thinking).
///
/// A model is considered a "thinking" model when:
/// 1. Its reference matches `config.model_thinking` (flat field), OR
/// 2. Its reference matches the model in `models.thinking`, OR
/// 3. It IS the model referenced by `models.thinking` (same provider:model).
pub fn resolve_model_url(config: &ProjectConfig, model_ref: &str) -> (String, String, bool) {
    // Determine the thinking model reference from both sources.
    let thinking_ref = config
        .model_thinking
        .as_deref()
        .or_else(|| config.models.get("thinking").map(String::as_str));

    let is_thinking = thinking_ref.is_some_and(|tr| tr == model_ref);

    let parsed = fluent_types::model_ref::ModelRef::parse(model_ref);

    let url = config
        .providers
        .get(parsed.provider.as_str())
        .map(|p| {
            format!(
                "{}/{}",
                p.base_url.trim_end_matches('/'),
                p.chat_endpoint.trim_start_matches('/')
            )
        })
        .unwrap_or_default();

    (url, parsed.model, is_thinking)
}

/// Find config file: workspace-level first, per-user second.
/// 1. {workspace}/.guidance-context.json
/// 2. {os-config-dir}/guidance-context/guidance-context.json
///    (`~/.config` on Linux; `dirs::config_dir` elsewhere)
/// 3. None (precedence delegates to
///    `common_core::config::find_hierarchical`).
pub fn find_config_file(workspace: &Path) -> Option<PathBuf> {
    find_config_file_with(workspace, user_config_file())
}

/// [`find_config_file`] with an injectable per-user candidate, so
/// tests stay hermetic (no ambient home directory reads).
pub fn find_config_file_with(workspace: &Path, user_config: Option<PathBuf>) -> Option<PathBuf> {
    let mut candidates = vec![workspace.join(WORKSPACE_CONFIG_FILENAME)];
    if let Some(user_config) = user_config {
        candidates.push(user_config);
    }
    common_core::config::find_hierarchical(&candidates)
}

/// Per-user config path under the OS-idiomatic config dir
/// (`dirs::config_dir`: `~/.config` on Linux). `None` when the
/// platform reports no config dir.
#[must_use]
pub fn user_config_file() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join(USER_CONFIG_DIR_NAME).join(USER_CONFIG_FILENAME))
}

/// Load config with 3-level fallback: project -> user -> default.
pub fn load_config(workspace: &Path) -> Result<ProjectConfig, ConfigError> {
    let config_path = find_config_file(workspace);
    match config_path {
        Some(path) => {
            let mut config: ProjectConfig = common_core::config::load_json(&path)?;
            if let Ok(raw) = std::fs::read_to_string(&path) {
                apply_legacy_roles(&mut config, &raw);
            }
            Ok(config)
        }
        None => Ok(ProjectConfig::default()),
    }
}

/// Resolve the one calibration registry path. A configured path is
/// workspace-relative; the default is the state dir all writers use.
#[must_use]
pub fn calibration_path(config: &ProjectConfig, workspace: &Path) -> PathBuf {
    resolve_calibration_path(config.calibration_registry.as_ref(), workspace)
}

/// Legacy `models` map -> decision role. An explicit `decision` object
/// wins; the map is only a migration input. The generative side needs
/// no mapping: [`generative_endpoint`] reads the `models` record plus
/// providers directly, falling back to the deprecated `generative`
/// object (parsed by serde) only when the record is blank.
fn apply_legacy_roles(config: &mut ProjectConfig, raw: &str) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return;
    };
    if value.get("decision").is_none() {
        if let Some(reference) = config.models.get("decision").cloned() {
            apply_model_ref(&mut config.decision, &reference, &config.providers);
            config.decision.transport = ModelTransport::SystemOne;
            tracing::warn!(
                "legacy `models.decision` resolved into the decision role; move to an explicit `decision` object"
            );
        }
    }
    if value.get("generative").is_some() {
        tracing::warn!(
            "deprecated `generative` object present; move capacity to providers[] and select the model via models.default"
        );
    }
}

fn apply_model_ref(role: &mut ModelRole, reference: &str, providers: &HashMap<String, Provider>) {
    let (provider, model) = reference
        .split_once(':')
        .map_or(("", reference), |(provider, model)| (provider, model));
    role.model = model.to_string();
    if let Some(provider) = providers.get(provider) {
        role.base_url = provider.base_url.trim_end_matches('/').to_string();
    }
}

/// Resolve a model reference to its provider URL and model name.
/// Delegates to the canonical `fluent_types::model_ref::parse_model_ref`.
pub fn parse_model_ref(model_ref: &str) -> Option<(&str, &str)> {
    fluent_types::model_ref::parse_model_ref(model_ref)
}

/// Transport-aware chat URL for one role: `None` when disabled or the
/// base is blank, else the versioned chat-completions URL derived from
/// the role base via the shared `fluent_llm::url` single home.
#[must_use]
pub fn chat_url_for_role(role: &ModelRole) -> Option<String> {
    if !role.enabled || role.base_url.trim().is_empty() {
        return None;
    }
    Some(fluent_llm::url::chat_completions_url(&role.base_url))
}

/// Transport-aware decision URL for one role: `None` when disabled,
/// blank-based, or not a systemone role, else the native endpoint via
/// the shared `fluent_llm::url` single home.
#[must_use]
pub fn systemone_url_for_role(role: &ModelRole) -> Option<String> {
    if !role.enabled
        || role.transport != ModelTransport::SystemOne
        || role.base_url.trim().is_empty()
    {
        return None;
    }
    Some(fluent_llm::url::systemone_url(&role.base_url))
}

/// Provider base URL for an embedding scheme: the single home for
/// provider-table base lookups so embed resolution never reads
/// `chat_endpoint`. Returns the configured `base_url`, if any.
#[must_use]
pub fn embed_base_url_for_scheme(config: &ProjectConfig, scheme: &str) -> Option<String> {
    config.providers.get(scheme).map(|p| p.base_url.clone())
}

#[cfg(test)]
#[path = "../tests/model_roles.rs"]
mod model_roles_tests;

#[cfg(test)]
#[path = "../tests/embed_policy.rs"]
mod embed_policy_tests;

#[cfg(test)]
#[path = "../tests/config_extra.rs"]
mod config_extra_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use fluent_wvr_testutil::tempdir;

    #[test]
    fn test_model_name_strips_provider() {
        assert_eq!(model_name("ollama:llama3"), "llama3");
        assert_eq!(model_name("testprovider:test-model"), "test-model");
        assert_eq!(model_name("plain_model"), "plain_model");
        assert_eq!(model_name("a:b:c"), "b:c");
    }

    #[test]
    fn test_parse_model_ref() {
        let (provider, model) = parse_model_ref("ollama:llama3").unwrap();
        assert_eq!(provider, "ollama");
        assert_eq!(model, "llama3");
        assert!(parse_model_ref("plain").is_none());
    }

    // M8.1 characterization: model-ref behavior pinned verbatim before the
    // `fluent_types::model_ref` extraction. Forecast drift note: the
    // roadmap's `normalize_model_ref`, markdown model mentions, and
    // knowledge provenance parsers do not exist — this trio
    // (`model_name`, `parse_model_ref`, `resolve_model_url`) is the
    // actual duplication surface.

    #[test]
    fn m8_model_name_edge_matrix() {
        assert_eq!(model_name(""), "");
        assert_eq!(model_name(":"), "");
        assert_eq!(model_name(":x"), "x");
        assert_eq!(model_name("x:"), "");
        assert_eq!(model_name("a:b:c"), "b:c");
        assert_eq!(model_name("ollama:llama3"), "llama3");
    }

    #[test]
    fn m8_parse_model_ref_edge_matrix() {
        assert_eq!(parse_model_ref("a:b:c"), Some(("a", "b:c")));
        assert_eq!(parse_model_ref(":"), Some(("", "")));
        assert_eq!(parse_model_ref(""), None);
        assert_eq!(parse_model_ref("plain"), None);
    }

    #[test]
    fn m8_resolve_model_url_edge_matrix() {
        let config = ProjectConfig::builder().build();
        // No provider segment: default provider, empty URL, model untouched.
        assert_eq!(
            resolve_model_url(&config, "m"),
            (String::new(), "m".to_string(), false)
        );
        // Unknown provider: empty URL, model is the post-colon half.
        assert_eq!(
            resolve_model_url(&config, "nope:m"),
            (String::new(), "m".to_string(), false)
        );
        // Endpoint slashes collapse to exactly one.
        let mut providers = std::collections::HashMap::new();
        providers.insert(
            "p".into(),
            Provider {
                base_url: "http://h/".into(),
                chat_endpoint: "/api/chat".into(),
                enabled: true,
                timeout: default_role_timeout(),
                max_tokens: None,
                transport: ModelTransport::Chat,
            },
        );
        let config = ProjectConfig::builder().providers(providers).build();
        let (url, model, thinking) = resolve_model_url(&config, "p:m");
        assert_eq!(url, "http://h/api/chat");
        assert_eq!(model, "m");
        assert!(!thinking);
        // Thinking via the models map (third clause).
        let mut models = std::collections::HashMap::new();
        models.insert("thinking".to_string(), "p:deep".to_string());
        let config = ProjectConfig::builder().models(models).build();
        let (_, _, thinking) = resolve_model_url(&config, "p:deep");
        assert!(thinking);
        let (_, _, thinking) = resolve_model_url(&config, "p:other");
        assert!(!thinking);
    }

    #[test]
    fn test_resolve_model_url_no_providers() {
        let config = ProjectConfig::builder().build();
        let (url, model, is_thinking) = resolve_model_url(&config, "default");
        assert_eq!(model, "default");
        assert!(!is_thinking);
        assert!(url.is_empty(), "expected empty");
    }

    #[test]
    fn test_resolve_model_url_with_provider() {
        let mut providers = std::collections::HashMap::new();
        providers.insert(
            "ollama".into(),
            Provider {
                base_url: "http://localhost:11434".into(),
                chat_endpoint: "api/chat".into(),
                enabled: true,
                timeout: default_role_timeout(),
                max_tokens: None,
                transport: ModelTransport::Chat,
            },
        );
        let config = ProjectConfig::builder().providers(providers).build();
        let (url, model, is_thinking) = resolve_model_url(&config, "ollama:llama3");
        assert_eq!(model, "llama3");
        assert_eq!(url, "http://localhost:11434/api/chat");
        assert!(!is_thinking);
    }

    #[test]
    fn test_resolve_model_url_is_thinking() {
        let config = ProjectConfig::builder()
            .model_thinking("deepseek:r1".into())
            .build();
        let (_, model, is_thinking) = resolve_model_url(&config, "deepseek:r1");
        assert_eq!(model, "r1");
        assert!(is_thinking);
    }

    #[test]
    fn test_find_config_file_project() {
        let dir = tempdir();
        let config_path = dir.path().join(".guidance-context.json");
        std::fs::write(&config_path, r#"{"guidance_dir": ".guidance-context"}"#).expect("write");

        let found = find_config_file(dir.path());
        assert!(found.is_some(), "should find project config");
    }

    #[test]
    fn test_find_config_file_not_found() {
        // Hermetic: the injectable lookup with no user candidate sees
        // only the workspace, regardless of ambient home-directory state.
        let dir = tempdir();
        let found = find_config_file_with(dir.path(), None);
        assert!(found.is_none(), "should not find config");
    }

    #[test]
    fn user_config_candidate_lives_under_os_config_dir() {
        // The per-user file rides `dirs::config_dir`
        // (`~/.config` on Linux) under `guidance-context/`.
        let path = user_config_file().expect("os config dir exists");
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("guidance-context.json")
        );
        assert_eq!(
            path.parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str()),
            Some("guidance-context")
        );
    }

    #[test]
    fn user_config_found_when_project_absent() {
        // Hermetic precedence probe: project beats user beats absent.
        let workspace = tempdir();
        let user_dir = tempdir();
        std::fs::create_dir_all(user_dir.path().join("guidance-context")).expect("mkdir");
        let user_path = user_dir
            .path()
            .join("guidance-context")
            .join("guidance-context.json");
        std::fs::write(&user_path, r#"{"guidance_dir": "user"}"#).expect("write");
        assert_eq!(
            find_config_file_with(workspace.path(), Some(user_path.clone())).as_deref(),
            Some(user_path.as_path())
        );
        let project_path = workspace.path().join(".guidance-context.json");
        std::fs::write(&project_path, r#"{"guidance_dir": "project"}"#).expect("write");
        assert_eq!(
            find_config_file_with(workspace.path(), Some(user_path)).as_deref(),
            Some(project_path.as_path())
        );
    }

    // M9.1 characterization: hierarchy precedence pinned before the
    // `common_core::config::find_hierarchical` extraction. The ambient user
    // level cannot be controlled hermetically for the ambient lookup, so
    // hermetic precedence (project beats user beats absent) is pinned
    // in `user_config_found_when_project_absent` with an injected
    // user candidate; this test pins the real ambient behavior.
    #[test]
    fn m9_project_config_wins_and_returns_exact_path() {
        let dir = tempdir();
        let config_path = dir.path().join(".guidance-context.json");
        std::fs::write(&config_path, r#"{"guidance_dir": ".guidance-context"}"#).expect("write");
        // A present project file always wins, regardless of ambient state.
        assert_eq!(
            find_config_file(dir.path()).as_deref(),
            Some(config_path.as_path())
        );
    }

    #[test]
    fn m9_load_config_is_strict_on_invalid_json() {
        // `load_config` uses strict `load_json` (NOT load-or-default): an
        // existing-but-broken project file errors instead of defaulting.
        let dir = tempdir();
        std::fs::write(
            dir.path().join(".guidance-context.json"),
            r#"{"embedding_model": "#,
        )
        .expect("write");
        assert!(load_config(dir.path()).is_err());
    }

    #[test]
    fn resolve_guidance_dir_prefers_config_over_default() {
        let dir = tempdir();
        let config = ProjectConfig::builder().build();
        // Default when unconfigured.
        assert_eq!(
            resolve_guidance_dir(&config, dir.path()),
            dir.path().join(".guidance-context")
        );
        // Absolute config values win verbatim.
        let absolute = ProjectConfig::builder()
            .guidance_dir(PathBuf::from("/abs/meta"))
            .build();
        assert_eq!(
            resolve_guidance_dir(&absolute, dir.path()),
            PathBuf::from("/abs/meta")
        );
    }

    #[test]
    fn resolve_db_path_prefers_config_over_default() {
        let dir = tempdir();
        let config = ProjectConfig::builder().build();
        assert_eq!(
            resolve_db_path(&config, dir.path()),
            dir.path().join(".guidance-context/guidance.db")
        );
        let mut configured = ProjectConfig::builder().build();
        configured.db_path = Some(PathBuf::from("custom/index.db"));
        assert_eq!(
            resolve_db_path(&configured, dir.path()),
            dir.path().join("custom/index.db")
        );
    }

    #[test]
    fn calibration_default_lives_under_metadata_dir() {
        let dir = tempdir();
        let config = ProjectConfig::builder().build();
        assert_eq!(
            resolve_calibration_path(None, dir.path()),
            dir.path().join(".guidance-context/state/calibration.json")
        );
        assert_eq!(
            calibration_path(&config, dir.path()),
            dir.path().join(".guidance-context/state/calibration.json")
        );
    }

    #[test]
    fn test_load_config_defaults() {
        let dir = tempdir();
        let config = load_config(dir.path()).expect("should return default");
        assert_eq!(config.guidance_dir, PathBuf::from(".guidance-context"));
        assert_eq!(
            resolve_db_path(&config, dir.path()),
            dir.path().join(".guidance-context/guidance.db")
        );
        assert_eq!(
            calibration_path(&config, dir.path()),
            dir.path().join(".guidance-context/state/calibration.json")
        );
    }

    #[test]
    fn test_default_config_specifies_no_models() {
        // Fail-closed by construction: built-in defaults carry no
        // endpoints, so a workspace with no config file resolves every
        // model role to unavailable without dialing anything to find out.
        let config = ProjectConfig::default();
        assert!(generative_endpoint(&config).is_none());
        assert!(!config.decision.enabled);
        assert!(config.decision.base_url.is_empty());
        assert!(config.models.is_empty());
        assert!(config.providers.is_empty());
    }

    #[test]
    fn config_paths_override_defaults_when_found() {
        // A config file's paths win: absolute stays absolute,
        // relative resolves under the workspace.
        let dir = tempdir();
        std::fs::write(
            dir.path().join(".guidance-context.json"),
            r#"{"guidance_dir": "custom/meta", "db_path": "custom/db.sqlite", "calibration_registry": "custom/calib.json"}"#,
        )
        .expect("write");
        let config = load_config(dir.path()).expect("should load");
        assert_eq!(
            resolve_guidance_dir(&config, dir.path()),
            dir.path().join("custom/meta")
        );
        assert_eq!(
            resolve_db_path(&config, dir.path()),
            dir.path().join("custom/db.sqlite")
        );
        assert_eq!(
            resolve_calibration_path(config.calibration_registry.as_ref(), dir.path()),
            dir.path().join("custom/calib.json")
        );
        assert_eq!(
            calibration_path(&config, dir.path()),
            dir.path().join("custom/calib.json")
        );
    }

    #[test]
    fn test_load_config_from_file() {
        let dir = tempdir();
        let config_path = dir.path().join(".guidance-context.json");
        std::fs::write(
            &config_path,
            r#"{"embedding_model": "ollama:llama3", "embedding_dims": 4096}"#,
        )
        .expect("write");

        let config = load_config(dir.path()).expect("should load");
        assert_eq!(config.embedding_model.as_deref(), Some("ollama:llama3"));
        assert_eq!(config.embedding_dims, Some(4096));
    }

    #[test]
    fn test_embed_object_parses_dims_and_cache() {
        // The default config writes `"embed": {"dims", "cache_limit"}` —
        // it must round-trip instead of being silently ignored.
        let dir = tempdir();
        let config_path = dir.path().join(".guidance-context.json");
        std::fs::write(
            &config_path,
            r#"{"models": {"embed": "llama:embed"}, "embed": {"dims": 768, "cache_limit": 400}}"#,
        )
        .expect("write");

        let config = load_config(dir.path()).expect("should load");
        assert_eq!(
            config.models.get("embed").map(String::as_str),
            Some("llama:embed")
        );
        let embed = config.embed.expect("embed object must parse");
        assert_eq!(embed.dims, Some(768));
        assert_eq!(embed.cache_limit, Some(400));
    }

    #[test]
    fn test_project_config_default_builder() {
        let config = ProjectConfig::builder().build();
        assert_eq!(config.guidance_dir, PathBuf::from(".guidance-context"));
        assert!(config.providers.is_empty(), "expected empty");
        assert!(config.src_dirs.is_empty(), "expected empty");
    }

    #[test]
    fn test_project_config_builder_with_values() {
        let config = ProjectConfig::builder()
            .guidance_dir(PathBuf::from("custom"))
            .embedding_model("ollama:llama3".into())
            .build();
        assert_eq!(config.guidance_dir, PathBuf::from("custom"));
        assert_eq!(config.embedding_model.as_deref(), Some("ollama:llama3"));
    }

    #[test]
    fn test_resolve_model_ref_from_models_map() {
        let mut models = std::collections::HashMap::new();
        models.insert("fast".to_string(), "llama:code".to_string());
        models.insert("default".to_string(), "llama:code".to_string());
        let config = ProjectConfig::builder().models(models).build();
        assert_eq!(resolve_model_ref(&config, "fast"), "llama:code");
        assert_eq!(resolve_model_ref(&config, "default"), "llama:code");
    }

    #[test]
    fn test_resolve_model_ref_falls_back_to_flat_fields() {
        let config = ProjectConfig::builder()
            .model_fast("ollama:fast-model".into())
            .build();
        assert_eq!(resolve_model_ref(&config, "fast"), "ollama:fast-model");
    }

    #[test]
    fn test_resolve_model_ref_unknown_role_returns_default() {
        let config = ProjectConfig::builder().build();
        assert_eq!(resolve_model_ref(&config, "unknown"), "");
    }

    #[test]
    fn test_load_config_deserializes_models_map() {
        let dir = tempdir();
        let config_path = dir.path().join(".guidance-context.json");
        std::fs::write(
            &config_path,
            r#"{"models": {"fast": "llama:code", "default": "llama:code"}}"#,
        )
        .expect("write");

        let config = load_config(dir.path()).expect("should load");
        assert_eq!(config.models.get("fast").unwrap(), "llama:code");
        assert_eq!(config.models.get("default").unwrap(), "llama:code");
    }

    #[test]
    fn test_chat_url_for_role_bare_host_gains_version() {
        let role = ModelRole {
            base_url: "http://127.0.0.1:9".to_string(),
            model: "test-model".to_string(),
            timeout: default_role_timeout(),
            enabled: true,
            transport: ModelTransport::Chat,
            max_tokens: None,
            thinking: None,
        };
        assert_eq!(
            chat_url_for_role(&role).as_deref(),
            Some("http://127.0.0.1:9/v1/chat/completions")
        );
    }

    #[test]
    fn test_chat_url_for_role_disabled_is_none() {
        let role = ModelRole {
            enabled: false,
            ..default_decision_role()
        };
        assert!(chat_url_for_role(&role).is_none());
    }

    #[test]
    fn test_systemone_url_for_role() {
        let role = ModelRole {
            base_url: "http://127.0.0.1:9".to_string(),
            model: "test-decision-model".to_string(),
            timeout: default_role_timeout(),
            enabled: true,
            transport: ModelTransport::SystemOne,
            max_tokens: None,
            thinking: None,
        };
        assert_eq!(
            systemone_url_for_role(&role).as_deref(),
            Some("http://127.0.0.1:9/v1/systemone")
        );
        let chat = ModelRole {
            transport: ModelTransport::Chat,
            ..default_decision_role()
        };
        assert!(systemone_url_for_role(&chat).is_none());
    }

    #[test]
    fn test_embed_base_url_for_scheme_never_reads_chat_endpoint() {
        let mut providers = std::collections::HashMap::new();
        providers.insert(
            "llama".to_string(),
            Provider {
                base_url: "http://127.0.0.1:9".to_string(),
                chat_endpoint: "/v1/chat/completions".to_string(),
                enabled: true,
                timeout: default_role_timeout(),
                max_tokens: None,
                transport: ModelTransport::Chat,
            },
        );
        let config = ProjectConfig::builder().providers(providers).build();
        assert_eq!(
            embed_base_url_for_scheme(&config, "llama").as_deref(),
            Some("http://127.0.0.1:9")
        );
        assert!(embed_base_url_for_scheme(&config, "missing").is_none());
    }
}
