//! meta_harness 未知键、熔断与能力键策略。

use super::*;

#[test]
fn unknown_key_warns_and_is_ignored() {
    let json = r#"{"meta_harness":{"NotAMiddleware":false,"01_intro":true}}"#;
    let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert!(!map.contains_key("NotAMiddleware"), "未知 key 被移除");
    assert_eq!(map.get("01_intro"), Some(&true), "已知 key 保留");
}

#[test]
fn legacy_and_v5_capability_keys_are_both_valid_meta_harness_keys() {
    // 旧键保留为确定性映射 adapter（#409 §8.6），v5 能力名是开关身份。
    let json = r#"{"meta_harness":{"web":false,"WorkspaceMiddleware":false,"WorkflowMiddleware":true,"unknown":false}}"#;
    let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert_eq!(map.get("web"), Some(&false), "v5 能力名必须保留");
    assert_eq!(
        map.get("WorkspaceMiddleware"),
        Some(&false),
        "旧键必须映射到 workspace，不能 silent no-op"
    );
    assert_eq!(map.get("WorkflowMiddleware"), Some(&true));
    assert!(!map.contains_key("unknown"));

    let mapped = peri_acp_types::builtin_mcp::capability_of_switch("WorkspaceMiddleware").unwrap();
    assert_eq!(mapped.name, "workspace");
}

#[test]
fn unknown_key_only_in_workspace_is_ignored_on_merge() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("01_intro", true)])),
        ..make_global()
    };
    // workspace 经 load_from 已校验，未知 key 不存在；merge 本身只做逐 key 覆盖
    let workspace = AppConfig {
        meta_harness: Some(mh(&[("01_intro", false)])),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert_eq!(global.meta_harness.unwrap().get("01_intro"), Some(&false));
}

#[test]
fn env_still_replaces_whole_map() {
    // 对照：meta_harness 逐 key 合并是专属特例，env 仍整体覆盖
    let mut global = AppConfig {
        env: Some(HashMap::from([("FOO".to_string(), "bar".to_string())])),
        meta_harness: Some(mh(&[("01_intro", true), ("web", false)])),
        ..make_global()
    };
    let workspace = AppConfig {
        env: Some(HashMap::from([("BAZ".to_string(), "qux".to_string())])),
        meta_harness: Some(mh(&[("01_intro", false)])),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    let env = global.env.unwrap();
    assert!(!env.contains_key("FOO"), "env 整体覆盖，global FOO 消失");
    assert_eq!(env.get("BAZ"), Some(&"qux".to_string()));
    let mh_map = global.meta_harness.unwrap();
    assert_eq!(mh_map.get("01_intro"), Some(&false));
    assert_eq!(
        mh_map.get("web"),
        Some(&false),
        "meta_harness 逐 key 合并，global key 保留"
    );
}

#[test]
fn meta_harness_project_none_preserves_global() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("01_intro", true)])),
        ..make_global()
    };
    let workspace = AppConfig::default(); // meta_harness = None
    global.merge_overrides(workspace);
    assert_eq!(global.meta_harness.unwrap().get("01_intro"), Some(&true));
}

#[test]
fn meta_harness_project_empty_does_not_delete_global_keys() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("01_intro", true), ("web", false)])),
        ..make_global()
    };
    // workspace 显式空 map：不提供删除语义，global key 全部保留
    let workspace = AppConfig {
        meta_harness: Some(HashMap::new()),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    let map = global.meta_harness.unwrap();
    assert_eq!(map.get("01_intro"), Some(&true));
    assert_eq!(map.get("web"), Some(&false));
}

#[test]
fn meta_harness_empty_map_kept_as_some() {
    // serde roundtrip 不隐式改写用户配置：空 map 保留为 Some(empty)
    let json = r#"{"meta_harness":{}}"#;
    let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
    cfg.validate_meta_harness();
    assert_eq!(cfg.meta_harness, Some(HashMap::new()));
}

#[test]
fn all_middleware_false_is_kept_but_warns() {
    // [回归保险丝] 全部 middleware=false = 功能全关（疑似配置污染，曾真实发生：
    // 项目级配置被写入全 false 后经 load() 合并透传写回全局配置）。
    // 校验语义与设计 §2.1 一致：warn 不 fail、不改变值——但必须显著告警。
    //
    // v4-part-2 A7：判定面是「链槽位名 ∪ builtin 实例策略键」两表并集，因此夹具
    // 也按并集构造（否则 builtin 策略键缺失 ⇒ 保险丝不触发，测试名与事实背离）。
    let keys = all_known_middleware_keys();
    let entries: Vec<(&str, bool)> = keys.iter().map(|name| (*name, false)).collect();
    let mut cfg = AppConfig {
        meta_harness: Some(mh(&entries)),
        ..Default::default()
    };
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.expect("全 false 保留（warn 不 fail）");
    assert_eq!(map.len(), keys.len(), "两表并集个键全部保留");
    assert!(keys.iter().all(|n| map.get(*n) == Some(&false)));
}

#[test]
fn partial_middleware_false_does_not_trigger_fuse() {
    // 只关一个 middleware（文档示例场景）不触发保险丝
    let mut cfg = AppConfig {
        meta_harness: Some(mh(&[("web", false)])),
        ..Default::default()
    };
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert_eq!(map.get("web"), Some(&false));
    assert_eq!(map.len(), 1);
}

#[test]
fn all_middleware_false_plus_section_keys_still_triggers_fuse() {
    // 全 false + 段落 key 混合：middleware 面仍是全关，保险丝照常触发
    let keys = all_known_middleware_keys();
    let mut entries: Vec<(&str, bool)> = keys.iter().map(|name| (*name, false)).collect();
    entries.push(("01_intro", true));
    let mut cfg = AppConfig {
        meta_harness: Some(mh(&entries)),
        ..Default::default()
    };
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert_eq!(map.get("01_intro"), Some(&true));
}

/// v5 能力名是 builtin 关闭的已知键；旧 `*Middleware` key 已退役。
#[test]
fn capability_names_are_known_meta_harness_keys() {
    let entries: Vec<(&str, bool)> = peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES
        .iter()
        .map(|capability| (capability.name, false))
        .collect();
    let mut cfg = AppConfig {
        meta_harness: Some(mh(&entries)),
        ..Default::default()
    };
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert_eq!(
        map.len(),
        peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES.len(),
        "能力名全部保留"
    );
    for capability in peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES {
        assert_eq!(
            map.get(capability.name),
            Some(&false),
            "{} 是已知键，必须保留",
            capability.name
        );
        assert!(
            !MIDDLEWARE_NAMES.contains(&capability.name),
            "{} 不应在链槽位名表内",
            capability.name
        );
    }
}

#[test]
fn retired_meta_harness_keys_are_ignored() {
    for enabled in [true, false] {
        let mut cfg = AppConfig {
            meta_harness: Some(mh(&[
                ("15_channel", enabled),
                ("AgentDefineMiddleware", enabled),
                ("FilesystemMiddleware", enabled),
                ("TerminalMiddleware", enabled),
                ("GitWatchMiddleware", enabled),
                ("WorkspaceMiddleware", enabled),
                ("01_intro", true),
            ])),
            ..Default::default()
        };
        cfg.validate_meta_harness();
        assert_eq!(
            cfg.meta_harness.unwrap(),
            mh(&[("01_intro", true), ("WorkspaceMiddleware", enabled)]),
            "未知旧键整体丢弃；builtin 旧键保留为能力映射 adapter"
        );
    }
}
