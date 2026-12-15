//! OpenAPI request and page schemas for the Vault REST surface.
//!
//! These types exist only for the generated OpenAPI document. Request parsing
//! and validation stay in `http::vault_request`; the field shapes here mirror
//! that parser and the public response projections.

use std::collections::BTreeMap;

use utoipa::ToSchema;

use crate::vaults::model::{Vault, VaultCredential};

/// Request body of `POST /v1/vaults`; an empty body is treated as `{}`.
///
/// Unknown top-level fields are rejected with `400 unknown_field`.
#[derive(ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VaultCreateRequest {
    /// Vault name (trimmed 1..=256 bytes, no NUL).
    ///
    /// Omitted or `null` creates an unnamed vault.
    pub name: Option<String>,
    /// Metadata map (at most 16 pairs; keys 1..=64 chars, values <=512 chars, no NUL).
    ///
    /// Omitted defaults to `{}`; `null` is rejected with `400 invalid_input`.
    #[schema(required = false)]
    pub metadata: BTreeMap<String, String>,
}

/// Request body of `POST /v1/vaults/{vault_id}`; an empty body is a no-op.
///
/// Unknown top-level fields are rejected with `400 unknown_field`.
#[derive(ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VaultUpdateRequest {
    /// Omitted keeps the current name; `null` clears it; a string replaces it
    /// (trimmed 1..=256 bytes, no NUL).
    pub name: Option<String>,
    /// Omitted keeps the current metadata; an object replaces it; `{}` clears it.
    ///
    /// `null` is rejected with `400 invalid_input`; at most 16 pairs, keys 1..=64
    /// chars, values <=512 chars, no NUL.
    #[schema(required = false)]
    pub metadata: BTreeMap<String, String>,
}

/// Request body of `POST /v1/vaults/{vault_id}/credentials`.
///
/// An empty body is rejected with `400 invalid_input`; unknown top-level fields
/// are rejected with `400 unknown_field`.
#[derive(ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CredentialCreateRequest {
    /// Credential name (trimmed 1..=256 bytes, no NUL).
    pub name: String,
    /// Metadata map (at most 16 pairs; keys 1..=64 chars, values <=512 chars, no NUL).
    ///
    /// Omitted defaults to `{}`; `null` is rejected with `400 invalid_input`.
    #[schema(required = false)]
    pub metadata: BTreeMap<String, String>,
    /// Auth payload; the secret value is write-only.
    pub auth: CredentialAuthInput,
}

/// Request body of `POST /v1/vaults/{vault_id}/credentials/{credential_id}`.
///
/// Both fields are optional (`{}` is a valid no-op update), but an empty body is
/// rejected with `400 invalid_input`. Top-level `name`, `vault_id`, and unknown
/// fields are rejected with `400 unknown_field`.
#[derive(ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CredentialUpdateRequest {
    /// Omitted keeps metadata; an object replaces it; `{}` clears it.
    ///
    /// `null` is rejected with `400 invalid_input`; at most 16 pairs, keys 1..=64
    /// chars, values <=512 chars, no NUL.
    #[schema(required = false)]
    pub metadata: BTreeMap<String, String>,
    /// Optional secret rotation payload; omitted keeps the existing secret.
    #[schema(required = false)]
    pub auth: CredentialAuthRotateInput,
}

/// Implemented credential auth type.
#[derive(ToSchema)]
pub enum CredentialAuthType {
    /// Only `environment_variable` auth is implemented.
    #[serde(rename = "environment_variable")]
    EnvironmentVariable,
}

/// Auth payload for `POST /v1/vaults/{vault_id}/credentials`.
///
/// Only `type = "environment_variable"` is implemented. `static_bearer` and
/// `mcp_oauth` are rejected with `422 unsupported_credential_auth`; any other or
/// missing `type` is rejected with `400 invalid_input`. Unknown keys are rejected
/// with `400 unknown_field`.
#[derive(ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CredentialAuthInput {
    /// Discriminator; only `environment_variable` is accepted.
    #[serde(rename = "type")]
    pub kind: CredentialAuthType,
    /// Environment variable name (max 128 bytes; ASCII letter or `_` first, then
    /// letters/digits/`_`; reserved prefixes and names are rejected).
    pub secret_name: String,
    /// Secret value (non-empty, <=8192 printable ASCII bytes, no leading/trailing space).
    #[schema(write_only)]
    pub secret_value: String,
    /// Outbound network policy for the credential.
    pub networking: NetworkingInput,
}

/// Networking policy for an environment-variable credential.
///
/// `limited` requires `allowed_hosts`; `unrestricted` must omit it. Unknown keys
/// are rejected with `400 unknown_field`.
#[derive(ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NetworkingInput {
    /// Only listed hosts are allowed.
    Limited {
        /// 1..=16 hosts (ASCII, normalized to lowercase, sorted and deduplicated).
        #[schema(min_items = 1, max_items = 16)]
        allowed_hosts: Vec<String>,
    },
    /// Any host is allowed.
    Unrestricted,
}

/// Secret rotation payload for
/// `POST /v1/vaults/{vault_id}/credentials/{credential_id}`.
///
/// Only `type` and `secret_value` are accepted; `secret_name`, `networking`, or
/// any other key is rejected with `400 unknown_field`. `static_bearer` and
/// `mcp_oauth` are rejected with `422 unsupported_credential_auth`; any other or
/// missing `type` is rejected with `400 invalid_input`.
#[derive(ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CredentialAuthRotateInput {
    /// Discriminator; only `environment_variable` is accepted.
    #[serde(rename = "type")]
    pub kind: CredentialAuthType,
    /// Replacement secret value (non-empty, <=8192 printable ASCII bytes, no
    /// leading/trailing space).
    #[schema(write_only)]
    pub secret_value: String,
}

/// Marker value of `VaultDeleted.object`.
#[derive(ToSchema)]
pub enum VaultDeletedObject {
    /// Always `vault.deleted`.
    #[serde(rename = "vault.deleted")]
    Deleted,
}

/// Response body of `DELETE /v1/vaults/{vault_id}`.
#[derive(ToSchema)]
pub struct VaultDeleted {
    /// Deleted vault id.
    pub id: String,
    /// Always `true`.
    pub deleted: bool,
    /// Always `vault.deleted`.
    pub object: VaultDeletedObject,
}

/// Marker value of `CredentialDeleted.object`.
#[derive(ToSchema)]
pub enum CredentialDeletedObject {
    /// Always `vault.credential.deleted`.
    #[serde(rename = "vault.credential.deleted")]
    Deleted,
}

/// Response body of
/// `DELETE /v1/vaults/{vault_id}/credentials/{credential_id}`.
#[derive(ToSchema)]
pub struct CredentialDeleted {
    /// Deleted credential id.
    pub id: String,
    /// Always `true`.
    pub deleted: bool,
    /// Always `vault.credential.deleted`.
    pub object: CredentialDeletedObject,
}

/// Marker value of the list `object` field.
#[derive(ToSchema)]
pub enum ListObject {
    /// Always `list`.
    #[serde(rename = "list")]
    List,
}

/// ID-cursor page of vaults.
#[derive(ToSchema)]
pub struct VaultPage {
    /// Always `list`.
    pub object: ListObject,
    /// Vaults in this page.
    pub data: Vec<Vault>,
    /// First item id in `data`, or `null` for an empty page.
    #[schema(required = true)]
    pub first_id: Option<String>,
    /// Last item id in `data`, or `null` for an empty page.
    #[schema(required = true)]
    pub last_id: Option<String>,
    /// Whether another page exists after this one.
    pub has_more: bool,
}

/// ID-cursor page of vault credentials (never includes secret values).
#[derive(ToSchema)]
pub struct CredentialPage {
    /// Always `list`.
    pub object: ListObject,
    /// Credentials in this page.
    pub data: Vec<VaultCredential>,
    /// First item id in `data`, or `null` for an empty page.
    #[schema(required = true)]
    pub first_id: Option<String>,
    /// Last item id in `data`, or `null` for an empty page.
    #[schema(required = true)]
    pub last_id: Option<String>,
    /// Whether another page exists after this one.
    pub has_more: bool,
}
