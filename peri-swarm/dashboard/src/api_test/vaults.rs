use serde_json::json;

use crate::api::{
    CredentialAuth, HttpSwarmApi, Networking, SwarmApi, BETA_HEADER, BETA_VALUE, CONTRACT_VERSION,
    EXPECT_HEADER, MAX_VAULT_PAGE_LIMIT,
};

use super::{client, header_value, request_line, spawn_gateway, MockResponse, AUTH_HEADER, KEY};

#[tokio::test]
async fn vault_lists_request_the_beta_projection_without_any_secret_material() {
    let gateway = spawn_gateway(vec![
        MockResponse::json(
            200,
            json!({
                "object": "list",
                "data": [{
                    "id": "vault_a",
                    "object": "vault",
                    "created_at": 1767225600,
                    "name": "Team A",
                    "metadata": { "team": "platform" }
                }],
                "first_id": "vault_a",
                "last_id": "vault_a",
                "has_more": true
            }),
        ),
        MockResponse::json(
            200,
            json!({
                "object": "list",
                "data": [{
                    "id": "cred_a",
                    "object": "vault.credential",
                    "vault_id": "vault_a",
                    "created_at": 1767225700,
                    "updated_at": 1767225800,
                    "name": "search",
                    "metadata": {},
                    "auth": {
                        "type": "environment_variable",
                        "secret_name": "SEARCH_TOKEN",
                        "networking": {
                            "type": "limited",
                            "allowed_hosts": ["api.example.invalid"]
                        }
                    },
                    "secret_value": "SUPER_SECRET_MATERIAL"
                }],
                "first_id": "cred_a",
                "last_id": "cred_a",
                "has_more": false
            }),
        ),
    ]);
    let api = client(gateway.url());

    let vaults = api
        .list_vaults(20, Some("vault_z"))
        .await
        .expect("list vaults");
    assert_eq!(vaults.data.len(), 1);
    assert_eq!(vaults.data[0].id, "vault_a");
    assert_eq!(vaults.data[0].name.as_deref(), Some("Team A"));
    assert_eq!(vaults.data[0].created_at, 1_767_225_600);
    assert_eq!(vaults.last_id.as_deref(), Some("vault_a"));
    assert!(vaults.has_more);

    let credentials = api
        .list_vault_credentials("vault_a", 20, None)
        .await
        .expect("list credentials");
    assert_eq!(credentials.data.len(), 1);
    let credential = &credentials.data[0];
    assert_eq!(credential.id, "cred_a");
    assert_eq!(credential.vault_id, "vault_a");
    assert_eq!(credential.name, "search");
    assert_eq!(credential.created_at, 1_767_225_700);
    assert_eq!(credential.updated_at, 1_767_225_800);
    match &credential.auth {
        CredentialAuth::EnvironmentVariable {
            secret_name,
            networking,
        } => {
            assert_eq!(secret_name, "SEARCH_TOKEN");
            assert_eq!(
                networking,
                &Networking::Limited {
                    allowed_hosts: vec!["api.example.invalid".to_owned()],
                }
            );
        }
    }
    assert!(
        !format!("{credential:?}").contains("SUPER_SECRET_MATERIAL"),
        "the read-only projection never retains secret values"
    );
    assert!(!credentials.has_more);

    let requests = gateway.finish();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        request_line(&requests[0]),
        "GET /v1/vaults?limit=20&order=desc&after=vault_z HTTP/1.1"
    );
    assert_eq!(
        request_line(&requests[1]),
        "GET /v1/vaults/vault_a/credentials?limit=20&order=desc HTTP/1.1"
    );
    for request in &requests {
        assert_eq!(header_value(request, "authorization"), Some(AUTH_HEADER));
        assert_eq!(header_value(request, EXPECT_HEADER), Some(CONTRACT_VERSION));
        assert_eq!(header_value(request, BETA_HEADER), Some(BETA_VALUE));
    }
}

#[tokio::test]
async fn vault_pages_validate_the_limit_before_sending() {
    let api = HttpSwarmApi::new("http://127.0.0.1:9", KEY).expect("client");
    for error in [
        api.list_vaults(0, None).await.expect_err("zero limit"),
        api.list_vaults(MAX_VAULT_PAGE_LIMIT + 1, None)
            .await
            .expect_err("over-limit"),
        api.list_vault_credentials("vault_a", 0, None)
            .await
            .expect_err("zero limit"),
    ] {
        assert!(error.message().contains("limit"));
    }
}
