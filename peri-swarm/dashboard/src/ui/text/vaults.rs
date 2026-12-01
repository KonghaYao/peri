//! Vaults page wording.
//!
//! The page is read-only: every string here describes the public projection the
//! gateway returns. No string can carry a secret value.

use crate::api::{CredentialAuth, Networking, Vault, VaultCredential};

use super::{relative_time, DASH};

/// Vaults page title.
pub const VAULTS_TITLE: &str = "Vaults";

/// Read-only scope line shown next to the title.
pub const VAULTS_READ_ONLY: &str = "Read-only · no create, delete, rotate or reveal";

/// Loading label before the first vault page arrives.
pub const LOADING_VAULTS: &str = "Loading vaults…";

/// Loading label before the first credential page arrives.
pub const LOADING_CREDENTIALS: &str = "Loading credentials…";

/// Empty vault list.
pub const EMPTY_VAULTS: &str = "No vaults in this deployment.";

/// Empty vault list hint.
pub const EMPTY_VAULTS_HINT: &str =
    "Vaults are created through the gateway REST API; this client never writes.";

/// Empty credential list.
pub const EMPTY_CREDENTIALS: &str = "No credentials in this vault.";

/// Hint under an empty credential list.
pub const EMPTY_CREDENTIALS_HINT: &str =
    "Credential values are never returned by the API; only public auth fields are shown.";

/// Vault list table headers.
pub const VAULT_COL_NAME: &str = "Name";
/// Vault list table header.
pub const VAULT_COL_ID: &str = "Vault ID";
/// Vault list table header.
pub const VAULT_COL_CREATED: &str = "Created";
/// Vault list table header.
pub const VAULT_COL_METADATA: &str = "Metadata";

/// Credential table headers.
pub const CREDENTIAL_COL_NAME: &str = "Name";
/// Credential table header.
pub const CREDENTIAL_COL_ID: &str = "Credential ID";
/// Credential table header.
pub const CREDENTIAL_COL_SECRET: &str = "Secret name";
/// Credential table header.
pub const CREDENTIAL_COL_NETWORKING: &str = "Networking";
/// Credential table header.
pub const CREDENTIAL_COL_UPDATED: &str = "Updated";

/// Detail labels.
pub const DETAIL_VAULT: &str = "Vault";
/// Detail label for the vault id.
pub const DETAIL_VAULT_ID: &str = "Vault ID";
/// Detail label for the creation time.
pub const DETAIL_CREATED: &str = "Created";
/// Detail label for metadata.
pub const DETAIL_METADATA: &str = "Metadata";
/// Detail section heading for credentials.
pub const DETAIL_CREDENTIALS: &str = "Credentials";
/// Detail label for the selected credential.
pub const DETAIL_CREDENTIAL: &str = "Credential";
/// Detail label for the credential id.
pub const DETAIL_CREDENTIAL_ID: &str = "Credential ID";
/// Detail label for the auth type.
pub const DETAIL_AUTH_TYPE: &str = "Auth type";
/// Detail label for the environment variable name.
pub const DETAIL_SECRET_NAME: &str = "Secret name";
/// Detail label for the networking mode.
pub const DETAIL_NETWORKING: &str = "Networking";
/// Detail label for the exact-host allowlist.
pub const DETAIL_ALLOWED_HOSTS: &str = "Allowed hosts";
/// Detail label for the last update.
pub const DETAIL_UPDATED: &str = "Updated";

/// Name cell, or a stable placeholder when the vault is unnamed.
#[must_use]
pub fn vault_name(vault: &Vault) -> String {
    vault
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "(unnamed)".to_owned())
}

/// Metadata as a stable `key=value, …` cell; `—` when empty.
#[must_use]
pub fn metadata_label(metadata: &std::collections::BTreeMap<String, String>) -> String {
    if metadata.is_empty() {
        return DASH.to_owned();
    }
    metadata
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Relative creation time.
#[must_use]
pub fn created_label(created_at: i64, now_unix: i64) -> String {
    relative_time(created_at, now_unix)
}

/// Auth type as projected by the gateway.
#[must_use]
pub fn auth_type(auth: &CredentialAuth) -> &'static str {
    match auth {
        CredentialAuth::EnvironmentVariable { .. } => "environment_variable",
    }
}

/// Environment variable name carried by the credential.
#[must_use]
pub fn secret_name(auth: &CredentialAuth) -> &str {
    match auth {
        CredentialAuth::EnvironmentVariable { secret_name, .. } => secret_name,
    }
}

/// Networking mode with its exact-host list.
#[must_use]
pub fn networking_label(networking: &Networking) -> String {
    match networking {
        Networking::Limited { allowed_hosts } => {
            format!("limited: {}", allowed_hosts.join(", "))
        }
        Networking::Unrestricted => "unrestricted".to_owned(),
    }
}

/// Credential networking cell.
#[must_use]
pub fn credential_networking(credential: &VaultCredential) -> String {
    match &credential.auth {
        CredentialAuth::EnvironmentVariable { networking, .. } => networking_label(networking),
    }
}

/// Credential secret-name cell.
#[must_use]
pub fn credential_secret_name(credential: &VaultCredential) -> &str {
    secret_name(&credential.auth)
}

/// Credential updated cell.
#[must_use]
pub fn credential_updated(credential: &VaultCredential, now_unix: i64) -> String {
    relative_time(credential.updated_at, now_unix)
}

/// Footer scope note for the list view.
#[must_use]
pub fn vaults_scope(page: usize, loaded: usize) -> String {
    format!(
        "Source gateway vaults · page {} · {} shown · read-only",
        page.saturating_add(1),
        loaded
    )
}

/// Footer scope note for the detail view.
#[must_use]
pub fn credentials_scope(vault: &Vault, page: usize, loaded: usize) -> String {
    format!(
        "Vault {} · page {} · {} credentials shown · read-only",
        vault.id,
        page.saturating_add(1),
        loaded
    )
}
