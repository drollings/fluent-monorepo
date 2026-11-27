//! Runtime settings from the shared guidance-context file, adapted
//! to lodestar: the same JSON shape (`providers`, `models`), the
//! same precedence (flags, env, workspace file, user file,
//! fail-closed defaults), lodestar's own role mapping. Nothing here
//! bakes in an endpoint or model — blank means fail-closed, and the
//! CLI never invents values the config left blank.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Workspace-level config filename, shared with guidance: a repo
/// may carry one file both tools read.
pub const WORKSPACE_CONFIG_FILENAME: &str = ".guidance-context.json";
/// Directory holding the per-user config under the OS config dir.
pub const USER_CONFIG_DIR_NAME: &str = "guidance-context";
/// Per-user config filename inside [`USER_CONFIG_DIR_NAME`].
pub const USER_CONFIG_FILENAME: &str = "guidance-context.json";

/// Config failure: IO or JSON parse problems fail loud; absence
/// falls back to defaults (fail-closed blanks, never invented
/// endpoints).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// State-dir or config IO failure.
    #[error("config io failed: {0}")]
    Io(String),
    /// Config present but unparsable.
    #[error("config parse failed: {0}")]
    Parse(String),
}

impl From<std::io::Error> for ConfigError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<serde_json::Error> for ConfigError {
    fn from(error: serde_json::Error) -> Self {
        Self::Parse(error.to_string())
    }
}

/// Which wire protocol a role speaks: chat completions (text
/// generation) or the native decision endpoint (bounded choice).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigTransport {
    /// OpenAI-compatible chat completions.
    #[default]
    Chat,
    /// Native `/v1/systemone` judgment. Accepts both the endpoint
    /// spelling and the snake-case form.
    #[serde(alias = "systemone")]
    SystemOne,
}

/// One serving provider: base URL, kill switch, timeout, and wire
/// protocol. Absent `enabled` means disabled (fail-closed, same as
/// model roles): an unconfigured provider never serves.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConfigProvider {
    /// Provider base URL (host, no versioned path).
    #[serde(default)]
    pub base_url: String,
    /// Kill switch for every model served through this provider.
    #[serde(default)]
    pub enabled: bool,
    /// Per-call timeout.
    #[serde(
        default = "default_provider_timeout",
        rename = "timeout_ms",
        with = "common_core::duration_ms"
    )]
    pub timeout: std::time::Duration,
    /// Wire protocol this provider speaks.
    #[serde(default)]
    pub transport: ConfigTransport,
}

fn default_provider_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(30)
}

/// Lodestar runtime settings: serving providers plus the `models`
/// role map (`role -> "provider:model"`), plus an optional state
/// dir. Unknown keys are ignored, so the shared guidance-context
/// file (guidance dirs, skills, lanes, policies) parses cleanly.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct LodestarConfig {
    /// Serving providers by name.
    #[serde(default)]
    pub providers: HashMap<String, ConfigProvider>,
    /// Model roles (`scoring`, `decision`) to `"provider:model"`.
    #[serde(default)]
    pub models: HashMap<String, String>,
    /// State-dir override (absolute wins, relative resolves under
    /// the workspace). Absent keeps the CLI/env behavior.
    #[serde(default)]
    pub state_dir: Option<PathBuf>,
}

/// A resolved role: endpoint, model, and timeout, or nothing.
/// `None` is the fail-closed signal — callers fall through to the
/// deterministic path, never to a silent answer or a baked-in host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEndpoint {
    /// Provider base URL, as stored.
    pub base_url: String,
    /// Model name from the `models` record.
    pub model: String,
    /// Per-call timeout from the serving provider.
    pub timeout: std::time::Duration,
}

/// Split `"provider:model"` into its halves; a bare name has no
/// provider and never resolves.
fn split_model_ref(reference: &str) -> Option<(&str, &str)> {
    let (provider, model) = reference.split_once(':')?;
    if provider.trim().is_empty() || model.trim().is_empty() {
        return None;
    }
    Some((provider.trim(), model.trim()))
}

/// Resolve one role against the providers table: the `models` entry
/// names `"provider:model"`, and the provider must exist, be
/// enabled, speak the required transport, and carry a non-blank
/// base URL. Anything else is `None` (explicit but unusable is
/// fail-closed, never a silent fallback).
#[must_use]
pub fn resolve_role(
    config: &LodestarConfig,
    role: &str,
    transport: ConfigTransport,
) -> Option<ResolvedEndpoint> {
    let reference = config.models.get(role)?;
    let (provider_name, model) = split_model_ref(reference)?;
    let provider = config.providers.get(provider_name)?;
    if !provider.enabled
        || provider.transport != transport
        || provider.base_url.trim().is_empty()
    {
        return None;
    }
    Some(ResolvedEndpoint {
        base_url: provider.base_url.clone(),
        model: model.to_string(),
        timeout: provider.timeout,
    })
}

/// Lodestar's scoring role: the chat model judging comments
/// (`models.scoring`, falling back to `models.default` — the shared
/// file's code model).
#[must_use]
pub fn scoring_endpoint(config: &LodestarConfig) -> Option<ResolvedEndpoint> {
    if config.models.contains_key("scoring") {
        if let Some(endpoint) = resolve_role(config, "scoring", ConfigTransport::Chat) {
            return Some(endpoint);
        }
    }
    resolve_role(config, "default", ConfigTransport::Chat)
}

/// Lodestar's decision role: the systemone judge for drift
/// suspects (`models.decision`).
#[must_use]
pub fn decision_endpoint(config: &LodestarConfig) -> Option<ResolvedEndpoint> {
    resolve_role(config, "decision", ConfigTransport::SystemOne)
}

/// Find the config file: workspace-level first, per-user second.
/// 1. `{workspace}/.guidance-context.json`
/// 2. `{os-config-dir}/guidance-context/guidance-context.json`
///    (`~/.config` on Linux)
/// 3. `None` (callers fall back to fail-closed defaults).
#[must_use]
pub fn find_config_file(workspace: &Path) -> Option<PathBuf> {
    find_config_file_with(workspace, user_config_file())
}

/// [`find_config_file`] with an injectable per-user candidate, so
/// tests stay hermetic (no ambient home directory reads).
#[must_use]
pub fn find_config_file_with(
    workspace: &Path,
    user_config: Option<PathBuf>,
) -> Option<PathBuf> {
    let mut candidates = vec![workspace.join(WORKSPACE_CONFIG_FILENAME)];
    if let Some(user_config) = user_config {
        candidates.push(user_config);
    }
    common_core::config::find_hierarchical(&candidates)
}

/// Per-user config path under the OS-idiomatic config dir. `None`
/// when the platform reports no config dir.
#[must_use]
pub fn user_config_file() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| {
        dir.join(USER_CONFIG_DIR_NAME)
            .join(USER_CONFIG_FILENAME)
    })
}

/// Load config with workspace-first fallback: workspace file, then
/// the per-user file, then fail-closed defaults. A present but
/// unparsable file errors loudly (explicit misconfiguration is
/// never silently defaulted).
pub fn load_config(workspace: &Path) -> Result<LodestarConfig, ConfigError> {
    match find_config_file(workspace) {
        Some(path) => {
            let text = std::fs::read_to_string(&path)?;
            serde_json::from_str(&text).map_err(ConfigError::from)
        }
        None => Ok(LodestarConfig::default()),
    }
}

/// Load config with an injectable per-user candidate (hermetic
/// tests and callers without a home directory).
pub fn load_config_with(
    workspace: &Path,
    user_config: Option<PathBuf>,
) -> Result<LodestarConfig, ConfigError> {
    match find_config_file_with(workspace, user_config) {
        Some(path) => {
            let text = std::fs::read_to_string(&path)?;
            serde_json::from_str(&text).map_err(ConfigError::from)
        }
        None => Ok(LodestarConfig::default()),
    }
}

/// Resolve the state dir: absolute wins, relative resolves under
/// the workspace, absent keeps the caller's default. Shared with
/// CLI flag resolution (explicit flags stay verbatim; only absent
/// values fall through to config).
#[must_use]
pub fn resolve_state_dir(
    configured: Option<&PathBuf>,
    workspace: &Path,
    default: PathBuf,
) -> PathBuf {
    match configured {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => workspace.join(path),
        None => default,
    }
}

/// Sorted provider names, for diagnostics and logs.
#[must_use]
pub fn provider_names(config: &LodestarConfig) -> Vec<String> {
    let mut names: Vec<String> = config.providers.keys().cloned().collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// Canonical role-table snapshot for logs: role, transport, and
/// whether it resolved — never secrets, never full URLs.
#[must_use]
pub fn role_snapshot(config: &LodestarConfig) -> BTreeMap<String, String> {
    let mut snapshot = BTreeMap::new();
    for (role, transport) in [
        ("scoring", ConfigTransport::Chat),
        ("default", ConfigTransport::Chat),
        ("decision", ConfigTransport::SystemOne),
    ] {
        let status = match resolve_role(config, role, transport) {
            Some(_) => "resolved",
            None => "unresolved",
        };
        snapshot.insert(role.to_string(), status.to_string());
    }
    snapshot
}
