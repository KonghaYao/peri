//! Session boundaries: version-gated admission, slot identity across
//! close/attach, and metadata parked while a session attaches.

use serde_json::json;

use super::harness::{begin_turn, expect_error, expect_state, permission, Harness, CWD};
use crate::transport::types::{AcpError, RequestId};
use crate::transport::AcpTransport;

#[tokio::test]
async fn invalid_versions_leave_the_connection_uninitialized() {
    let mut harness = Harness::start();
    for (offset, version) in [
        json!(-1),
        json!(0),
        json!(1),
        json!(1.5),
        json!("2"),
        json!(65536),
        json!(null),
    ]
    .into_iter()
    .enumerate()
    {
        let id = RequestId::Number(950 + offset as i64);
        harness
            .request(
                id.clone(),
                "initialize",
                json!({"protocolVersion": version, "info": {"name": "probe", "version": "1"}}),
            )
            .await;
        if matches!(version.as_u64(), Some(0 | 1)) {
            let error = expect_error(&harness, id, -32022).await;
            assert_eq!(
                error.data,
                Some(json!({"requested":version,"supported":[2]}))
            );
        } else {
            let error = expect_error(&harness, id, -32602).await;
            assert!(error.message.contains("protocolVersion"), "{version}");
        }
    }
    // No version above or below the pinned range reached the host, and the
    // connection state is untouched.
    harness.expect_quiet().await;

    harness.negotiate().await;
}

#[tokio::test]
async fn a_stale_failed_resume_keeps_the_newer_attach() {
    let mut harness = Harness::start();
    harness.negotiate().await;

    // The first resume creates the slot; the second takes it over.
    let stale = RequestId::Number(610);
    harness
        .request(
            stale.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD}),
        )
        .await;
    let stale_forwarded = harness.expect_forwarded().await;
    let newer = RequestId::Number(611);
    harness
        .request(
            newer.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD}),
        )
        .await;
    let newer_forwarded = harness.expect_forwarded().await;

    harness
        .respond(newer_forwarded.id, Ok(json!({"sessionId": "A"})))
        .await;
    expect_state(&harness, "A", "idle").await;
    let (answered, result) = harness.expect_out().await.response();
    assert_eq!(answered, newer);
    assert!(result.is_ok());

    // The earlier attempt fails afterwards. Only the attempt that still owns
    // the slot may unwind it, so the attach and its updates must survive. The
    // host's `-32010` reaches v2 clients as the stable busy code.
    harness
        .respond(
            stale_forwarded.id,
            Err(AcpError::new(-32010, "Session is closing")),
        )
        .await;
    let error = expect_error(&harness, stale, -32020).await;
    assert_eq!(error.data.expect("busy data")["reason"], "session_busy");
    harness
        .send_update(
            "A",
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "t"}),
        )
        .await;
    let live = harness.expect_out().await.update();
    assert_eq!(live["sessionUpdate"], "tool_call_update");
}

/// Two loads race for one slot. The earlier success must not end the replay the
/// later setup owns: the chunk boundaries and the `replay_complete` marker both
/// belong to the takeover.
#[tokio::test]
async fn a_stale_success_keeps_the_newer_replay() {
    let mut harness = Harness::start();
    harness.negotiate().await;
    harness.open("A").await;

    let stale = RequestId::Number(620);
    harness
        .request(
            stale.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD, "replayFrom": {"type": "start"}}),
        )
        .await;
    let stale_forwarded = harness.expect_forwarded().await;
    assert_eq!(stale_forwarded.method, "session/resume");

    // The second load takes the slot over while the first is still in flight.
    let newer = RequestId::Number(621);
    harness
        .request(
            newer.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD, "replayFrom": {"type": "start"}}),
        )
        .await;
    let newer_forwarded = harness.expect_forwarded().await;
    assert_eq!(newer_forwarded.method, "session/resume");

    // The newer attempt owns the replay: its chunk gets the replacement
    // boundary that replay streaming installs.
    harness
        .send_update(
            "A",
            json!({"sessionUpdate": "agent_message_chunk", "messageId": "m1",
                   "content": {"type": "text", "text": "newer replay"},
                   "_meta": {"periReplay": true}}),
        )
        .await;
    assert_eq!(
        harness.expect_out().await.update()["sessionUpdate"],
        "agent_message"
    );
    assert_eq!(
        harness.expect_out().await.update()["sessionUpdate"],
        "agent_message_chunk"
    );

    // The first attempt succeeds afterwards. It no longer owns the slot, so it
    // must not clear the replay or emit its own `replay_complete`; its response
    // is still delivered.
    harness
        .respond(stale_forwarded.id, Ok(json!({"sessionId": "A"})))
        .await;
    expect_state(&harness, "A", "idle").await;
    let (answered, result) = harness.expect_out().await.response();
    assert_eq!(answered, stale);
    assert!(result.is_ok());
    harness.expect_quiet().await;

    // The takeover is still replaying: the next chunk also gets a boundary.
    harness
        .send_update(
            "A",
            json!({"sessionUpdate": "agent_message_chunk", "messageId": "m2",
                   "content": {"type": "text", "text": "still replaying"},
                   "_meta": {"periReplay": true}}),
        )
        .await;
    assert_eq!(
        harness.expect_out().await.update()["sessionUpdate"],
        "agent_message"
    );
    assert_eq!(harness.expect_out().await.update()["messageId"], "m2");

    // The owner completes its own load: marker, state snapshot, reply.
    harness
        .respond(newer_forwarded.id, Ok(json!({"sessionId": "A"})))
        .await;
    assert_eq!(
        harness.expect_out().await.update()["sessionUpdate"],
        "replay_complete"
    );
    expect_state(&harness, "A", "idle").await;
    let (answered, result) = harness.expect_out().await.response();
    assert_eq!(answered, newer);
    assert!(result.is_ok());
}

/// The metadata a resumed session parks during setup belongs to the newest
/// attempt: an earlier success must not drain it into the wire.
#[tokio::test]
async fn a_stale_success_keeps_the_metadata_parked_for_the_takeover() {
    let mut harness = Harness::start();
    harness.negotiate().await;
    harness.open("A").await;

    let stale = RequestId::Number(625);
    harness
        .request(
            stale.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD}),
        )
        .await;
    let stale_forwarded = harness.expect_forwarded().await;
    harness
        .send_update(
            "A",
            json!({"sessionUpdate": "session_info_update", "title": "takeover"}),
        )
        .await;
    harness.expect_quiet().await;

    let newer = RequestId::Number(626);
    harness
        .request(
            newer.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD}),
        )
        .await;
    let newer_forwarded = harness.expect_forwarded().await;

    // The earlier attempt completes while the takeover still owns the slot: it
    // neither drains the held metadata nor ends the newer attach.
    harness
        .respond(stale_forwarded.id, Ok(json!({"sessionId": "A"})))
        .await;
    expect_state(&harness, "A", "idle").await;
    let (answered, result) = harness.expect_out().await.response();
    assert_eq!(answered, stale);
    assert!(result.is_ok());
    harness.expect_quiet().await;

    // The stale success recorded a completed attach but must leave the takeover
    // in `Attaching`: metadata arriving after it is still parked, not emitted
    // ahead of the owner's flush.
    harness
        .send_update(
            "A",
            json!({"sessionUpdate": "session_info_update", "title": "late"}),
        )
        .await;
    harness.expect_quiet().await;

    // The owner flushes the parked metadata before its own reply.
    harness
        .respond(newer_forwarded.id, Ok(json!({"sessionId": "A"})))
        .await;
    expect_state(&harness, "A", "idle").await;
    let held = harness.expect_out().await.update();
    assert_eq!(held["sessionUpdate"], "session_info_update");
    assert_eq!(held["title"], "takeover");
    let late = harness.expect_out().await.update();
    assert_eq!(late["sessionUpdate"], "session_info_update");
    assert_eq!(late["title"], "late");
    let (answered, result) = harness.expect_out().await.response();
    assert_eq!(answered, newer);
    assert!(result.is_ok());
}

/// A stale success skips its `replay_complete`; when the owning setup then
/// fails, that failure must still end the replay state. Otherwise live chunks
/// keep getting replacement boundaries for a replay that will never complete.
#[tokio::test]
async fn a_failed_owner_ends_the_replay_a_stale_success_left_open() {
    let mut harness = Harness::start();
    harness.negotiate().await;
    harness.open("A").await;

    let stale = RequestId::Number(630);
    harness
        .request(
            stale.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD, "replayFrom": {"type": "start"}}),
        )
        .await;
    let stale_forwarded = harness.expect_forwarded().await;
    let owner = RequestId::Number(631);
    harness
        .request(
            owner.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD, "replayFrom": {"type": "start"}}),
        )
        .await;
    let owner_forwarded = harness.expect_forwarded().await;

    harness
        .respond(stale_forwarded.id, Ok(json!({"sessionId": "A"})))
        .await;
    expect_state(&harness, "A", "idle").await;
    let (answered, _) = harness.expect_out().await.response();
    assert_eq!(answered, stale);
    harness.expect_quiet().await;

    harness
        .respond(
            owner_forwarded.id,
            Err(AcpError::new(-32010, "Session is closing")),
        )
        .await;
    expect_error(&harness, owner, -32020).await;

    // No replacement boundary: the replay is over even though no marker was
    // ever sent for the stale success.
    harness
        .send_update(
            "A",
            json!({"sessionUpdate": "agent_message_chunk", "messageId": "live",
                   "content": {"type": "text", "text": "live"}}),
        )
        .await;
    let live = harness.expect_out().await.update();
    assert_eq!(live["sessionUpdate"], "agent_message_chunk");
    assert_eq!(live["messageId"], "live");
}

/// A takeover that fails before any attach completed must leave the slot
/// `Attaching`: an earlier setup may still complete it, but the session is not
/// addressable yet.
#[tokio::test]
async fn a_failed_takeover_without_a_completed_attach_keeps_the_slot_attaching() {
    let mut harness = Harness::start();
    harness.negotiate().await;

    // Two resumes of a session this connection never attached: the first
    // creates the slot in `Attaching`, the second takes it over.
    let first = RequestId::Number(640);
    harness
        .request(
            first.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD}),
        )
        .await;
    let first_forwarded = harness.expect_forwarded().await;
    let second = RequestId::Number(641);
    harness
        .request(
            second.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD}),
        )
        .await;
    let second_forwarded = harness.expect_forwarded().await;

    harness
        .respond(
            second_forwarded.id,
            Err(AcpError::new(-32010, "Session is closing")),
        )
        .await;
    expect_error(&harness, second, -32020).await;

    // No attach completed, so the session is not addressable and its updates
    // are not routed.
    let prompt_id = RequestId::Number(642);
    harness
        .request(
            prompt_id.clone(),
            "session/prompt",
            json!({"sessionId": "A", "prompt": [{"type": "text", "text": "early"}]}),
        )
        .await;
    let error = expect_error(&harness, prompt_id, -32002).await;
    assert_eq!(error.data.expect("sessionId data")["sessionId"], "A");
    // The slot is still `Attaching`: session metadata is parked, not routed.
    harness
        .send_update(
            "A",
            json!({"sessionUpdate": "session_info_update", "title": "early"}),
        )
        .await;
    harness.expect_quiet().await;

    // The earlier attempt still completes the attach normally, and the slot it
    // took back flushes the metadata parked for it.
    harness
        .respond(first_forwarded.id, Ok(json!({"sessionId": "A"})))
        .await;
    expect_state(&harness, "A", "idle").await;
    let held = harness.expect_out().await.update();
    assert_eq!(held["sessionUpdate"], "session_info_update");
    assert_eq!(held["title"], "early");
    let (answered, result) = harness.expect_out().await.response();
    assert_eq!(answered, first);
    assert!(result.is_ok());
    harness.enqueue_prompt("A", "attached now").await;
}

#[tokio::test]
async fn a_completion_from_a_replaced_slot_cannot_publish_running() {
    let mut harness = Harness::start();
    harness.negotiate().await;
    harness.open("A").await;
    begin_turn(&harness, "A").await;

    let v2 = harness.v2();
    let old = tokio::spawn(async move {
        v2.send_request("session/request_permission", permission("A"))
            .await
    });
    let old_peer = harness.fake().next_peer().await;
    assert_eq!(
        harness.expect_out().await.update()["state"],
        "requires_action"
    );

    // Close while the permission is outstanding: the slot is dropped.
    let close = RequestId::Number(700);
    harness
        .request(close.clone(), "session/close", json!({"sessionId": "A"}))
        .await;
    let forwarded = harness.expect_forwarded().await;
    assert_eq!(forwarded.method, super::CLOSE);
    harness.respond(forwarded.id, Ok(json!({}))).await;
    expect_state(&harness, "A", "idle").await;
    let (answered, _) = harness.expect_out().await.response();
    assert_eq!(answered, close);

    // A fresh attach and turn restart the epoch at 1 in a new slot.
    harness
        .request(
            RequestId::Number(701),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD}),
        )
        .await;
    let forwarded = harness.expect_forwarded().await;
    harness
        .respond(forwarded.id, Ok(json!({"sessionId": "A"})))
        .await;
    expect_state(&harness, "A", "idle").await;
    let (answered, result) = harness.expect_out().await.response();
    assert_eq!(answered, RequestId::Number(701));
    assert!(result.is_ok());
    begin_turn(&harness, "A").await;

    let v2 = harness.v2();
    let current = tokio::spawn(async move {
        v2.send_request("session/request_permission", permission("A"))
            .await
    });
    let current_peer = harness.fake().next_peer().await;
    assert_eq!(
        harness.expect_out().await.update()["state"],
        "requires_action"
    );

    // The old completion names the same session and epoch but not the slot.
    old_peer.respond(Ok(json!({"outcome": {"outcome": "cancelled"}})));
    assert!(old.await.expect("old request").is_ok());
    harness.expect_quiet().await;

    current_peer.respond(Ok(json!({"outcome": {"outcome": "cancelled"}})));
    assert!(current.await.expect("current request").is_ok());
    assert_eq!(harness.expect_out().await.update()["state"], "running");
}

#[tokio::test]
async fn metadata_held_while_resuming_is_projected_before_the_reply() {
    let mut harness = Harness::start();
    harness.negotiate().await;
    harness.open("A").await;

    let id = RequestId::Number(510);
    harness
        .request(
            id.clone(),
            "session/resume",
            json!({"sessionId": "A", "cwd": CWD}),
        )
        .await;
    let forwarded = harness.expect_forwarded().await;
    assert_eq!(forwarded.method, "session/resume");
    for update in [
        json!({"sessionUpdate": "available_commands_update",
               "availableCommands": [{"name": "verify", "description": "run the probe",
                                      "input": {"type":"text","hint": "what to verify"}}]}),
        json!({"sessionUpdate": "config_option_update",
               "configOptions": [{"configId":"mode", "name": "Session Mode", "type": "select",
                                  "currentValue": "default", "options": []}]}),
        json!({"sessionUpdate": "current_mode_update", "currentModeId": "default",
               "_meta": {"private": true}}),
    ] {
        harness.send_update("A", update).await;
    }
    harness.expect_quiet().await;

    harness
        .respond(forwarded.id, Ok(json!({"sessionId": "A"})))
        .await;
    // The state snapshot, then the metadata parked while attaching: both reach
    // the client *before* the resume reply, in the order the host produced them,
    // in their v2 shape.
    expect_state(&harness, "A", "idle").await;
    let commands = harness.expect_out().await.update();
    assert_eq!(commands["sessionUpdate"], "available_commands_update");
    assert_eq!(commands["availableCommands"][0]["type"], "command");
    assert_eq!(commands["availableCommands"][0]["name"], "verify");
    assert_eq!(commands["availableCommands"][0]["input"]["type"], "text");
    assert_eq!(
        commands["availableCommands"][0]["input"]["hint"],
        "what to verify"
    );
    let options = harness.expect_out().await.update();
    assert_eq!(options["sessionUpdate"], "config_option_update");
    assert_eq!(options["configOptions"][0]["configId"], "mode");
    assert!(options["configOptions"][0].get("id").is_none());
    let (answered, result) = harness.expect_out().await.response();
    assert_eq!(answered, id);
    assert!(result.is_ok());
    harness.expect_quiet().await;
}

#[tokio::test]
async fn sdk_extensions_require_a_successful_negotiation() {
    let mut plain = Harness::start();
    plain.negotiate().await;
    let mut sdk = Harness::start();
    sdk.negotiate_with(
        json!({"_meta":{"peri.extensions":true,"peri.eventSchema":2,"peri.agentEvent":true}}),
    )
    .await;
    let id = RequestId::Number(2600);
    let setup = json!({"cwd":CWD, "_meta":{"peri.instructions":"seed"},
        "mcpServers":[{"type":"acp","serverId":"tools","name":"tools"}]});
    plain
        .request(id.clone(), "session/new", setup.clone())
        .await;
    expect_error(&plain, id.clone(), -32602).await;
    sdk.request(id.clone(), "session/new", setup.clone()).await;
    let forwarded = sdk.expect_forwarded().await;
    assert_eq!(forwarded.params, setup);
    sdk.respond(forwarded.id, Ok(json!({"sessionId":"A"})))
        .await;
    assert!(sdk.expect_out().await.response().1.is_ok());

    for method in [
        "session/input/snapshot",
        "session/input/enqueue",
        "session/input/dispatch",
        "session/input/takeback",
        "session/bg-tasks",
        "session/cancel-bg-task",
        "session/rename",
        "_peri/history/read",
        "peri/mcp/apps/list",
        "peri/mcp/apps/attach",
        "peri/mcp/apps/request",
        "peri/mcp/apps/cancel",
        "peri/mcp/apps/detach",
        "peri/mcp/apps/close",
        "peri/mcp/apps/rerun",
    ] {
        let params = json!({"sessionId":"A", "_meta":{"test":true}});
        plain.request(id.clone(), method, params.clone()).await;
        expect_error(&plain, id.clone(), -32601).await;
        sdk.request(id.clone(), method, params.clone()).await;
        let forwarded = sdk.expect_forwarded().await;
        assert_eq!(forwarded.method, method);
        assert_eq!(forwarded.params, params);
        sdk.respond(forwarded.id, Ok(json!({"ack":true}))).await;
        assert_eq!(sdk.expect_out().await.response().1.unwrap()["ack"], true);
    }
    {
        let method = "mcp/message";
        let params = json!({"sessionId":"A","serverId":"tools"});
        plain.notification(method, params.clone()).await;
        sdk.notification(method, params.clone()).await;
        sdk.expect_forwarded_notification(method, params).await;
    }
    let mcp = json!({"serverId":"tools","requestId":"1","method":"tools/list"});
    assert_eq!(
        plain
            .v2()
            .send_request("mcp/message", mcp.clone())
            .await
            .unwrap_err()
            .code,
        -32601
    );
    let v2 = sdk.v2();
    let rpc = mcp.clone();
    let pending = tokio::spawn(async move { v2.send_request("mcp/message", rpc).await });
    let request = sdk.fake().next_peer().await;
    assert_eq!(request.params, mcp);
    request.respond(Ok(json!({"result":{}})));
    assert!(pending.await.unwrap().is_ok());
    plain.expect_quiet().await;
}

#[tokio::test]
async fn sdk_history_and_deferred_live_updates_preserve_both_metadata_locations() {
    let mut sdk = Harness::start();
    sdk.negotiate_with(json!({"_meta":{"peri.extensions":true, "peri.historyPagination":true}}))
        .await;
    let resume =
        json!({"cwd":CWD, "sessionId":"A","replayFrom":{"type":"start"},"loadGeneration":"load"});
    sdk.request(RequestId::Number(2700), "session/resume", resume.clone())
        .await;
    let forwarded = sdk.expect_forwarded().await;
    assert_eq!(forwarded.params, resume);
    let replay = json!({"sessionUpdate":"agent_message_chunk", "messageId":"m",
        "content":{"type":"text","text":"hello"},
        "_meta":{"periReplay":true,"periLoadGeneration":"load","periEntryId":"entry"}});
    sdk.send_update("A", replay.clone()).await;
    let reset = sdk.expect_out().await.update();
    assert_eq!(reset["_meta"], replay["_meta"]);
    assert_eq!(sdk.expect_out().await.update(), replay);
    let live = json!({"sessionId":"A","_meta":{"peri":{"sourceAgentId":"child"}},
        "update":{"sessionUpdate":"usage_update","used":3,"size":500,"_meta":{"inputTokens":3}}});
    sdk.v2()
        .send_notification("session/update", live.clone())
        .await
        .unwrap();
    let result =
        json!({"snapshotToken":"s","nextCursor":"n","_meta":{"periLoadGeneration":"load"}});
    sdk.respond(forwarded.id, Ok(result.clone())).await;
    assert_eq!(
        sdk.expect_out().await.update()["sessionUpdate"],
        "replay_complete"
    );
    expect_state(&sdk, "A", "idle").await;
    assert_eq!(sdk.expect_out().await.response().1.unwrap(), result);
    assert_eq!(sdk.expect_out().await.notification().1, live);
    sdk.start_attempt("A").await;
    let (method, start) = sdk.expect_out().await.notification();
    assert_eq!(method, "session/update");
    assert_eq!(start["update"]["state"], "running");
    assert_eq!(start["_meta"]["peri.requestId"], "run-id");
    sdk.send_done("A", "end_turn").await;
    expect_state(&sdk, "A", "idle").await;
    sdk.expect_quiet().await;
}

#[tokio::test]
async fn a_negotiated_queue_cannot_address_an_unattached_or_closed_slot() {
    let mut sdk = Harness::start();
    sdk.negotiate_with(json!({"_meta":{"peri.extensions":true}}))
        .await;
    sdk.open("live").await;
    let id = RequestId::Number(2800);
    sdk.request(id.clone(), "session/close", json!({"sessionId":"live"}))
        .await;
    let close = sdk.expect_forwarded().await;
    sdk.respond(close.id, Ok(json!({}))).await;
    assert!(sdk.expect_out().await.response().1.is_ok());
    for sid in ["live", "missing"] {
        let params = json!({"sessionId":sid});
        sdk.notification("session/cancel", params.clone()).await;
        for method in ["session/input/enqueue", "session/cancel-bg-task"] {
            sdk.request(id.clone(), method, params.clone()).await;
            expect_error(&sdk, id.clone(), -32002).await;
        }
    }
    sdk.expect_quiet().await;
}

#[tokio::test]
async fn correlated_sdk_completion_matches_the_final_state_on_failure() {
    let mut sdk = Harness::start();
    sdk.negotiate_with(json!({"_meta":{"peri.extensions":true}}))
        .await;
    sdk.open("A").await;
    for (reason, expected) in [("end_turn", "error"), ("cancelled", "cancelled")] {
        sdk.start_attempt("A").await;
        expect_state(&sdk, "A", "running").await;
        sdk.v2().observe_execution_failure("A").await;
        sdk.send_done("A", reason).await;
        let (method, params) = sdk.expect_out().await.notification();
        assert_eq!(method, "session/update");
        assert_eq!(params["_meta"]["peri.requestId"], "run-id");
        assert_eq!(
            params["update"],
            crate::session::event_sink::idle_update(expected)
        );
        sdk.expect_quiet().await;
    }
}

#[tokio::test]
async fn attempt_cancellation_cannot_widen_to_session_scope() {
    for extensions in [false, true] {
        let mut client = Harness::start();
        client
            .negotiate_with(json!({"_meta":{"peri.extensions":extensions}}))
            .await;
        client.open("A").await;
        for bad in [
            json!({"sessionId":"A","_meta":{"peri.requestId":"id"}}),
            json!({"sessionId":"A","_meta":{"peri.generation":"g"}}),
            json!({"sessionId":"A","_meta":{"peri.requestId":123,"peri.generation":"g"}}),
            json!({"sessionId":"A","requestId":"id","generation":"g"}),
        ] {
            client.notification("session/cancel", bad).await;
        }
        client.expect_quiet().await;
        let target = json!({"sessionId":"A","_meta":{"peri.requestId":"id","peri.generation":"g"}});
        client.notification("session/cancel", target.clone()).await;
        if extensions {
            client
                .expect_forwarded_notification("session/cancel", target)
                .await;
        } else {
            client.expect_quiet().await;
        }
    }
}
