//! Internal artifact MCP constants and per-session bearer tokens.
//!
//! The ACP host calls one internal, stateless MCP endpoint
//! (`POST /v1/internal/artifacts/mcp`) with a short-lived token bound to a
//! single session. The MAC key is derived from the deployment API key with a
//! dedicated domain label, so the deployment key itself (or a token minted for
//! another deployment) can never verify as an artifact token. Neither the
//! derived key nor a minted token is rendered by `Debug`.

use std::fmt;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::hmac;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::domain::official::unix_now;
use crate::domain::LogicalId;

/// MCP server name the ACP host registers for this endpoint.
pub const SERVER_CONFIG_NAME: &str = "swarm_artifacts";
/// `serverInfo.name` reported by `server/discover` and `initialize`.
pub const SERVER_INFO_NAME: &str = "swarm-artifacts";
pub const SERVER_VERSION: &str = "1.0.0";
/// The only tool this internal server exposes.
pub const TOOL_NAME: &str = "upload_artifact";
/// Supported MCP protocol revision.
pub const PROTOCOL_VERSION: &str = "2026-07-28";
/// Internal HTTP route mounted on the root router without the deployment guard.
pub const ROUTE_PATH: &str = "/v1/internal/artifacts/mcp";
/// Artifact token lifetime: seven days.
pub const TOKEN_TTL_SECS: i64 = 604_800;

const MAX_TOKEN_BYTES: usize = 2048;
const CLOCK_SKEW_SECS: i64 = 300;
const TOKEN_VERSION: &str = "v1";
const TOKEN_SCOPE: &str = "artifact:write";
const TOKEN_PAYLOAD_VERSION: u8 = 1;
const KEY_DERIVATION_LABEL: &[u8] = b"peri-swarm/artifact-mcp-secret/v1";

/// Derived HMAC key for artifact MCP tokens. `Debug` never prints key bytes.
#[derive(Clone)]
pub struct ArtifactMcpKey {
    mac_key: Zeroizing<[u8; 32]>,
}

impl ArtifactMcpKey {
    /// Derive the token key from the deployment API key secret.
    pub(crate) fn derive_from_secret(secret: &[u8]) -> Self {
        let base = hmac::Key::new(hmac::HMAC_SHA256, secret);
        let derived = hmac::sign(&base, KEY_DERIVATION_LABEL);
        let mut mac_key = [0_u8; 32];
        mac_key.copy_from_slice(derived.as_ref());
        Self {
            mac_key: Zeroizing::new(mac_key),
        }
    }

    fn signing_key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &self.mac_key[..])
    }

    /// Mint a token for `logical_id`, valid for seven days from now.
    #[must_use]
    pub fn mint(&self, logical_id: &LogicalId, root_session_id: &str) -> ArtifactMcpToken {
        self.mint_at(logical_id, root_session_id, unix_now())
    }

    /// Mint a token at an explicit Unix second (for tests).
    #[must_use]
    pub fn mint_at(
        &self,
        logical_id: &LogicalId,
        root_session_id: &str,
        now: i64,
    ) -> ArtifactMcpToken {
        let payload = TokenPayload {
            v: TOKEN_PAYLOAD_VERSION,
            sid: logical_id.as_str().to_owned(),
            root: root_session_id.to_owned(),
            iat: now,
            exp: now.saturating_add(TOKEN_TTL_SECS),
            scope: TOKEN_SCOPE.to_owned(),
        };
        ArtifactMcpToken(self.seal(&payload), payload.exp)
    }

    fn seal(&self, payload: &TokenPayload) -> String {
        let payload_json = serde_json::to_vec(payload).expect("token payload is serializable");
        let payload_b64 = URL_SAFE_NO_PAD.encode(payload_json);
        let signature = self.sign_payload_b64(&payload_b64);
        format!("{TOKEN_VERSION}.{payload_b64}.{signature}")
    }

    fn sign_payload_b64(&self, payload_b64: &str) -> String {
        let signing_input = format!("{TOKEN_VERSION}.{payload_b64}");
        let tag = hmac::sign(&self.signing_key(), signing_input.as_bytes());
        URL_SAFE_NO_PAD.encode(tag.as_ref())
    }

    /// Verify a token at the current time.
    pub fn verify(&self, token: &str) -> Result<ArtifactMcpClaims, ArtifactTokenError> {
        self.verify_at(token, unix_now())
    }

    /// Verify a token at an explicit Unix second (for tests).
    pub fn verify_at(
        &self,
        token: &str,
        now: i64,
    ) -> Result<ArtifactMcpClaims, ArtifactTokenError> {
        if token.is_empty() || token.len() > MAX_TOKEN_BYTES {
            return Err(ArtifactTokenError::Malformed);
        }
        let mut parts = token.split('.');
        let (Some(version), Some(payload_b64), Some(signature_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(ArtifactTokenError::Malformed);
        };
        if version != TOKEN_VERSION || payload_b64.is_empty() || signature_b64.is_empty() {
            return Err(ArtifactTokenError::Malformed);
        }
        let signature = URL_SAFE_NO_PAD
            .decode(signature_b64)
            .map_err(|_| ArtifactTokenError::Malformed)?;
        if signature.len() != 32 || URL_SAFE_NO_PAD.encode(&signature) != signature_b64 {
            return Err(ArtifactTokenError::Malformed);
        }
        let signing_input = format!("{TOKEN_VERSION}.{payload_b64}");
        hmac::verify(&self.signing_key(), signing_input.as_bytes(), &signature)
            .map_err(|_| ArtifactTokenError::InvalidSignature)?;
        let payload_json = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| ArtifactTokenError::Malformed)?;
        if URL_SAFE_NO_PAD.encode(&payload_json) != payload_b64 {
            return Err(ArtifactTokenError::Malformed);
        }
        let payload: TokenPayload =
            serde_json::from_slice(&payload_json).map_err(|_| ArtifactTokenError::Malformed)?;
        if payload.root.is_empty()
            || payload.v != TOKEN_PAYLOAD_VERSION
            || payload.scope != TOKEN_SCOPE
        {
            return Err(ArtifactTokenError::Malformed);
        }
        let logical_id =
            LogicalId::parse(&payload.sid).map_err(|_| ArtifactTokenError::Malformed)?;
        if payload.exp <= now {
            return Err(ArtifactTokenError::Expired);
        }
        if payload.iat > now.saturating_add(CLOCK_SKEW_SECS) {
            return Err(ArtifactTokenError::NotYetValid);
        }
        Ok(ArtifactMcpClaims {
            logical_id,
            root_session_id: payload.root,
            issued_at: payload.iat,
            expires_at: payload.exp,
        })
    }
}

impl fmt::Debug for ArtifactMcpKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ArtifactMcpKey(<redacted>)")
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenPayload {
    v: u8,
    sid: String,
    root: String,
    iat: i64,
    exp: i64,
    scope: String,
}

/// One minted token. `Debug` never prints the token text.
#[derive(Clone, Eq, PartialEq)]
pub struct ArtifactMcpToken(String, i64);

impl ArtifactMcpToken {
    pub(crate) fn expires_at(&self) -> i64 {
        self.1
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Debug for ArtifactMcpToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ArtifactMcpToken(<redacted>)")
    }
}

/// Verified token claims. The session is always taken from the token, never
/// from request parameters.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArtifactMcpClaims {
    pub logical_id: LogicalId,
    pub root_session_id: String,
    pub issued_at: i64,
    pub expires_at: i64,
}

/// Verification failures. Every variant maps to the same HTTP `401` and
/// carries no token text.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ArtifactTokenError {
    #[error("malformed artifact token")]
    Malformed,
    #[error("artifact token signature is invalid")]
    InvalidSignature,
    #[error("artifact token has expired")]
    Expired,
    #[error("artifact token is not valid yet")]
    NotYetValid,
}

#[cfg(test)]
#[path = "mcp_test.rs"]
mod tests;
