//! Official reusable environment templates
//! (`openai@7.60.0` `EnvironmentTemplate`).
//!
//! A template is a **declarative registry** in this deployment: no sandbox ever
//! applies it because the only reference point (`environments.create` and an
//! automation target's `environment_template_id`) stays a `422`. Persisted
//! fields are therefore the safe metadata the official API returns; confidential
//! inputs (`env`, `setup_commands`) and file/plugin archives are rejected by the
//! request layer before a row exists and never have a column here.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::patch::{null_default, UpdateField};
use super::ResourcePage;

/// Official `EnvironmentTemplate.object`.
pub const ENVIRONMENT_TEMPLATE_OBJECT: &str = "agent.environment.template";
/// Official `EnvironmentTemplateDeleted.object`.
pub const ENVIRONMENT_TEMPLATE_DELETED_OBJECT: &str = "agent.environment.template.deleted";

/// Official `EnvironmentTemplate.Network.access`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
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
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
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
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TemplatePackages {
    #[serde(default, deserialize_with = "null_default")]
    pub npm: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub python: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub system: Vec<String>,
}

/// Official `EnvironmentTemplate.Desktop`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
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
#[derive(utoipa::ToSchema)]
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
    /// Apply the patch to a stored definition. Shared by both store
    /// implementations so their update semantics cannot drift.
    pub fn apply_to(&self, definition: &mut TemplateDefinition) {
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
        match &self.network {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.network = TemplateNetwork::default(),
            UpdateField::Set(value) => definition.network.clone_from(value),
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
}

impl TemplateRow {
    #[must_use]
    pub fn object(&self) -> OfficialEnvironmentTemplate {
        OfficialEnvironmentTemplate {
            id: self.id.clone(),
            object: ENVIRONMENT_TEMPLATE_OBJECT.to_owned(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            name: self.definition.name.clone(),
            capability_directories: self.definition.capability_directories.clone(),
            files: Vec::new(),
            network: TemplateNetworkView::from(&self.definition.network),
            packages: self.definition.packages.clone(),
            plugins: Vec::new(),
            skills: self.definition.skills.clone(),
            desktop: self.definition.desktop,
        }
    }
}

/// Official `EnvironmentTemplate`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OfficialEnvironmentTemplate {
    pub id: String,
    pub object: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[schema(required = true)]
    pub name: Option<String>,
    pub capability_directories: Vec<String>,
    /// Always empty: a non-empty list is rejected before storage.
    pub files: Vec<Value>,
    pub network: TemplateNetworkView,
    pub packages: TemplatePackages,
    /// Always empty: inline plugin archives are rejected before storage.
    pub plugins: Vec<Value>,
    pub skills: Vec<TemplateSkill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop: Option<TemplateDesktop>,
}

/// Official `EnvironmentTemplateDeleted`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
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
