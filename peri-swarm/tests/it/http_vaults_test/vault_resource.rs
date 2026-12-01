//! Vault 资源的投影、更新、分页和 ID 校验契约。

use std::collections::BTreeSet;

use axum::http::{Method, StatusCode};
use serde_json::{json, Value};

use super::{call, create_vault, data_ids, harness, id_of, keys};

#[tokio::test]
async fn vault_malformed_and_unknown_ids_are_distinguishable() {
    let harness = harness();
    let malformed = call(
        &harness.router,
        Method::GET,
        "/v1/vaults/vault_not-a-uuid",
        None,
    )
    .await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
    assert_eq!(malformed.error_code(), "invalid_input");
    assert_eq!(malformed.error_param(), Some("vault_id"));

    let unknown = call(
        &harness.router,
        Method::GET,
        "/v1/vaults/vault_00000000-0000-7000-8000-000000000000",
        None,
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.error_code(), "unknown_vault");
    assert_eq!(unknown.error_param(), Some("vault_id"));
    assert_eq!(unknown.error_type(), "invalid_request_error");
    assert_eq!(unknown.header("cache-control"), Some("no-store"));

    let nested = call(
        &harness.router,
        Method::GET,
        "/v1/vaults/vault_00000000-0000-7000-8000-000000000000/credentials/cred_00000000-0000-7000-8000-000000000000",
        None,
    )
    .await;
    assert_eq!(nested.status, StatusCode::NOT_FOUND);
    assert_eq!(nested.error_code(), "unknown_vault");
}

#[tokio::test]
async fn create_and_get_return_only_the_public_vault_projection() {
    let harness = harness();
    let created = call(&harness.router, Method::POST, "/v1/vaults", None).await;
    assert_eq!(created.status, StatusCode::CREATED);
    assert_eq!(created.header("x-peri-swarm-contract"), Some("1"));
    assert_eq!(created.header("cache-control"), Some("no-store"));
    let vault = created.json.clone();
    assert!(id_of(&vault).starts_with("vault_"));
    assert_eq!(vault["object"], json!("vault"));
    assert_eq!(vault["name"], Value::Null);
    assert_eq!(vault["metadata"], json!({}));
    assert!(vault["created_at"].is_i64());
    assert_eq!(
        keys(&vault),
        vec!["created_at", "id", "metadata", "name", "object"]
    );

    let reply = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults/{}", id_of(&vault)),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json, vault);
    assert_eq!(reply.header("cache-control"), Some("no-store"));
}

#[tokio::test]
async fn vault_update_follows_official_name_and_metadata_semantics() {
    let harness = harness();
    let vault = create_vault(
        &harness,
        Some(json!({"name": "  team vault  ", "metadata": {"team": "red"}})),
    )
    .await;
    assert_eq!(vault["name"], json!("team vault"));
    assert_eq!(vault["metadata"], json!({"team": "red"}));
    let uri = format!("/v1/vaults/{}", id_of(&vault));

    // 空 body 是 no-op；`{}` 也是 no-op。
    let empty = call(&harness.router, Method::POST, &uri, None).await;
    assert_eq!(empty.status, StatusCode::OK);
    assert_eq!(empty.json, vault);
    let object = call(&harness.router, Method::POST, &uri, Some(json!({}))).await;
    assert_eq!(object.status, StatusCode::OK);
    assert_eq!(object.json, vault);

    let cleared = call(
        &harness.router,
        Method::POST,
        &uri,
        Some(json!({"name": null})),
    )
    .await;
    assert_eq!(cleared.status, StatusCode::OK);
    assert_eq!(cleared.json["name"], Value::Null);

    let replaced = call(
        &harness.router,
        Method::POST,
        &uri,
        Some(json!({"metadata": {"team": "blue"}})),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK);
    assert_eq!(replaced.json["metadata"], json!({"team": "blue"}));
    let emptied = call(
        &harness.router,
        Method::POST,
        &uri,
        Some(json!({"metadata": {}})),
    )
    .await;
    assert_eq!(emptied.status, StatusCode::OK);
    assert_eq!(emptied.json["metadata"], json!({}));

    for (body, param) in [
        (json!({"metadata": null}), "metadata"),
        (json!({"name": 7}), "name"),
        (json!({"name": "   "}), "name"),
    ] {
        let reply = call(&harness.router, Method::POST, &uri, Some(body)).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text);
        assert_eq!(reply.error_code(), "invalid_input");
        assert_eq!(reply.error_param(), Some(param));
    }
    let unknown = call(
        &harness.router,
        Method::POST,
        &uri,
        Some(json!({"status": "archived"})),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert_eq!(unknown.error_code(), "unknown_field");
    assert_eq!(unknown.error_type(), "invalid_request_error");
}

#[tokio::test]
async fn vault_list_paginates_by_id_and_filters() {
    let harness = harness();
    let a = create_vault(
        &harness,
        Some(json!({"name": "a", "metadata": {"team": "red"}})),
    )
    .await;
    let b = create_vault(
        &harness,
        Some(json!({"name": "b", "metadata": {"team": "red"}})),
    )
    .await;
    let c = create_vault(
        &harness,
        Some(json!({"name": "c", "metadata": {"team": "blue"}})),
    )
    .await;
    let all: Vec<String> = [&a, &b, &c].iter().map(|value| id_of(value)).collect();

    let first = call(&harness.router, Method::GET, "/v1/vaults?limit=2", None).await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.json["object"], json!("list"));
    assert_eq!(first.json["has_more"], json!(true));
    assert_eq!(first.json["first_id"], first.json["data"][0]["id"]);
    assert_eq!(first.json["last_id"], first.json["data"][1]["id"]);
    assert!(first.json.get("nextCursor").is_none());
    let last = first.json["last_id"].as_str().expect("last id").to_owned();

    let second = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults?limit=2&after={last}"),
        None,
    )
    .await;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second.json["has_more"], json!(false));
    let mut seen: BTreeSet<String> = data_ids(&first).into_iter().collect();
    seen.extend(data_ids(&second));
    assert_eq!(seen, all.iter().cloned().collect::<BTreeSet<_>>());

    let asc = call(
        &harness.router,
        Method::GET,
        "/v1/vaults?order=asc&limit=100",
        None,
    )
    .await;
    let ascending = data_ids(&asc);
    let mut sorted = ascending.clone();
    sorted.sort();
    assert_eq!(ascending, sorted);

    let red = call(
        &harness.router,
        Method::GET,
        "/v1/vaults?metadata%5Bteam%5D=red",
        None,
    )
    .await;
    assert_eq!(red.status, StatusCode::OK);
    assert_eq!(data_ids(&red).len(), 2);
    assert!(red.json["data"]
        .as_array()
        .expect("data")
        .iter()
        .all(|value| value["metadata"]["team"] == json!("red")));

    let active = call(
        &harness.router,
        Method::GET,
        "/v1/vaults?status=active",
        None,
    )
    .await;
    assert_eq!(data_ids(&active).len(), 3);
    let archived = call(
        &harness.router,
        Method::GET,
        "/v1/vaults?status=archived",
        None,
    )
    .await;
    assert_eq!(archived.status, StatusCode::OK);
    assert_eq!(archived.json["data"], json!([]));
    assert_eq!(archived.json["first_id"], Value::Null);
    assert_eq!(archived.json["last_id"], Value::Null);
    assert_eq!(archived.json["has_more"], json!(false));
    let both = call(
        &harness.router,
        Method::GET,
        "/v1/vaults?status%5B%5D=active&status%5B%5D=archived",
        None,
    )
    .await;
    assert_eq!(data_ids(&both).len(), 3);

    for uri in [
        "/v1/vaults?limit=0",
        "/v1/vaults?limit=101",
        "/v1/vaults?limit=abc",
        "/v1/vaults?limit=1&limit=2",
        "/v1/vaults?order=sideways",
        "/v1/vaults?after=vault_not-a-uuid",
        "/v1/vaults?before=vault_x",
        "/v1/vaults?status=active&status%5B%5D=archived",
        "/v1/vaults?status=retired",
        "/v1/vaults?status%5B%5D=active&status%5B%5D=active",
        "/v1/vaults?metadata%5Bteam%5D=red&metadata%5Bteam%5D=blue",
        "/v1/vaults?foo=bar",
    ] {
        let reply = call(&harness.router, Method::GET, uri, None).await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{uri}: {}",
            reply.text
        );
        assert_eq!(reply.error_code(), "invalid_query", "{uri}");
    }
    let unknown = call(&harness.router, Method::GET, "/v1/vaults?foo=bar", None).await;
    assert!(!unknown.text.contains("foo"));
    assert!(!unknown.text.contains("bar"));

    // 删除游标仍能续页：key set 只比较 ID，不读取被删行。
    let deleted = call(
        &harness.router,
        Method::DELETE,
        &format!("/v1/vaults/{}", ascending[1]),
        None,
    )
    .await;
    assert_eq!(deleted.status, StatusCode::OK);
    let after_deleted = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults?order=asc&after={}", ascending[1]),
        None,
    )
    .await;
    assert_eq!(after_deleted.status, StatusCode::OK);
    assert_eq!(data_ids(&after_deleted), ascending[2..].to_vec());
    assert_eq!(after_deleted.json["has_more"], json!(false));

    let empty = call(
        &harness.router,
        Method::GET,
        &format!("/v1/vaults?order=asc&after={}", ascending[2]),
        None,
    )
    .await;
    assert_eq!(empty.json["data"], json!([]));
    assert_eq!(empty.json["first_id"], Value::Null);
    assert_eq!(empty.json["last_id"], Value::Null);
}
