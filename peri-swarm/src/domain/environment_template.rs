//! Official reusable environment templates
//! (`openai@7.60.0` `EnvironmentTemplate`).
//!
//! 模板定义与文件清单可持久化；正文只存对象存储。独立环境创建时应用快照。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::patch::{null_default, UpdateField};
pub use super::template_bundle::TemplateManifestEntry;
use super::template_bundle::{
    is_sha256, is_template_object_key, validate_manifest, EMPTY_SEED_SHA256, MAX_BUNDLE_BYTES,
};
use super::ResourcePage;

/// Official `EnvironmentTemplate.object`.
pub const ENVIRONMENT_TEMPLATE_OBJECT: &str = "agent.environment.template";
/// Official `EnvironmentTemplateDeleted.object`.
pub const ENVIRONMENT_TEMPLATE_DELETED_OBJECT: &str = "agent.environment.template.deleted";

/// Official `EnvironmentTemplate.Network.access`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkAccess {
    #[default]
    Enabled,
    Disabled,
    Restricted,
}

impl NetworkAccess {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::Restricted => "restricted",
        }
    }
}

/// Stored network policy.
///
/// `blocked_domains` is persisted because the request layer validates it, but
/// the official response never returns it and [`TemplateNetworkView`] omits it.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TemplateNetwork {
    #[serde(default, deserialize_with = "null_default")]
    pub access: NetworkAccess,
    #[serde(default, deserialize_with = "null_default")]
    pub allowed_domains: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub blocked_domains: Vec<String>,
}

/// Official `EnvironmentTemplate.Network` projection (no `blocked_domains`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TemplateNetworkView {
    pub access: NetworkAccess,
    pub allowed_domains: Vec<String>,
}

impl From<&TemplateNetwork> for TemplateNetworkView {
    fn from(network: &TemplateNetwork) -> Self {
        Self {
            access: network.access,
            allowed_domains: network.allowed_domains.clone(),
        }
    }
}

/// Official `EnvironmentTemplate.Packages`; every list defaults to empty.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TemplatePackages {
    #[serde(default, deserialize_with = "null_default")]
    pub npm: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub python: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub system: Vec<String>,
}

/// Official `EnvironmentTemplate.Desktop`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TemplateDesktop {
    pub enabled: bool,
}

/// Official `HostedTemplateSkillResourceSkillReference`.
///
/// Inline skill archives are rejected by the request layer, so the stored enum
/// has exactly the reference variant. Deserializing `{"type":"inline"}` fails
/// loudly instead of dropping the archive.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TemplateSkill {
    SkillReference {
        skill_id: String,
        #[serde(default)]
        version: Option<String>,
    },
}

/// Stored definition of one environment template.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TemplateDefinition {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub capability_directories: Vec<String>,
    #[serde(default)]
    pub desktop: Option<TemplateDesktop>,
    #[serde(default, deserialize_with = "null_default")]
    pub network: TemplateNetwork,
    #[serde(default, deserialize_with = "null_default")]
    pub packages: TemplatePackages,
    #[serde(default, deserialize_with = "null_default")]
    pub skills: Vec<TemplateSkill>,
}

/// One `environments.templates.update` write.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TemplatePatch {
    pub name: UpdateField<String>,
    pub capability_directories: UpdateField<Vec<String>>,
    pub desktop: UpdateField<TemplateDesktop>,
    pub network: UpdateField<TemplateNetwork>,
    pub packages: UpdateField<TemplatePackages>,
    pub skills: UpdateField<Vec<TemplateSkill>>,
    /// New `updated_at` (Unix seconds), stamped by the service.
    pub updated_at: i64,
}

impl TemplatePatch {
    /// Apply the patch to a stored row. Shared by both store implementations so
    /// their update semantics cannot drift.
    ///
    /// `network_explicit` is derived from the final network value: `Keep`
    /// preserves the row, `Set`/`Clear` recompute it. There is no request-shape
    /// bit, so a resubmitted default is the same as an omitted field.
    pub fn apply_to(&self, row: &mut TemplateRow) {
        let network_explicit = match &self.network {
            UpdateField::Keep => row.network_explicit,
            UpdateField::Clear => {
                row.definition.network = TemplateNetwork::default();
                false
            }
            UpdateField::Set(value) => {
                row.definition.network.clone_from(value);
                *value != TemplateNetwork::default()
            }
        };
        let definition = &mut row.definition;
        match &self.name {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.name = None,
            UpdateField::Set(value) => definition.name = Some(value.clone()),
        }
        match &self.capability_directories {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.capability_directories = Vec::new(),
            UpdateField::Set(value) => definition.capability_directories.clone_from(value),
        }
        match &self.desktop {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.desktop = None,
            UpdateField::Set(value) => definition.desktop = Some(*value),
        }
        match &self.packages {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.packages = TemplatePackages::default(),
            UpdateField::Set(value) => definition.packages.clone_from(value),
        }
        match &self.skills {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.skills = Vec::new(),
            UpdateField::Set(value) => definition.skills.clone_from(value),
        }
        row.network_explicit = network_explicit;
        row.updated_at = self.updated_at;
    }
}

/// `/v1/agents/environments/templates` 的持久对象元数据。
///
/// 只保存 manifest 和摘要；模板正文在对象存储，任何 DB 列都不得携带字节。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TemplateArtifact {
    pub manifest: Vec<TemplateManifestEntry>,
    pub blob_key: String,
    pub bundle_sha256: String,
    pub bundle_bytes: u64,
    pub seed_sha256: String,
}

impl Default for TemplateArtifact {
    fn default() -> Self {
        Self::empty()
    }
}

impl TemplateArtifact {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            manifest: Vec::new(),
            blob_key: String::new(),
            bundle_sha256: String::new(),
            bundle_bytes: 0,
            seed_sha256: EMPTY_SEED_SHA256.to_owned(),
        }
    }

    /// Typed validator shared by the memory and PostgreSQL stores. The SQL
    /// CHECKs only pin array/byte bounds; per-entry paths and digests are
    /// checked here.
    pub fn validate(&self) -> Result<(), &'static str> {
        validate_manifest(&self.manifest).map_err(|_| "template manifest is invalid")?;
        if !is_sha256(&self.seed_sha256) {
            return Err("template seed digest is invalid");
        }
        if self.manifest.is_empty() {
            if self.seed_sha256 != EMPTY_SEED_SHA256 {
                return Err("empty template must use the empty seed digest");
            }
            if self.blob_key.is_empty() && self.bundle_sha256.is_empty() && self.bundle_bytes == 0 {
                return Ok(());
            }
            return Err("empty template manifest must not reference an object");
        }
        if !(1..=MAX_BUNDLE_BYTES as u64).contains(&self.bundle_bytes)
            || !is_sha256(&self.bundle_sha256)
            || !is_template_object_key(&self.blob_key, &self.bundle_sha256)
        {
            return Err("template bundle metadata is invalid");
        }
        Ok(())
    }
}

/// One persisted environment template row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TemplateRow {
    pub id: String,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds; never earlier than `created_at`.
    pub updated_at: i64,
    pub definition: TemplateDefinition,
    /// Manifest and object metadata; never the bundle body.
    pub artifact: TemplateArtifact,
    /// Stored `network_explicit`; not part of the API projection.
    pub network_explicit: bool,
}

impl TemplateRow {
    #[must_use]
    pub fn new(
        id: String,
        created_at: i64,
        updated_at: i64,
        definition: TemplateDefinition,
    ) -> Self {
        let network_explicit = definition.network != TemplateNetwork::default();
        Self {
            id,
            created_at,
            updated_at,
            definition,
            artifact: TemplateArtifact::empty(),
            network_explicit,
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        self.artifact.validate()?;
        if !self.artifact.blob_key.is_empty()
            && self.artifact.blob_key.rsplit('/').nth(1) != Some(self.id.as_str())
        {
            return Err("template bundle belongs to a different template");
        }
        if !self.network_explicit && self.definition.network != TemplateNetwork::default() {
            return Err("implicit template network must be the default policy");
        }
        Ok(())
    }

    #[must_use]
    pub fn object(&self) -> OfficialEnvironmentTemplate {
        OfficialEnvironmentTemplate {
            id: self.id.clone(),
            object: ENVIRONMENT_TEMPLATE_OBJECT.to_owned(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            name: self.definition.name.clone(),
            capability_directories: self.definition.capability_directories.clone(),
            files: self
                .artifact
                .manifest
                .iter()
                .map(|file| TemplateFileView {
                    kind: "inline".to_owned(),
                    path: file.path.clone(),
                    size_bytes: file.size_bytes,
                })
                .collect(),
            network: TemplateNetworkView::from(&self.definition.network),
            packages: self.definition.packages.clone(),
            plugins: Vec::new(),
            skills: self.definition.skills.clone(),
            desktop: self.definition.desktop,
        }
    }
}

/// 只投影可公开的模板文件元数据。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TemplateFileView {
    #[serde(rename = "type")]
    pub kind: String,
    pub path: String,
    pub size_bytes: u64,
}

/// Official `EnvironmentTemplate`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OfficialEnvironmentTemplate {
    pub id: String,
    pub object: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub name: Option<String>,
    pub capability_directories: Vec<String>,
    /// 清单按逻辑路径排序，不含正文、摘要或对象 key。
    pub files: Vec<TemplateFileView>,
    pub network: TemplateNetworkView,
    pub packages: TemplatePackages,
    /// Always empty: inline plugin archives are rejected before storage.
    pub plugins: Vec<Value>,
    pub skills: Vec<TemplateSkill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop: Option<TemplateDesktop>,
}

/// Official `EnvironmentTemplateDeleted`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentTemplateDeleted {
    pub id: String,
    pub deleted: bool,
    pub object: String,
}

impl EnvironmentTemplateDeleted {
    #[must_use]
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            deleted: true,
            object: ENVIRONMENT_TEMPLATE_DELETED_OBJECT.to_owned(),
        }
    }
}

/// One `CursorPage<EnvironmentTemplate>`.
pub type EnvironmentTemplatesPage = ResourcePage<OfficialEnvironmentTemplate>;

#[cfg(test)]
#[path = "environment_template_test.rs"]
mod tests;
