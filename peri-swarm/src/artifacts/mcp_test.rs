//! Artifact MCP token unit tests: derivation, roundtrip, tampering, expiry,
//! canonical shape and redaction.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use super::*;
use crate::config::DeploymentApiKey;

const SECRET: &str = "0123456789abcdef0123456789abcdef";
const OTHER_SECRET: &str = "fedcba9876543210fedcba9876543210";
const NOW: i64 = 1_700_000_000;

fn mcp_key(secret: &str) -> ArtifactMcpKey {
    DeploymentApiKey::new(secret)
        .expect("valid deployment key")
        .artifact_mcp_key()
}

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

#[test]
fn minted_token_round_trips_and_carries_the_session_id() {
    let key = mcp_key(SECRET);
    let token = key.mint_at(&id("agent-a"), "root-a", NOW);
    let parts: Vec<&str> = token.as_str().split('.').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0], "v1");
    let payload_json = URL_SAFE_NO_PAD.decode(parts[1]).expect("payload base64");
    let payload: serde_json::Value = serde_json::from_slice(&payload_json).expect("payload json");
    assert_eq!(
        payload,
        serde_json::json!({
            "v": 1,
            "sid": "agent-a", "root": "root-a",
            "iat": NOW,
            "exp": NOW + TOKEN_TTL_SECS,
            "scope": "artifact:write",
        })
    );
    let claims = key.verify_at(token.as_str(), NOW + 1).expect("verify");
    assert_eq!(claims.logical_id, id("agent-a"));
    assert_eq!(claims.root_session_id, "root-a");
    assert_eq!(claims.issued_at, NOW);
    assert_eq!(claims.expires_at, NOW + TOKEN_TTL_SECS);
    assert_eq!(TOKEN_TTL_SECS, 604_800);
}

#[test]
fn tokens_for_other_sessions_or_deployments_do_not_verify() {
    let key = mcp_key(SECRET);
    let token = key.mint_at(&id("agent-a"), "root-a", NOW);
    assert_eq!(
        key.verify_at(token.as_str(), NOW)
            .expect("same key verifies")
            .logical_id,
        id("agent-a")
    );
    let other = mcp_key(OTHER_SECRET);
    assert_eq!(
        other.verify_at(token.as_str(), NOW),
        Err(ArtifactTokenError::InvalidSignature)
    );
    // A token signed by another key for the same session is still rejected.
    let forged = other.mint_at(&id("agent-a"), "root-a", NOW);
    assert_eq!(
        key.verify_at(forged.as_str(), NOW),
        Err(ArtifactTokenError::InvalidSignature)
    );
    // Determinism: the same deployment key and session reuse the MAC key.
    assert_eq!(
        key.mint_at(&id("agent-a"), "root-a", NOW).as_str(),
        mcp_key(SECRET)
            .mint_at(&id("agent-a"), "root-a", NOW)
            .as_str()
    );
}

#[test]
fn tampering_with_any_segment_is_rejected() {
    let key = mcp_key(SECRET);
    let token = key.mint_at(&id("agent-a"), "root-a", NOW);
    let parts: Vec<&str> = token.as_str().split('.').collect();

    // Version segment.
    let wrong_version = format!("v2.{}.{}", parts[1], parts[2]);
    assert_eq!(
        key.verify_at(&wrong_version, NOW),
        Err(ArtifactTokenError::Malformed)
    );

    // Payload segment: re-encode with another session id without re-signing.
    let other_payload = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&TokenPayload {
            v: 1,
            sid: "agent-b".to_owned(),
            root: "root-a".to_owned(),
            iat: NOW,
            exp: NOW + TOKEN_TTL_SECS,
            scope: TOKEN_SCOPE.to_owned(),
        })
        .expect("payload"),
    );
    let payload_tampered = format!("v1.{other_payload}.{}", parts[2]);
    assert_eq!(
        key.verify_at(&payload_tampered, NOW),
        Err(ArtifactTokenError::InvalidSignature)
    );

    // Signature segment.
    let mut signature = parts[2].as_bytes().to_vec();
    let first = signature.first_mut().expect("signature");
    *first = if *first == b'A' { b'B' } else { b'A' };
    let signature_tampered = format!(
        "v1.{}.{}",
        parts[1],
        String::from_utf8(signature).expect("ascii")
    );
    assert_eq!(
        key.verify_at(&signature_tampered, NOW),
        Err(ArtifactTokenError::InvalidSignature)
    );

    // Appending data creates a fourth segment.
    let extra = format!("{}.extra", token.as_str());
    assert_eq!(
        key.verify_at(&extra, NOW),
        Err(ArtifactTokenError::Malformed)
    );
}

#[test]
fn syntactically_invalid_or_oversized_tokens_are_rejected() {
    let key = mcp_key(SECRET);
    let cases = [
        String::new(),
        "v1".to_owned(),
        "v1.payload".to_owned(),
        "v1..sig".to_owned(),
        "v1.payload.".to_owned(),
        "v1.!!!.sig".to_owned(),
        "v1.payload.!!!".to_owned(),
        format!("v1.{}.{}", "A".repeat(43), "A".repeat(43)),
        format!(
            "v1.{}.{}",
            URL_SAFE_NO_PAD.encode(b"not-json"),
            "A".repeat(43)
        ),
        "a".repeat(MAX_TOKEN_BYTES + 1),
        // Canonical base64 with padding is not the minted shape.
        format!("v1.{}=.AAAA", "A".repeat(43)),
    ];
    for token in cases {
        assert!(
            matches!(
                key.verify_at(&token, NOW),
                Err(ArtifactTokenError::Malformed | ArtifactTokenError::InvalidSignature)
            ),
            "unexpected result for {token:?}"
        );
    }
}

#[test]
fn tampered_payload_with_valid_mac_still_needs_the_expected_shape() {
    let key = mcp_key(SECRET);
    let signed = |payload: serde_json::Value| {
        let payload_b64 = URL_SAFE_NO_PAD.encode(payload.to_string());
        let signature = key.sign_payload_b64(&payload_b64);
        format!("v1.{payload_b64}.{signature}")
    };

    let unbound = signed(serde_json::json!({
        "v": 1, "sid": "agent-a", "iat": NOW, "exp": NOW + TOKEN_TTL_SECS, "scope": TOKEN_SCOPE,
    }));
    assert_eq!(
        key.verify_at(&unbound, NOW),
        Err(ArtifactTokenError::Malformed)
    );

    let wrong_version = signed(serde_json::json!({
        "v": 2, "sid": "agent-a", "root": "root-a", "iat": NOW, "exp": NOW + TOKEN_TTL_SECS, "scope": TOKEN_SCOPE,
    }));
    assert_eq!(
        key.verify_at(&wrong_version, NOW),
        Err(ArtifactTokenError::Malformed)
    );

    let wrong_scope = signed(serde_json::json!({
        "v": 1, "sid": "agent-a", "root": "root-a", "iat": NOW, "exp": NOW + TOKEN_TTL_SECS, "scope": "artifact:read",
    }));
    assert_eq!(
        key.verify_at(&wrong_scope, NOW),
        Err(ArtifactTokenError::Malformed)
    );

    let bad_sid = signed(serde_json::json!({
        "v": 1, "sid": "../escape", "root": "root-a", "iat": NOW, "exp": NOW + TOKEN_TTL_SECS, "scope": TOKEN_SCOPE,
    }));
    assert_eq!(
        key.verify_at(&bad_sid, NOW),
        Err(ArtifactTokenError::Malformed)
    );

    // Unknown fields are refused even with a valid MAC.
    let unknown_field = signed(serde_json::json!({
        "v": 1,
        "sid": "agent-a", "root": "root-a",
        "iat": NOW,
        "exp": NOW + TOKEN_TTL_SECS,
        "scope": TOKEN_SCOPE,
        "session_id": "other",
    }));
    assert_eq!(
        key.verify_at(&unknown_field, NOW),
        Err(ArtifactTokenError::Malformed)
    );
}

#[test]
fn expiry_and_future_issue_times_are_enforced() {
    let key = mcp_key(SECRET);

    let expired = key.mint_at(&id("agent-a"), "root-a", NOW - TOKEN_TTL_SECS);
    assert_eq!(
        key.verify_at(expired.as_str(), NOW),
        Err(ArtifactTokenError::Expired)
    );
    let still_valid = key.mint_at(&id("agent-a"), "root-a", NOW - TOKEN_TTL_SECS + 1);
    assert!(key.verify_at(still_valid.as_str(), NOW).is_ok());

    let future = key.mint_at(&id("agent-a"), "root-a", NOW + CLOCK_SKEW_SECS + 1);
    assert_eq!(
        key.verify_at(future.as_str(), NOW),
        Err(ArtifactTokenError::NotYetValid)
    );
    let within_skew = key.mint_at(&id("agent-a"), "root-a", NOW + CLOCK_SKEW_SECS);
    assert!(key.verify_at(within_skew.as_str(), NOW).is_ok());
}

#[test]
fn debug_output_never_prints_keys_or_tokens() {
    let key = mcp_key(SECRET);
    let token = key.mint_at(&id("agent-a"), "root-a", NOW);
    let key_debug = format!("{key:?}");
    let token_debug = format!("{token:?}");
    assert_eq!(key_debug, "ArtifactMcpKey(<redacted>)");
    assert_eq!(token_debug, "ArtifactMcpToken(<redacted>)");
    assert!(!key_debug.contains(SECRET));
    assert!(!token_debug.contains(token.as_str()));
    assert!(!token_debug.contains("agent-a"));
    assert_eq!(token.clone().into_string(), token.as_str());
}

#[test]
fn the_deployment_api_key_is_not_accepted_as_an_artifact_token() {
    let key = mcp_key(SECRET);
    let deployment_key = DeploymentApiKey::new(SECRET).expect("key");
    assert!(deployment_key.verify(SECRET));
    assert_eq!(
        key.verify_at(SECRET, NOW),
        Err(ArtifactTokenError::Malformed)
    );
    let embedded = format!("Bearer.{SECRET}.{}", "A".repeat(43));
    assert!(key.verify_at(&embedded, NOW).is_err());
}
