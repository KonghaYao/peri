//! Strict request parsing for the environment-template registry
//! (`/v1/agents/environments/templates`).
//!
//! This deployment stores only the safe metadata the official response
//! returns. Confidential (`env`, `setup_commands`) and archive-carrying
//! (`files`, `plugins`, inline `skills`) inputs are rejected with `422` before
//! a row exists — never stored and never silently dropped (`plan §1.3`, §1.6).
//! Type and bound errors are `400`.

use serde_json::{Map, Value};

use super::agent_request::resource_window;
use crate::domain::{
    ErrorKind, NetworkAccess, ResourceWindow, SwarmError, TemplateDefinition, TemplateDesktop,
    TemplateNetwork, TemplatePackages, TemplatePatch, TemplateSkill, UpdateField,
    MAX_RESOURCE_LIMIT,
};

/// Deployment cap on `name` and `skill_id` bytes.
const MAX_TEMPLATE_NAME_BYTES: usize = 256;
const MAX_SKILL_ID_BYTES: usize = 256;
const MAX_CAPABILITY_DIRECTORIES: usize = 32;
const MAX_DIRECTORY_BYTES: usize = 4096;
const MAX_PACKAGE_ITEMS: usize = 64;
const MAX_PACKAGE_BYTES: usize = 512;

/// One unsupported-but-non-empty template input.
fn unsupported_contents(param: &str, reason: &'static str) -> SwarmError {
    SwarmError::unsupported_contract_field(param, reason)
}

fn unknown_field(name: &str) -> SwarmError {
    SwarmError::new(
        ErrorKind::BadRequest,
        crate::domain::ErrorCode::UnknownField,
        "request body contains an unknown field",
    )
    .with_details(serde_json::json!({ "field": name }))
}

fn invalid_field(param: &str, message: &str) -> SwarmError {
    SwarmError::invalid_input(message).with_details(serde_json::json!({ "field": param }))
}

fn io_error(param: &str) -> SwarmError {
    invalid_field(
        param,
        "value does not match the official shape for this field",
    )
}

fn object(value: &Value, param: &str) -> Result<Map<String, Value>, SwarmError> {
    match value {
        Value::Object(map) => Ok(map.clone()),
        _ => Err(io_error(param)),
    }
}

fn array(value: &Value, param: &str) -> Result<Vec<Value>, SwarmError> {
    match value {
        Value::Array(values) => Ok(values.clone()),
        _ => Err(io_error(param)),
    }
}

fn name(value: &Value, param: &str) -> Result<Option<String>, SwarmError> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => {
            if text.is_empty() || text.len() > MAX_TEMPLATE_NAME_BYTES {
                return Err(invalid_field(
                    param,
                    &format!("{param} must be 1..={MAX_TEMPLATE_NAME_BYTES} UTF-8 bytes"),
                ));
            }
            Ok(Some(text.clone()))
        }
        _ => Err(io_error(param)),
    }
}

fn string_list(
    value: &Value,
    param: &str,
    max_items: usize,
    max_bytes: usize,
) -> Result<Vec<String>, SwarmError> {
    let items = array(value, param)?;
    if items.len() > max_items {
        return Err(invalid_field(
            param,
            &format!("{param} must contain at most {max_items} items"),
        ));
    }
    let mut values = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Value::String(text) = item else {
            return Err(io_error(&format!("{param}[{index}]")));
        };
        if text.len() > max_bytes {
            return Err(invalid_field(
                &format!("{param}[{index}]"),
                &format!("{param} items must be at most {max_bytes} UTF-8 bytes"),
            ));
        }
        values.push(text.clone());
    }
    Ok(values)
}

fn capability_directories(value: &Value, param: &str) -> Result<Vec<String>, SwarmError> {
    let directories = array(value, param)?;
    if directories.len() > MAX_CAPABILITY_DIRECTORIES {
        return Err(invalid_field(
            param,
            &format!("{param} must contain at most {MAX_CAPABILITY_DIRECTORIES} items"),
        ));
    }
    let mut values = Vec::with_capacity(directories.len());
    for (index, item) in directories.iter().enumerate() {
        let Value::String(text) = item else {
            return Err(io_error(&format!("{param}[{index}]")));
        };
        if text.is_empty() || text.len() > MAX_DIRECTORY_BYTES || text.contains('\0') {
            return Err(invalid_field(
                &format!("{param}[{index}]"),
                &format!(
                    "capability directories must be non-empty and at most {MAX_DIRECTORY_BYTES} UTF-8 bytes"
                ),
            ));
        }
        values.push(text.clone());
    }
    Ok(values)
}

fn domain_list(value: &Value, param: &str) -> Result<Vec<String>, SwarmError> {
    let items = array(value, param)?;
    let mut domains = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Value::String(text) = item else {
            return Err(io_error(&format!("{param}[{index}]")));
        };
        domains.push(text.clone());
    }
    Ok(domains)
}

/// Official network policy: `blocked_domains` requires `restricted`, cannot be
/// combined with `allowed_domains`, and never accepts a wildcard.
fn template_network(value: &Value, param: &str) -> Result<TemplateNetwork, SwarmError> {
    let mut fields = object(value, param)?;
    let access = match fields.remove("access") {
        Some(Value::String(access)) => match access.as_str() {
            "enabled" => NetworkAccess::Enabled,
            "disabled" => NetworkAccess::Disabled,
            "restricted" => NetworkAccess::Restricted,
            _ => return Err(io_error(&format!("{param}.access"))),
        },
        _ => return Err(io_error(&format!("{param}.access"))),
    };
    let allowed_domains = match fields.remove("allowed_domains") {
        None | Some(Value::Null) => Vec::new(),
        Some(other) => domain_list(&other, &format!("{param}.allowed_domains"))?,
    };
    let blocked_domains = match fields.remove("blocked_domains") {
        None | Some(Value::Null) => Vec::new(),
        Some(other) => domain_list(&other, &format!("{param}.blocked_domains"))?,
    };
    if let Some((key, _)) = fields.iter().next() {
        return Err(unknown_field(&format!("{param}.{key}")));
    }
    if !blocked_domains.is_empty() {
        if access != NetworkAccess::Restricted {
            return Err(invalid_field(
                &format!("{param}.blocked_domains"),
                "blocked_domains requires access=restricted",
            ));
        }
        if !allowed_domains.is_empty() {
            return Err(invalid_field(
                &format!("{param}.blocked_domains"),
                "blocked_domains cannot be combined with allowed_domains",
            ));
        }
        if let Some(index) = blocked_domains
            .iter()
            .position(|domain| domain.contains('*'))
        {
            return Err(invalid_field(
                &format!("{param}.blocked_domains[{index}]"),
                "wildcard domains are not supported",
            ));
        }
    }
    Ok(TemplateNetwork {
        access,
        allowed_domains,
        blocked_domains,
    })
}

fn template_packages(value: &Value, param: &str) -> Result<TemplatePackages, SwarmError> {
    let mut fields = object(value, param)?;
    let mut package_list = |name: &str| -> Result<Vec<String>, SwarmError> {
        match fields.remove(name) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(other) => string_list(
                &other,
                &format!("{param}.{name}"),
                MAX_PACKAGE_ITEMS,
                MAX_PACKAGE_BYTES,
            ),
        }
    };
    // Remove each key before reporting an unknown key so the three official
    // lists are the only accepted names.
    let npm = package_list("npm")?;
    let python = package_list("python")?;
    let system = package_list("system")?;
    if let Some((key, _)) = fields.iter().next() {
        return Err(unknown_field(&format!("{param}.{key}")));
    }
    Ok(TemplatePackages {
        npm,
        python,
        system,
    })
}

fn template_desktop(value: &Value, param: &str) -> Result<TemplateDesktop, SwarmError> {
    let mut fields = object(value, param)?;
    let enabled = match fields.remove("enabled") {
        Some(Value::Bool(enabled)) => enabled,
        _ => return Err(io_error(&format!("{param}.enabled"))),
    };
    if let Some((key, _)) = fields.iter().next() {
        return Err(unknown_field(&format!("{param}.{key}")));
    }
    Ok(TemplateDesktop { enabled })
}

/// `version` is a positive integer or `latest`; a missing/null selector keeps
/// the default (stored as `null`, returned as `null`).
fn skill_version(value: &Value, param: &str) -> Result<Option<String>, SwarmError> {
    match value {
        Value::Null => Ok(None),
        Value::String(version) if version == "latest" => Ok(Some(version.clone())),
        Value::String(version) => match version.parse::<u64>() {
            Ok(number) if number > 0 && version.chars().all(|ch| ch.is_ascii_digit()) => {
                Ok(Some(version.clone()))
            }
            _ => Err(invalid_field(
                param,
                "version must be `latest` or a positive integer",
            )),
        },
        _ => Err(io_error(param)),
    }
}

/// Only `skill_reference` is storable; an inline archive is `422`.
fn template_skills(value: &Value, param: &str) -> Result<Vec<TemplateSkill>, SwarmError> {
    let items = array(value, param)?;
    let mut skills = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let base = format!("{param}[{index}]");
        let mut fields = object(item, &base)?;
        let kind = match fields.remove("type") {
            Some(Value::String(kind)) => kind,
            _ => return Err(io_error(&format!("{base}.type"))),
        };
        match kind.as_str() {
            "skill_reference" => {
                let skill_id = match fields.remove("skill_id") {
                    Some(Value::String(skill_id))
                        if !skill_id.is_empty() && skill_id.len() <= MAX_SKILL_ID_BYTES =>
                    {
                        skill_id
                    }
                    _ => return Err(io_error(&format!("{base}.skill_id"))),
                };
                let version = match fields.remove("version") {
                    None => None,
                    Some(other) => skill_version(&other, &format!("{base}.version"))?,
                };
                if let Some((key, _)) = fields.iter().next() {
                    return Err(unknown_field(&format!("{base}.{key}")));
                }
                skills.push(TemplateSkill::SkillReference { skill_id, version });
            }
            "inline" => {
                return Err(unsupported_contents(
                    &base,
                    "inline_skill_archives_unavailable",
                ));
            }
            _ => return Err(io_error(&format!("{base}.type"))),
        }
    }
    Ok(skills)
}

/// `env`, `setup_commands`, `files` and `plugins` are never storable.
///
/// `null` and the empty container are the official "nothing to apply"
/// spellings. Anything non-empty is a stated `422`: storing it would claim a
/// capability this deployment cannot provide.
fn reject_unsupported(value: &Value, param: &str, reason: &'static str) -> Result<(), SwarmError> {
    match value {
        Value::Null => Ok(()),
        Value::Array(items) if items.is_empty() => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Array(_) => Err(unsupported_contents(&format!("{param}[0]"), reason)),
        Value::Object(map) => {
            let key = map.keys().next().map(String::as_str).unwrap_or("key");
            Err(unsupported_contents(&format!("{param}.{key}"), reason))
        }
        _ => Err(io_error(param)),
    }
}

/// `POST /v1/agents/environments/templates` body (optional; empty = defaults).
pub(crate) fn template_create(
    body: Option<Map<String, Value>>,
) -> Result<TemplateDefinition, SwarmError> {
    let fields = body.unwrap_or_default();
    let mut definition = TemplateDefinition::default();
    for (key, value) in fields {
        match key.as_str() {
            "name" => definition.name = name(&value, "name")?,
            "capability_directories" => {
                definition.capability_directories = match &value {
                    Value::Null => Vec::new(),
                    other => capability_directories(other, "capability_directories")?,
                };
            }
            "desktop" => {
                definition.desktop = match &value {
                    Value::Null => None,
                    other => Some(template_desktop(other, "desktop")?),
                };
            }
            "network" => {
                definition.network = match &value {
                    Value::Null => TemplateNetwork::default(),
                    other => template_network(other, "network")?,
                };
            }
            "packages" => {
                definition.packages = match &value {
                    Value::Null => TemplatePackages::default(),
                    other => template_packages(other, "packages")?,
                };
            }
            "skills" => {
                definition.skills = match &value {
                    Value::Null => Vec::new(),
                    other => template_skills(other, "skills")?,
                };
            }
            "env" => reject_unsupported(&value, "env", "environment_values_unavailable")?,
            "setup_commands" => {
                reject_unsupported(&value, "setup_commands", "setup_commands_unavailable")?;
            }
            "files" => reject_unsupported(&value, "files", "files_unavailable")?,
            "plugins" => reject_unsupported(&value, "plugins", "plugins_unavailable")?,
            other => return Err(unknown_field(other)),
        }
    }
    Ok(definition)
}

/// `POST /v1/agents/environments/templates/{id}` body: replace provided fields.
pub(crate) fn template_update(
    body: Option<Map<String, Value>>,
) -> Result<TemplatePatch, SwarmError> {
    let fields = body.unwrap_or_default();
    let mut patch = TemplatePatch::default();
    for (key, value) in fields {
        match key.as_str() {
            "name" => {
                patch.name = match &value {
                    Value::Null => UpdateField::Clear,
                    other => name(other, "name")?.map_or(UpdateField::Clear, UpdateField::Set),
                };
            }
            "capability_directories" => {
                patch.capability_directories = match &value {
                    Value::Null => UpdateField::Clear,
                    other => {
                        UpdateField::Set(capability_directories(other, "capability_directories")?)
                    }
                };
            }
            // `null` disables the desktop (official update semantics).
            "desktop" => {
                patch.desktop = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(template_desktop(other, "desktop")?),
                };
            }
            "network" => {
                patch.network = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(template_network(other, "network")?),
                };
            }
            "packages" => {
                patch.packages = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(template_packages(other, "packages")?),
                };
            }
            "skills" => {
                patch.skills = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(template_skills(other, "skills")?),
                };
            }
            "env" => reject_unsupported(&value, "env", "environment_values_unavailable")?,
            "setup_commands" => {
                reject_unsupported(&value, "setup_commands", "setup_commands_unavailable")?;
            }
            "files" => reject_unsupported(&value, "files", "files_unavailable")?,
            "plugins" => reject_unsupported(&value, "plugins", "plugins_unavailable")?,
            other => return Err(unknown_field(other)),
        }
    }
    Ok(patch)
}

/// `GET /v1/agents/environments/templates` window (max 100).
pub(crate) fn templates_window(uri: &axum::http::Uri) -> Result<ResourceWindow, SwarmError> {
    resource_window(uri, MAX_RESOURCE_LIMIT)
}

// Keep the shared body reader reachable through this module's parser surface.
pub(crate) use super::agent_request::read_object;
