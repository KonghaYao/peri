//! Full Compact 上报后的冻结快照刷新端到端用例。

use super::{skill_server_config, SkillFixture};
use crate::host::requests::tests::MockTransport;

use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn full_refresh_publishes_only_a_valid_whole_snapshot() {
    use crate::session::frozen_snapshot::{decode_frozen_snapshot, encode_frozen_snapshot};
    use peri_acp_types::session_resources::FrozenState;
    let fixture = SkillFixture::new(r#""01_intro":true"#, false);
    let cfg = skill_server_config(&fixture._tmp, fixture.startup.clone()).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let mut states = HashMap::new();
    let reply = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": fixture.target}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
    let id = reply["sessionId"].as_str().unwrap().to_owned();
    let state = &states[&id];
    let thread = peri_acp_types::thread::ThreadId::from(state.thread_id.clone());
    let generation = state.session_generation;
    let old = state.frozen.clone().unwrap();
    let cwd = state.cwd.clone();
    let sessions = Arc::new(tokio::sync::Mutex::new(states));
    let turn = crate::host::prompt::frozen_refresh::attach(
        &sessions,
        &cfg,
        &id,
        thread.clone(),
        generation,
        cwd.clone(),
        old.clone(),
    )
    .await;
    let hook = turn.refresh.expect("local workspace refresh is attached");
    let root = std::path::Path::new(&fixture.target);
    let project = root.join("AGENTS.md");
    let section = root.join(".peri/meta/01_intro.md");
    std::fs::create_dir_all(section.parent().unwrap()).unwrap();
    std::fs::write(&project, "CAS_PROJECT").unwrap();
    std::fs::write(&section, "CAS_SECTION").unwrap();
    let new_skill = root.join(".claude/skills/refresh-skill/SKILL.md");
    std::fs::create_dir_all(new_skill.parent().unwrap()).unwrap();
    std::fs::write(
        &new_skill,
        "---\nname: refresh-skill\ndescription: refresh\n---\n\nbody\n",
    )
    .unwrap();
    cfg.peri_config.write().config.language = Some("zh-CN".to_owned());

    let next = hook.run().await.expect("valid workspace");
    assert!(next.system_prompt().contains("CAS_SECTION"));
    assert_eq!(next.claude_md(), Some("CAS_PROJECT"));
    assert_eq!(next.language(), Some("zh-CN"));
    assert_eq!(
        next.v2_frozen().external_instructions,
        old.v2_frozen().external_instructions
    );
    assert_eq!(next.v2_frozen().beta_flags, old.v2_frozen().beta_flags);
    assert_eq!(
        next.v2_frozen().builtin_assembly_mode,
        old.v2_frozen().builtin_assembly_mode
    );
    assert_eq!(
        next.meta_harness().disabled_middlewares,
        old.meta_harness().disabled_middlewares
    );
    assert_eq!(
        next.meta_harness().session_title_enabled,
        old.meta_harness().session_title_enabled
    );
    assert_eq!(
        next.meta_harness().prediction_enabled,
        old.meta_harness().prediction_enabled
    );
    assert!(next
        .skill_summary()
        .unwrap_or_default()
        .contains("refresh-skill"));
    assert_eq!(
        next.runtime_env().cloned(),
        Some(crate::prompt::PromptRuntimeEnv::detect(&cwd).freeze())
    );
    assert_eq!(
        next.date(),
        peri_time::calendar_date(
            peri_time::now_wall(),
            peri_time::CalendarConvention::deployment_default()
        )
        .to_string()
    );
    assert!(next
        .v2_frozen()
        .environment_prompt
        .as_deref()
        .unwrap_or_default()
        .contains(&cwd));

    let persisted = || async {
        let FrozenState::Present(raw) = cfg
            .session_resources
            .load_frozen_state(&thread)
            .await
            .unwrap()
        else {
            panic!("missing snapshot");
        };
        raw
    };
    let saved = persisted().await;
    let restored = decode_frozen_snapshot(saved.as_str()).unwrap();
    assert_eq!(
        encode_frozen_snapshot(&restored).unwrap(),
        encode_frozen_snapshot(&next).unwrap()
    );

    // 显式删除技能目录后重新读取，摘要随新内容更新。
    std::fs::remove_dir_all(new_skill.parent().unwrap()).unwrap();
    std::fs::write(&project, "CAS_PROJECT_2").unwrap();
    let next = hook.run().await.expect("deleted skill is valid content");
    assert_eq!(next.claude_md(), Some("CAS_PROJECT_2"));
    assert!(!next
        .skill_summary()
        .unwrap_or_default()
        .contains("refresh-skill"));
    let saved = persisted().await;

    // 不可读正文不是删除：整份失败，保留旧快照与旧持久字节。
    std::fs::write(&section, [0xff]).unwrap();
    assert!(hook.run().await.is_none());
    assert_eq!(persisted().await, saved);
    // 空覆盖被准入校验拒绝：整份失败，不能局部回退内置段。
    std::fs::write(&section, "").unwrap();
    assert!(hook.run().await.is_none());
    assert_eq!(persisted().await, saved);
    assert_eq!(
        sessions.lock().await[&id]
            .frozen
            .as_ref()
            .unwrap()
            .claude_md(),
        Some("CAS_PROJECT_2")
    );

    // 显式删除文件是有效新内容：覆盖移除，但启用段落键保留。
    std::fs::remove_file(&section).unwrap();
    let next = hook.run().await.expect("deleted override is valid content");
    assert!(!next.system_prompt().contains("CAS_SECTION"));
    assert!(next.meta_harness().section_overrides.is_empty());
    assert!(next.meta_harness().enabled_sections.contains("01_intro"));
    let last = persisted().await;

    // 关闭中的会话不接受热更新，也不写新快照。
    sessions.lock().await.get_mut(&id).unwrap().closing = true;
    std::fs::write(&project, "CLOSING").unwrap();
    assert!(hook.run().await.is_none());
    assert_eq!(persisted().await, last);
    sessions.lock().await.get_mut(&id).unwrap().closing = false;

    // 关闭请求在途（可逆闸门）同样拒绝刷新。
    sessions.lock().await.get_mut(&id).unwrap().close_in_flight = 1;
    std::fs::write(&project, "CLOSE_IN_FLIGHT").unwrap();
    assert!(hook.run().await.is_none());
    assert_eq!(persisted().await, last);
    sessions.lock().await.get_mut(&id).unwrap().close_in_flight = 0;

    // 已换代的会话不能把旧 turn 的快照写回。
    sessions
        .lock()
        .await
        .get_mut(&id)
        .unwrap()
        .session_generation += 1;
    std::fs::write(&project, "STALE_TURN").unwrap();
    assert!(hook.run().await.is_none());
    assert_eq!(persisted().await, last);

    // 隐藏子线程的投影不绑定刷新端口（恢复 generation 以确认不是代次过滤生效）。
    let child_frozen = {
        let mut states = sessions.lock().await;
        let state = states.get_mut(&id).unwrap();
        state.session_generation = generation;
        state.frozen = Some(crate::session::restored_child_context(
            state.frozen.as_ref().unwrap(),
        ));
        state.frozen.clone().unwrap()
    };
    let child_turn = crate::host::prompt::frozen_refresh::attach(
        &sessions,
        &cfg,
        &id,
        thread,
        generation,
        cwd,
        child_frozen,
    )
    .await;
    assert!(child_turn.refresh.is_none());

    let mut states = std::mem::take(&mut *sessions.lock().await);
    crate::host::requests::handle_request(
        "session/close",
        &json!({"sessionId": id}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn full_refresh_skips_disabled_instruction_face_and_unavailable_workspace() {
    use peri_acp_types::session_resources::FrozenState;
    for (label, meta_harness) in [
        (
            "closed instruction middleware",
            r#""01_intro":true,"AgentsMdMiddleware":false"#,
        ),
        ("closed workspace instance", r#""workspace":false"#),
    ] {
        let fixture = SkillFixture::new(meta_harness, false);
        let cfg = skill_server_config(&fixture._tmp, fixture.startup.clone()).await;
        let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
        let mut states = HashMap::new();
        let reply = crate::host::requests::handle_request(
            "session/new",
            &json!({"cwd": fixture.target}),
            &cfg,
            &mut states,
            &transport,
        )
        .await
        .unwrap();
        let id = reply["sessionId"].as_str().unwrap().to_owned();
        let state = &states[&id];
        let thread = peri_acp_types::thread::ThreadId::from(state.thread_id.clone());
        let old = state.frozen.clone().unwrap();
        let encoded_before = crate::session::frozen_snapshot::encode_frozen_snapshot(&old).unwrap();
        let generation = state.session_generation;
        let cwd = state.cwd.clone();
        let sessions = Arc::new(tokio::sync::Mutex::new(states));
        let turn = crate::host::prompt::frozen_refresh::attach(
            &sessions,
            &cfg,
            &id,
            thread.clone(),
            generation,
            cwd,
            old,
        )
        .await;
        if label == "closed instruction middleware" {
            assert!(turn.refresh.is_none(), "{label}");
        } else {
            let hook = turn
                .refresh
                .expect("workspace-closed session is still attached");
            std::fs::write(
                std::path::Path::new(&fixture.target).join("AGENTS.md"),
                "NEW",
            )
            .unwrap();
            assert!(hook.run().await.is_none(), "{label}");
        }
        let FrozenState::Present(raw) = cfg
            .session_resources
            .load_frozen_state(&thread)
            .await
            .unwrap()
        else {
            panic!("missing snapshot");
        };
        assert_eq!(
            raw.as_str(),
            encoded_before,
            "{label}: unavailable refresh must keep the persisted snapshot"
        );
        let mut states = std::mem::take(&mut *sessions.lock().await);
        crate::host::requests::handle_request(
            "session/close",
            &json!({"sessionId": id}),
            &cfg,
            &mut states,
            &transport,
        )
        .await
        .unwrap();
    }
}

/// [回归测试] P0-b：受限宿主刷新以持久旧字节为基准，CAS 后热态重施当前限制，
/// 持久字节不得泄漏宿主运行态限制，后续刷新基于新已发布字节。
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn restricted_host_refresh_uses_persisted_baseline_and_reapplies_live_policy() {
    use peri_acp_types::session_resources::FrozenState;
    use peri_middlewares::assembly::PLUGIN_FACE_CLOSED_KEY;

    let fixture = SkillFixture::new(r#""01_intro":true"#, false);
    let mut cfg = skill_server_config(&fixture._tmp, fixture.startup.clone()).await;
    cfg.workspace_assembly.as_mut().unwrap().bare = false;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let mut states = HashMap::new();
    let reply = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": fixture.target}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
    let id = reply["sessionId"].as_str().unwrap().to_owned();
    let state = &states[&id];
    let thread = peri_acp_types::thread::ThreadId::from(state.thread_id.clone());
    let generation = state.session_generation;
    let cwd = state.cwd.clone();
    let old = state.frozen.clone().unwrap();
    assert!(!old
        .meta_harness()
        .disabled_middlewares
        .contains(PLUGIN_FACE_CLOSED_KEY));
    let before = match cfg
        .session_resources
        .load_frozen_state(&thread)
        .await
        .unwrap()
    {
        FrozenState::Present(raw) => raw,
        other => panic!("missing snapshot: {other:?}"),
    };

    // 模拟另一部署以更窄能力重开同一存储：持久字节不变，热态施加宿主限制。
    cfg.workspace_assembly
        .as_mut()
        .unwrap()
        .capabilities
        .plugins = false;
    let restricted = cfg
        .workspace_assembly
        .as_ref()
        .unwrap()
        .capabilities
        .restrict_frozen(old, false);
    assert!(restricted
        .meta_harness()
        .disabled_middlewares
        .contains(PLUGIN_FACE_CLOSED_KEY));
    states.get_mut(&id).unwrap().frozen = Some(restricted.clone());
    let sessions = Arc::new(tokio::sync::Mutex::new(states));
    let turn = crate::host::prompt::frozen_refresh::attach(
        &sessions,
        &cfg,
        &id,
        thread.clone(),
        generation,
        cwd.clone(),
        restricted,
    )
    .await;
    let hook = turn.refresh.expect("workspace refresh is attached");
    let project = std::path::Path::new(&fixture.target).join("AGENTS.md");
    std::fs::write(&project, "RESTRICTED_REFRESH_1").unwrap();

    let live = hook
        .run()
        .await
        .expect("refresh succeeds under host restriction");
    let saved = match cfg
        .session_resources
        .load_frozen_state(&thread)
        .await
        .unwrap()
    {
        FrozenState::Present(raw) => raw,
        other => panic!("missing snapshot: {other:?}"),
    };
    assert_ne!(saved, before);
    let persisted =
        crate::session::frozen_snapshot::decode_frozen_snapshot(saved.as_str()).unwrap();
    assert_eq!(persisted.claude_md(), Some("RESTRICTED_REFRESH_1"));
    assert!(
        !persisted
            .meta_harness()
            .disabled_middlewares
            .contains(PLUGIN_FACE_CLOSED_KEY),
        "host runtime restriction must not leak into persisted bytes"
    );
    assert!(live
        .meta_harness()
        .disabled_middlewares
        .contains(PLUGIN_FACE_CLOSED_KEY));
    assert_eq!(live.claude_md(), Some("RESTRICTED_REFRESH_1"));
    {
        let states = sessions.lock().await;
        let state = &states[&id];
        let hot = state.frozen.as_ref().unwrap();
        assert_eq!(hot.claude_md(), Some("RESTRICTED_REFRESH_1"));
        assert!(hot
            .meta_harness()
            .disabled_middlewares
            .contains(PLUGIN_FACE_CLOSED_KEY));
        assert_eq!(
            state.frozen_bytes.as_ref().unwrap().as_str(),
            saved.as_str(),
            "subsequent turns must continue from the published bytes"
        );
    }

    // 后续刷新仍成功且继续施加宿主限制（证明基准已推进到新字节）。
    std::fs::write(&project, "RESTRICTED_REFRESH_2").unwrap();
    let next = hook
        .run()
        .await
        .expect("second refresh uses updated baseline");
    assert_eq!(next.claude_md(), Some("RESTRICTED_REFRESH_2"));
    assert!(next
        .meta_harness()
        .disabled_middlewares
        .contains(PLUGIN_FACE_CLOSED_KEY));
    let saved = match cfg
        .session_resources
        .load_frozen_state(&thread)
        .await
        .unwrap()
    {
        FrozenState::Present(raw) => raw,
        other => panic!("missing snapshot: {other:?}"),
    };
    let persisted =
        crate::session::frozen_snapshot::decode_frozen_snapshot(saved.as_str()).unwrap();
    assert_eq!(persisted.claude_md(), Some("RESTRICTED_REFRESH_2"));
    assert!(!persisted
        .meta_harness()
        .disabled_middlewares
        .contains(PLUGIN_FACE_CLOSED_KEY));

    let mut states = std::mem::take(&mut *sessions.lock().await);
    crate::host::requests::handle_request(
        "session/close",
        &json!({"sessionId": id}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
}

/// [回归测试] P0-a：V1/V2 旧快照经真实宿主刷新后按 V5 写回并清除 legacy 标记。
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn legacy_v1_v2_host_refresh_persists_v5_without_legacy_marks() {
    use crate::session::frozen_snapshot::{decode_frozen_snapshot, encode_frozen_snapshot};
    use peri_acp_types::session_resources::{FrozenSnapshotBytes, FrozenState};

    let fixture = SkillFixture::new(r#""01_intro":true"#, false);
    let cfg = skill_server_config(&fixture._tmp, fixture.startup.clone()).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let mut states = HashMap::new();
    let reply = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": fixture.target}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
    let id = reply["sessionId"].as_str().unwrap().to_owned();
    let state = &states[&id];
    let thread = peri_acp_types::thread::ThreadId::from(state.thread_id.clone());
    let generation = state.session_generation;
    let cwd = state.cwd.clone();
    let sessions = Arc::new(tokio::sync::Mutex::new(states));
    let project = std::path::Path::new(&fixture.target).join("AGENTS.md");

    for version in [1u64, 2u64] {
        let current = match cfg
            .session_resources
            .load_frozen_state(&thread)
            .await
            .unwrap()
        {
            FrozenState::Present(raw) => raw,
            other => panic!("missing snapshot: {other:?}"),
        };
        let mut wire: serde_json::Value = serde_json::from_str(current.as_str()).unwrap();
        wire["version"] = json!(version);
        wire["data"]
            .as_object_mut()
            .unwrap()
            .remove("environment_prompt");
        if version == 1 {
            wire["data"]
                .as_object_mut()
                .unwrap()
                .remove("external_instructions");
        }
        let legacy_raw = FrozenSnapshotBytes::new(wire.to_string());
        assert!(
            decode_frozen_snapshot(legacy_raw.as_str())
                .unwrap()
                .v2_frozen()
                .legacy_embedded_environment
        );
        cfg.session_resources
            .replace_frozen_if_equal(&thread, &current, &legacy_raw)
            .await
            .unwrap();
        let legacy = decode_frozen_snapshot(legacy_raw.as_str()).unwrap();
        let legacy = match &cfg.workspace_assembly {
            Some(source) => source.capabilities.restrict_frozen(legacy, source.bare),
            None => legacy,
        };
        {
            let mut states = sessions.lock().await;
            let state = states.get_mut(&id).unwrap();
            state.frozen = Some(legacy.clone());
            state.frozen_bytes = Some(legacy_raw);
        }
        let turn = crate::host::prompt::frozen_refresh::attach(
            &sessions,
            &cfg,
            &id,
            thread.clone(),
            generation,
            cwd.clone(),
            legacy,
        )
        .await;
        let hook = turn.refresh.expect("legacy session refresh is attached");
        let expected = format!("LEGACY_REFRESH_{version}");
        std::fs::write(&project, &expected).unwrap();
        let live = hook.run().await.expect("legacy refresh succeeds");
        assert!(!live.v2_frozen().legacy_embedded_environment);
        assert!(!live.v2_frozen().legacy_embedded_instructions);
        assert_eq!(live.claude_md(), Some(expected.as_str()));

        let saved = match cfg
            .session_resources
            .load_frozen_state(&thread)
            .await
            .unwrap()
        {
            FrozenState::Present(raw) => raw,
            other => panic!("missing snapshot: {other:?}"),
        };
        let saved_value: serde_json::Value = serde_json::from_str(saved.as_str()).unwrap();
        assert_eq!(saved_value["version"], 5);
        let persisted = decode_frozen_snapshot(saved.as_str()).unwrap();
        assert!(!persisted.v2_frozen().legacy_embedded_environment);
        assert!(!persisted.v2_frozen().legacy_embedded_instructions);
        assert_eq!(persisted.claude_md(), Some(expected.as_str()));
        assert_eq!(encode_frozen_snapshot(&persisted).unwrap(), saved.as_str());
    }

    let mut states = std::mem::take(&mut *sessions.lock().await);
    crate::host::requests::handle_request(
        "session/close",
        &json!({"sessionId": id}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
}

/// [回归测试] V3/V4 旧会话刷新升级 V5；V4 只以已有覆盖键回退启用集合，不猜测新增段落。
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn v3_v4_host_refresh_uses_override_keys_and_writes_v5() {
    use crate::session::frozen_snapshot::{decode_frozen_snapshot, encode_frozen_snapshot};
    use peri_acp_types::session_resources::{FrozenSnapshotBytes, FrozenState};

    let fixture = SkillFixture::new(r#""01_intro":true,"02_system":true"#, false);
    let meta_dir = std::path::Path::new(&fixture.target).join(".peri/meta");
    std::fs::create_dir_all(&meta_dir).unwrap();
    std::fs::write(meta_dir.join("01_intro.md"), "INTRO_BEFORE").unwrap();
    let cfg = skill_server_config(&fixture._tmp, fixture.startup.clone()).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let mut states = HashMap::new();
    let reply = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": fixture.target}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
    let id = reply["sessionId"].as_str().unwrap().to_owned();
    let state = &states[&id];
    let thread = peri_acp_types::thread::ThreadId::from(state.thread_id.clone());
    let generation = state.session_generation;
    let cwd = state.cwd.clone();
    {
        let frozen = state.frozen.as_ref().unwrap();
        assert_eq!(frozen.meta_harness().enabled_sections.len(), 2);
        assert_eq!(
            frozen
                .meta_harness()
                .section_overrides
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["01_intro".to_owned()]
        );
    }
    let sessions = Arc::new(tokio::sync::Mutex::new(states));
    let project = std::path::Path::new(&fixture.target).join("AGENTS.md");

    for version in [3u64, 4u64] {
        let current = match cfg
            .session_resources
            .load_frozen_state(&thread)
            .await
            .unwrap()
        {
            FrozenState::Present(raw) => raw,
            other => panic!("missing snapshot: {other:?}"),
        };
        let mut wire: serde_json::Value = serde_json::from_str(current.as_str()).unwrap();
        wire["version"] = json!(version);
        wire["data"]
            .as_object_mut()
            .unwrap()
            .remove("enabled_sections");
        if version == 3 {
            wire["data"]
                .as_object_mut()
                .unwrap()
                .remove("builtin_assembly_mode");
        }
        let legacy_raw = FrozenSnapshotBytes::new(wire.to_string());
        let legacy = decode_frozen_snapshot(legacy_raw.as_str()).unwrap();
        assert!(!legacy.v2_frozen().legacy_embedded_environment, "{version}");
        assert_eq!(
            legacy.meta_harness().enabled_sections,
            ["01_intro".to_owned()].into(),
            "{version}: V1-V4 只以已有覆盖键推导启用集合"
        );
        cfg.session_resources
            .replace_frozen_if_equal(&thread, &current, &legacy_raw)
            .await
            .unwrap();
        let live = match &cfg.workspace_assembly {
            Some(source) => source.capabilities.restrict_frozen(legacy, source.bare),
            None => legacy,
        };
        {
            let mut states = sessions.lock().await;
            let state = states.get_mut(&id).unwrap();
            state.frozen = Some(live.clone());
            state.frozen_bytes = Some(legacy_raw);
        }
        let turn = crate::host::prompt::frozen_refresh::attach(
            &sessions,
            &cfg,
            &id,
            thread.clone(),
            generation,
            cwd.clone(),
            live,
        )
        .await;
        let hook = turn.refresh.expect("v3/v4 refresh is attached");
        let main = format!("MAIN_{version}");
        let intro = format!("INTRO_{version}");
        std::fs::write(&project, &main).unwrap();
        std::fs::write(meta_dir.join("01_intro.md"), &intro).unwrap();
        std::fs::write(meta_dir.join("02_system.md"), "MUST_NOT_LOAD").unwrap();
        let next = hook.run().await.expect("v3/v4 refresh succeeds");
        assert_eq!(next.claude_md(), Some(main.as_str()));
        assert!(next.system_prompt().contains(&intro));
        assert!(!next.system_prompt().contains("MUST_NOT_LOAD"));
        assert_eq!(
            next.meta_harness().enabled_sections,
            ["01_intro".to_owned()].into(),
            "{version}: 刷新不得猜测新启用段落"
        );
        assert_eq!(
            next.meta_harness()
                .section_overrides
                .get("01_intro")
                .map(AsRef::as_ref),
            Some(intro.as_str())
        );
        assert!(!next
            .meta_harness()
            .section_overrides
            .contains_key("02_system"));

        let saved = match cfg
            .session_resources
            .load_frozen_state(&thread)
            .await
            .unwrap()
        {
            FrozenState::Present(raw) => raw,
            other => panic!("missing snapshot: {other:?}"),
        };
        let saved_value: serde_json::Value = serde_json::from_str(saved.as_str()).unwrap();
        assert_eq!(saved_value["version"], 5);
        let persisted = decode_frozen_snapshot(saved.as_str()).unwrap();
        assert_eq!(
            persisted.meta_harness().enabled_sections,
            ["01_intro".to_owned()].into()
        );
        assert_eq!(persisted.claude_md(), Some(main.as_str()));
        assert_eq!(encode_frozen_snapshot(&persisted).unwrap(), saved.as_str());
    }

    let mut states = std::mem::take(&mut *sessions.lock().await);
    crate::host::requests::handle_request(
        "session/close",
        &json!({"sessionId": id}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
}

/// [回归测试] 真实 publish（CAS → 会话/链 live 句柄）驱动同一 turn 的下一模型
/// 请求与 token 估算；不依赖自造 refresh 闭包。
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn real_publish_updates_same_turn_next_request_and_estimate() {
    use crate::host::executor_flow_tests::{
        execution_fixture, make_session_context, make_stage_build, make_stage_request, system_text,
        CapturePromptModel,
    };
    use peri_acp_types::messages::BaseMessage;
    use peri_acp_types::session_resources::FrozenState;
    use peri_acp_types::thread::ThreadId;
    use peri_model::Model;
    use std::sync::Mutex;

    let fixture = SkillFixture::new(r#""01_intro":true"#, false);
    let cfg = skill_server_config(&fixture._tmp, fixture.startup.clone()).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let mut states = HashMap::new();
    let reply = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": fixture.target}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
    let id = reply["sessionId"].as_str().unwrap().to_owned();
    let old = states[&id].frozen.clone().unwrap();
    let thread = ThreadId::from(states[&id].thread_id.clone());
    let generation = states[&id].session_generation;
    let cwd = states[&id].cwd.clone();
    let sessions = Arc::new(tokio::sync::Mutex::new(states));
    let attached = crate::host::prompt::frozen_refresh::attach(
        &sessions,
        &cfg,
        &id,
        thread.clone(),
        generation,
        cwd.clone(),
        old.clone(),
    )
    .await;
    assert!(attached.refresh.is_some(), "local refresh must attach");
    sessions.lock().await.get_mut(&id).unwrap().frozen = Some(attached.clone());

    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(CapturePromptModel {
        requests: Arc::clone(&requests),
    });
    let mut ctx = make_session_context(&id).await;
    ctx.cwd = cwd.clone();
    ctx.thread_id = Some(thread.to_string());
    ctx.session_resources = Some(cfg.session_resources.clone());
    ctx.session_access = None;
    ctx.mcp_pool = cfg.mcp_pool.clone();
    ctx.cancel = tokio_util::sync::CancellationToken::new();
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model) as Arc<dyn Model>));
    execution_fixture::initialize_runtime(&mut ctx, None);
    let stage = make_stage_build(&ctx);
    let (out, _) = stage(make_stage_request(attached.clone(), None)).unwrap();

    let messages = [BaseMessage::human("same turn")];
    let before_estimate = out
        .context
        .runtime
        .llm
        .estimate_request_tokens(&messages, &[]);
    peri_agent::agent::react::ReactLLM::generate_reasoning(
        out.context.runtime.llm.as_ref(),
        &messages,
        &[],
        None,
    )
    .await
    .expect("first request must build");
    let first_system = {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        system_text(&requests[0])
    };
    assert!(
        first_system.contains("W5-PROJECT-INSTRUCTION-SENTINEL"),
        "{first_system}"
    );

    let root = std::path::Path::new(&fixture.target);
    std::fs::write(root.join("AGENTS.md"), "REFRESHED_SAME_TURN_PROJECT").unwrap();
    let meta_dir = root.join(".peri/meta");
    std::fs::create_dir_all(&meta_dir).unwrap();
    std::fs::write(
        meta_dir.join("01_intro.md"),
        "REFRESHED_SECTION_MARKER ".repeat(200),
    )
    .unwrap();
    cfg.peri_config.write().config.language = Some("zh-CN".to_owned());

    out.context
        .runtime
        .middleware_chain
        .run_after_applied_full_compact()
        .await;

    let FrozenState::Present(saved) = cfg
        .session_resources
        .load_frozen_state(&thread)
        .await
        .unwrap()
    else {
        panic!("refreshed snapshot must be persisted");
    };
    let persisted = crate::session::frozen_snapshot::decode_frozen_snapshot(saved.as_str())
        .expect("published bytes must decode");
    assert_eq!(persisted.claude_md(), Some("REFRESHED_SAME_TURN_PROJECT"));
    assert!(persisted
        .system_prompt()
        .contains("REFRESHED_SECTION_MARKER"));
    assert_eq!(persisted.language(), Some("zh-CN"));
    assert_eq!(
        out.session.effective_frozen().claude_md.as_ref(),
        "REFRESHED_SAME_TURN_PROJECT"
    );

    let after_estimate = out
        .context
        .runtime
        .llm
        .estimate_request_tokens(&messages, &[]);
    assert!(
        after_estimate > before_estimate,
        "real publish must change the same-turn estimate: before={before_estimate} after={after_estimate}"
    );
    peri_agent::agent::react::ReactLLM::generate_reasoning(
        out.context.runtime.llm.as_ref(),
        &messages,
        &[],
        None,
    )
    .await
    .expect("second request must build");
    let second_system = {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        system_text(&requests[1])
    };
    assert!(
        second_system.contains("REFRESHED_SAME_TURN_PROJECT"),
        "{second_system}"
    );
    assert!(
        !second_system.contains("W5-PROJECT-INSTRUCTION-SENTINEL"),
        "{second_system}"
    );
    assert!(
        second_system.contains("REFRESHED_SECTION_MARKER"),
        "{second_system}"
    );
}
