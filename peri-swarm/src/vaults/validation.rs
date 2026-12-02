use std::net::Ipv4Addr;

use serde_json::Value;
use url::Host;
use uuid::{Uuid, Variant};

use crate::config::is_env_var_name;
use crate::domain::{MAX_METADATA_KEY_CHARS, MAX_METADATA_PAIRS, MAX_METADATA_VALUE_CHARS};

use super::limits::*;
use super::model::{Metadata, Mount, Networking};
use super::VaultError;

pub fn name(value: &str) -> Result<String, VaultError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_NAME_BYTES || value.contains('\0') {
        return Err(VaultError::Invalid("name"));
    }
    Ok(value.to_owned())
}

pub fn metadata(value: Value) -> Result<Metadata, VaultError> {
    let Value::Object(fields) = value else {
        return Err(VaultError::Invalid("metadata"));
    };
    let mut result = Metadata::new();
    for (key, value) in fields {
        let Value::String(value) = value else {
            return Err(VaultError::Invalid("metadata"));
        };
        result.insert(key, value);
    }
    metadata_fields(&result)?;
    Ok(result)
}

pub(crate) fn metadata_fields(fields: &Metadata) -> Result<(), VaultError> {
    if fields.len() > MAX_METADATA_PAIRS
        || fields.iter().any(|(key, value)| {
            key.is_empty()
                || key.chars().count() > MAX_METADATA_KEY_CHARS
                || key.contains('\0')
                || value.chars().count() > MAX_METADATA_VALUE_CHARS
                || value.contains('\0')
        })
    {
        return Err(VaultError::Invalid("metadata"));
    }
    Ok(())
}

/// Vault identities share the Swarm resource-id format.
pub(crate) use crate::domain::resource_id::issue_id;

pub fn vault_id(value: &str) -> Result<(), VaultError> {
    id(value, "vault_", "vault_id")
}

pub fn credential_id(value: &str) -> Result<(), VaultError> {
    id(value, "cred_", "credential_id")
}

fn id(value: &str, prefix: &str, field: &'static str) -> Result<(), VaultError> {
    let valid = value.strip_prefix(prefix).is_some_and(|suffix| {
        Uuid::parse_str(suffix).is_ok_and(|id| {
            id.get_version_num() == 7
                && id.get_variant() == Variant::RFC4122
                && id.to_string() == suffix
        })
    });
    if !valid {
        return Err(VaultError::Invalid(field));
    }
    Ok(())
}

pub fn secret_name(value: &str) -> Result<(), VaultError> {
    if value.len() > MAX_SECRET_NAME_BYTES || !is_env_var_name(value) || reserved_name(value) {
        return Err(VaultError::Invalid("auth.secret_name"));
    }
    Ok(())
}

fn reserved_name(value: &str) -> bool {
    let upper = value.to_ascii_uppercase();
    [
        "CODEX_",
        "PERI_",
        "LD_",
        "DYLD_",
        "BASH_FUNC_",
        "SRT_",
        "NODE_",
        "BUN_",
    ]
    .iter()
    .any(|prefix| upper.starts_with(prefix))
        || matches!(
            upper.as_str(),
            "HTTP_PROXY"
                | "HTTPS_PROXY"
                | "ALL_PROXY"
                | "NO_PROXY"
                | "FTP_PROXY"
                | "SSL_CERT_FILE"
                | "SSL_CERT_DIR"
                | "CURL_CA_BUNDLE"
                | "REQUESTS_CA_BUNDLE"
                | "PIP_CERT"
                | "GIT_SSL_CAINFO"
                | "AWS_CA_BUNDLE"
                | "CARGO_HTTP_CAINFO"
                | "DENO_CERT"
                | "CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE"
                | "NIX_SSL_CERT_FILE"
                | "PATH"
                | "HOME"
                | "TMPDIR"
                | "TMP"
                | "TEMP"
                | "PWD"
                | "OLDPWD"
                | "SHELL"
                | "ENV"
                | "BASH_ENV"
                | "IFS"
                | "SHELLOPTS"
                | "BASHOPTS"
                | "CDPATH"
                | "ZDOTDIR"
                | "PYTHONPATH"
                | "PYTHONHOME"
                | "RUBYOPT"
                | "RUBYLIB"
                | "PERL5OPT"
                | "PERL5LIB"
                | "JAVA_TOOL_OPTIONS"
                | "JDK_JAVA_OPTIONS"
                | "_JAVA_OPTIONS"
                | "GCONV_PATH"
                | "GIT_CONFIG"
                | "GIT_CONFIG_COUNT"
                | "GIT_SSH"
                | "GIT_SSH_COMMAND"
                | "__PROTO__"
                | "CONSTRUCTOR"
                | "PROTOTYPE"
        )
}

pub(crate) fn secret_value(value: &[u8]) -> Result<(), VaultError> {
    if value.is_empty()
        || value.len() > MAX_SECRET_BYTES
        || value.first() == Some(&b' ')
        || value.last() == Some(&b' ')
        || !value.iter().all(|byte| (b' '..=b'~').contains(byte))
    {
        return Err(VaultError::Invalid("auth.secret_value"));
    }
    Ok(())
}

pub fn networking(value: Networking) -> Result<Networking, VaultError> {
    match value {
        Networking::Limited { allowed_hosts } => Ok(Networking::Limited {
            allowed_hosts: hosts(
                allowed_hosts,
                MAX_ALLOWED_HOSTS,
                "auth.networking.allowed_hosts",
            )?,
        }),
        Networking::Unrestricted => Ok(Networking::Unrestricted),
    }
}

pub fn allowed_domains(value: Vec<String>) -> Result<Vec<String>, VaultError> {
    hosts(
        value,
        MAX_ALLOWED_DOMAINS,
        "environment.network.allowed_domains",
    )
}

/// `restricted_domains` 只能来自显式的 `restricted` 请求；缺省网络传 `None`。
/// 本函数只做无密预检，不判断部署批准或 SRT 可达性。
pub fn validate_mount_network(
    networking: &Networking,
    restricted_domains: Option<&[String]>,
) -> Result<(), VaultError> {
    if let Some(domains) = restricted_domains {
        allowed_domains(domains.to_vec())?;
    } else if matches!(networking, Networking::Unrestricted) {
        return Err(VaultError::Invalid("environment.network.allowed_domains"));
    }
    Ok(())
}

fn hosts(
    mut entries: Vec<String>,
    max: usize,
    field: &'static str,
) -> Result<Vec<String>, VaultError> {
    if entries.is_empty() || entries.len() > max || !entries.iter().all(|entry| is_host(entry)) {
        return Err(VaultError::Invalid(field));
    }
    for entry in &mut entries {
        entry.make_ascii_lowercase();
    }
    entries.sort_unstable();
    if entries.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(VaultError::Invalid(field));
    }
    Ok(entries)
}

fn is_host(value: &str) -> bool {
    if value.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    value.len() <= 253
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        // 避免把非规范数字地址当 DNS 名；也拒绝无效的 IDNA A-label。
        && matches!(Host::parse(value), Ok(Host::Domain(_)))
}

pub fn mount_vault_ids(mut values: Vec<String>) -> Result<Vec<String>, VaultError> {
    if values.len() > MAX_MOUNT_VAULTS || values.iter().any(|value| vault_id(value).is_err()) {
        return Err(VaultError::Invalid("vault_ids"));
    }
    values.sort_unstable();
    if values.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(VaultError::Invalid("vault_ids"));
    }
    Ok(values)
}

pub(crate) fn mount(value: &Mount) -> Result<(), VaultError> {
    if value.logical_id.is_empty() || value.logical_id.contains('\0') || value.generation < 1 {
        return Err(VaultError::SnapshotUnavailable);
    }
    if mount_vault_ids(value.vault_ids.clone())? != value.vault_ids {
        return Err(VaultError::Invalid("vault_ids"));
    }
    if let Some(domains) = &value.allowed_domains {
        if allowed_domains(domains.clone())? != *domains {
            return Err(VaultError::Invalid("environment.network.allowed_domains"));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "validation_test.rs"]
mod tests;
