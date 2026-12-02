use super::*;

#[tokio::test]
async fn retrieve_projects_the_service_state() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let reserved = harness.create_default_environment().await;
    let ready = harness.create_default_environment().await;
    let stopped = harness.create_default_environment().await;
    let failed = harness.create_default_environment().await;
    stub.set_state(&ready, "ready");
    stub.set_state(&stopped, "stopped");
    stub.set_started(&stopped, true);
    stub.set_state(&failed, "failed");

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{reserved}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("pending"));
    assert!(value.get("error").is_none(), "{value}");

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{ready}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("ready"));
    assert_no_private_fields(&value);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{stopped}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("suspended"));

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{failed}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("failed"));
    assert_eq!(value["error"]["code"], json!("sandbox_failed"));
    // The public projection replaces provider detail with a fixed reason.
    assert_eq!(
        value["error"]["message"],
        json!("sandbox provider reported a failure without an error record")
    );

    let observes = stub.observes.lock().clone();
    assert!(observes.len() >= 4);
    assert!(observes
        .iter()
        .all(|call| call.authorization == Some(format!("Bearer {OUTER_TOKEN}"))));
    let observed: Vec<String> = [&reserved, &ready, &stopped, &failed]
        .iter()
        .map(|env| SandboxStub::sandbox_id_for(env))
        .collect();
    for call in &observes {
        let (prefix, observed_id) = call.path.rsplit_once('/').expect("observation path");
        assert_eq!(prefix, "/v1/sandboxes");
        assert!(
            observed.iter().any(|id| id == observed_id),
            "unexpected observation {observed_id}"
        );
    }
}

#[tokio::test]
async fn list_paginates_in_the_requested_order() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, _stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let mut created = Vec::new();
    for _ in 0..3 {
        created.push(harness.create_default_environment().await);
    }
    created.sort();

    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?limit=2&order=asc",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["object"], json!("list"));
    let ids: Vec<&str> = value["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, created[..2]);
    assert_eq!(value["first_id"], json!(created[0]));
    assert_eq!(value["last_id"], json!(created[1]));
    assert_eq!(value["has_more"], json!(true));
    assert_no_private_fields(&value);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!(
                "/v1/agents/environments?limit=2&order=asc&after={}",
                created[1]
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let ids: Vec<&str> = value["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, created[2..]);
    assert_eq!(value["has_more"], json!(false));

    let mut descending = created.clone();
    descending.reverse();
    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?limit=2&order=desc",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let ids: Vec<&str> = value["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, descending[..2]);
}

#[tokio::test]
async fn list_accepts_the_official_hosting_filter_and_rejects_a_bad_window() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, _stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?type=openai_hosted",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["object"], json!("list"));

    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?type=self_hosted",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], json!("unsupported_environment"));

    for query in ["limit=0", "limit=101", "order=sideways", "cursor=abc"] {
        let (status, value) = harness
            .request(
                Method::GET,
                &format!("/v1/agents/environments?{query}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {value}");
        assert_eq!(value["error"]["code"], json!("invalid_query"), "{query}");
    }
}
