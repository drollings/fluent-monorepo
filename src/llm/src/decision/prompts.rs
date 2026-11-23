//! Versioned workflow prompt packs: a generative model authors the
//! template once per workflow; the decision model reuses it from a
//! content-hashed, validated file store. Hash plus version ride the
//! spec id, so a template bump rotates cache keys automatically — a
//! stale prompt can never hit a warm decision cache.
//!
//! Pure parts (rendering, hashing, validation) never dial; only
//! [`PromptPack::generate`] touches the network, and its live test
//! stays behind the `live-ai` gate, out of CI.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::decision::{QuestionSpec, QuestionError};

/// One cached workflow prompt: template plus ballot shape, versioned
/// and content-hashed. The hash is identity, never a quality claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptPack {
    /// Workflow id (e.g. `"triage"`). No path separators.
    pub id: String,
    /// Template version: bump on any template/options change.
    pub version: u64,
    /// Decision kind (`choice`, `score`, `noul`).
    pub kind: String,
    /// Prompt template rendered between state and question.
    pub template: String,
    /// Comma-separated single-token option labels.
    pub options_csv: String,
}

/// Stored pack file: the pack plus the hash it was written with, so
/// loads can refuse drift instead of serving a tampered template.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredPack {
    pack: PromptPack,
    content_hash: String,
}

/// Why a stored pack refused to load. Every variant fails closed:
/// the caller falls back to inline templates, never to a suspect pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackError {
    /// Filesystem failure reading or writing the store.
    Io(String),
    /// Stored bytes are not a pack document.
    Parse(String),
    /// Stored template fails spec validation or names an unsafe id.
    InvalidSpec(String),
    /// Generative authoring failed; nothing was stored.
    Generate(String),
    /// Stored hash does not match the recomputed content hash.
    HashMismatch {
        /// Hash recorded at write time.
        expected: String,
        /// Hash recomputed at load time.
        found: String,
    },
}

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(detail) => write!(f, "pack store IO: {detail}"),
            Self::Parse(detail) => write!(f, "pack store parse: {detail}"),
            Self::InvalidSpec(detail) => write!(f, "invalid pack spec: {detail}"),
            Self::Generate(detail) => write!(f, "prompt generation failed: {detail}"),
            Self::HashMismatch { expected, found } => {
                write!(f, "pack hash mismatch: stored {expected}, computed {found}")
            }
        }
    }
}

impl std::error::Error for PackError {}

/// Separator-free id rule: pack ids become file stems, so separators
/// and parent escapes are refused at the boundary.
fn valid_pack_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains("..")
        && id.chars().all(|c| !c.is_control())
}

impl PromptPack {
    /// Build a pack from parts. Validation happens at `to_spec` /
    /// store time, not here, so generation can assemble freely.
    #[must_use]
    pub fn new(
        id: String,
        version: u64,
        kind: String,
        template: String,
        options_csv: String,
    ) -> Self {
        Self {
            id,
            version,
            kind,
            template,
            options_csv,
        }
    }

    /// Content hash: kind, template, options, then version — framed so
    /// field-boundary shifts cannot collide. Identity only, never a
    /// quality claim.
    #[must_use]
    pub fn content_hash(&self) -> String {
        let mut bytes = Vec::new();
        for part in [&self.kind, &self.template, &self.options_csv] {
            bytes.extend_from_slice(&(part.len() as u64).to_le_bytes());
            bytes.extend_from_slice(part.as_bytes());
        }
        bytes.extend_from_slice(&self.version.to_le_bytes());
        common_core::hash::blake3_hex(&bytes)
    }

    /// Short hash for spec ids: stability plus rotation on change.
    #[must_use]
    pub fn hash_tag(&self) -> String {
        self.content_hash()[..12].to_string()
    }

    /// Render this pack as a question spec: the shared `spec_for`
    /// builder, so packs never grow a second template path.
    /// Spec id and version follow the pack, so a template bump
    /// rotates cache keys automatically. Path safety of the id is
    /// enforced at the store boundary (`save`/`load`), not here —
    /// a spec id is an opaque string, never a file stem.
    pub fn to_spec(
        &self,
        act: f64,
        timeout_ms: u64,
    ) -> Result<QuestionSpec, QuestionError> {
        let spec = super::question::spec_for(
            &self.id,
            self.version,
            &self.kind,
            &self.template,
            &self.options_csv,
            act,
            timeout_ms,
        );
        spec.validate()?;
        Ok(spec)
    }

    /// Author a pack with the generative model: one call, then trim.
    /// A fenced block wins when present; otherwise the whole trimmed
    /// response is the template. Validation is the caller's next step
    /// (`to_spec`), never implied by generation success.
    pub async fn generate(
        client: &crate::LlmClient,
        id: String,
        version: u64,
        kind: String,
        options_csv: String,
        brief: &str,
    ) -> Result<Self, PackError> {
        use crate::protocol::ChatMessage;
        use crate::roles::ChatRole;
        let messages = vec![
            ChatMessage::with_role(
                ChatRole::System,
                "Author a decision prompt template: one short paragraph the decision model reads between the evidence state and the question. Respond with ONLY the template text in one ```prompt fence, no other prose.",
            ),
            ChatMessage::with_role(ChatRole::User, brief.to_string()),
        ];
        let text = client
            .chat_complete_async(&messages)
            .await
            .map_err(|error| PackError::Generate(error.to_string()))?;
        let template = crate::parse::extract_fence(&text, "prompt")
            .map_or_else(|| text.trim().to_string(), |fenced| fenced.trim().to_string());
        if template.is_empty() {
            return Err(PackError::Generate(
                "prompt generation returned no template".to_string(),
            ));
        }
        Ok(Self::new(
            id,
            version,
            kind,
            template,
            options_csv,
        ))
    }

    /// Load a stored pack, or author, validate, and store one on miss.
    /// Hash match serves without touching the client; drift refuses
    /// instead of generating over it (caller must resolve the skew).
    pub async fn load_or_generate(
        dir: &Path,
        client: &crate::LlmClient,
        id: String,
        version: u64,
        kind: String,
        options_csv: String,
        brief: &str,
    ) -> Result<Self, PackError> {
        match Self::load(dir, &id, version) {
            Ok(pack) => Ok(pack),
            Err(error @ PackError::HashMismatch { .. }) => Err(error),
            Err(_) => {
                let pack = Self::generate(
                    client,
                    id,
                    version,
                    kind,
                    options_csv,
                    brief,
                )
                .await?;
                pack.to_spec(0.8, 1000)
                    .map_err(|error| PackError::InvalidSpec(error.to_string()))?;
                pack.save(dir)?;
                Ok(pack)
            }
        }
    }

    /// File stem for one pack: id plus version, never caller-controlled
    /// beyond the validated id.
    fn file_name(&self) -> String {
        format!("{}-v{}.json", self.id, self.version)
    }
    /// Persist one pack atomically. Overwrites the same id+version.
    pub fn save(&self, dir: &Path) -> Result<PathBuf, PackError> {
        if !valid_pack_id(&self.id) {
            return Err(PackError::InvalidSpec(format!(
                "unsafe pack id: {:?}",
                self.id
            )));
        }
        let stored = StoredPack {
            pack: self.clone(),
            content_hash: self.content_hash(),
        };
        let body = serde_json::to_string_pretty(&stored)
            .map_err(|error| PackError::Parse(format!("pack encode: {error}")))?;
        let path = dir.join(self.file_name());
        common_core::io::write_atomic(&path, body.as_bytes())
            .map_err(|error| PackError::Io(format!("pack store write: {error}")))?;
        Ok(path)
    }

    /// Load and verify one pack: parse, validate the spec shape,
    /// refuse on hash skew. A skewed file is never served — the caller
    /// falls back to inline templates and regenerates.
    pub fn load(dir: &Path, id: &str, version: u64) -> Result<Self, PackError> {
        if !valid_pack_id(id) {
            return Err(PackError::InvalidSpec(format!("unsafe pack id: {id:?}")));
        }
        let path = dir.join(format!("{id}-v{version}.json"));
        let bytes = std::fs::read(&path)
            .map_err(|error| PackError::Io(format!("pack store read: {error}")))?;
        let stored: StoredPack = serde_json::from_slice(&bytes)
            .map_err(|error| PackError::Parse(format!("pack store parse: {error}")))?;
        if stored.pack.id != id || stored.pack.version != version {
            return Err(PackError::Parse(format!(
                "pack identity drift: file holds {} v{}, want {id} v{version}",
                stored.pack.id, stored.pack.version
            )));
        }
        let found = stored.pack.content_hash();
        if found != stored.content_hash {
            return Err(PackError::HashMismatch {
                expected: stored.content_hash,
                found,
            });
        }
        // Validate the shape before serving: a well-formed hash over a
        // malformed spec is still unusable.
        stored
            .pack
            .to_spec(0.0, 1000)
            .map_err(|error| PackError::InvalidSpec(error.to_string()))?;
        Ok(stored.pack)
    }
}

/// Single pack-aware spec home for every flow/logic builder: the
/// caller's kind/template/options shape, with the pack template
/// winning and pack version plus content hash riding the spec id so a
/// pack bump rotates cache keys automatically. No pack behaves
/// byte-identically to the inline template. Composes the shared
/// `spec_for`, never a second builder.
pub(crate) fn pack_aware_spec(
    base_id: &str,
    version: u64,
    kind: &str,
    template: &str,
    options_csv: &str,
    act: f64,
    timeout_ms: u64,
    pack: Option<&PromptPack>,
) -> super::question::QuestionSpec {
    let (id, template) = match pack {
        Some(pack) => (
            format!("{base_id}:v{}:{}", pack.version, pack.hash_tag()),
            pack.template.clone(),
        ),
        None => (base_id.to_string(), template.to_string()),
    };
    super::question::spec_for(
        &id,
        version,
        kind,
        &template,
        options_csv,
        act,
        timeout_ms,
    )
}
