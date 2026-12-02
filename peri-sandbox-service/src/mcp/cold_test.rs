use serde_json::json;

use super::*;

fn snapshot() -> ColdSnapshot {
    ColdSnapshot {
        provider_name: "peri".to_owned(),
        provider_version: "0.2.0".to_owned(),
        tools: vec![json!({
            "name": "Read",
            "description": "read a file",
            "inputSchema": { "type": "object" }
        })],
    }
}

#[test]
fn cold_initialize_advertises_only_tools() {
    let value = snapshot()
        .answer(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2026-07-28" }
        }))
        .expect("initialize 有冷态应答");
    let ColdAnswer::Json(value) = value else {
        panic!("initialize 必须是 JSON 结果");
    };
    assert_eq!(value["id"], 1);
    assert_eq!(value["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
    assert_eq!(
        value["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    assert!(value["result"]["capabilities"].get("resources").is_none());
    assert_eq!(value["result"]["serverInfo"]["version"], "0.2.0");
    assert_eq!(value["result"]["_meta"]["peri.swarmColdSnapshot"], true);
}

#[test]
fn cold_tools_list_returns_snapshot_tools() {
    let value = snapshot()
        .answer(&json!({
            "jsonrpc": "2.0",
            "id": "tools",
            "method": "tools/list"
        }))
        .expect("tools/list 有冷态应答");
    let ColdAnswer::Json(value) = value else {
        panic!("tools/list 必须是 JSON 结果");
    };
    assert_eq!(value["id"], "tools");
    assert_eq!(value["result"]["tools"][0]["name"], "Read");
    assert_eq!(value["result"]["resultType"], "complete");
}

#[test]
fn notifications_are_accepted_without_starting() {
    let answer = snapshot().answer(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }));
    assert_eq!(answer, Some(ColdAnswer::Accepted));
}

#[test]
fn tool_calls_fall_through_to_start() {
    let answer = snapshot().answer(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "Read", "arguments": {} }
    }));
    assert!(answer.is_none());
}

#[test]
fn discover_and_ping_are_answered() {
    let snapshot = snapshot();
    let discover = snapshot
        .answer(&json!({"jsonrpc":"2.0","id":3,"method":"server/discover"}))
        .expect("discover 有冷态应答");
    let ColdAnswer::Json(discover) = discover else {
        panic!("discover 必须是 JSON 结果");
    };
    assert_eq!(
        discover["result"]["supportedVersions"][0],
        MCP_PROTOCOL_VERSION
    );
    assert_eq!(discover["result"]["ttlMs"], 0);

    let ping = snapshot
        .answer(&json!({"jsonrpc":"2.0","id":4,"method":"ping"}))
        .expect("ping 有冷态应答");
    let ColdAnswer::Json(ping) = ping else {
        panic!("ping 必须是 JSON 结果");
    };
    assert_eq!(ping["result"]["resultType"], "complete");
}

#[test]
fn empty_snapshot_has_no_tools() {
    let snapshot = ColdSnapshot::empty();
    assert!(snapshot.tool_names().is_empty());
    assert_eq!(snapshot.server_info()["name"], "peri");
}
