//! `builtin_mcp.rs`（builtin 注册表纯数据）的契约测试。
//!
//! 边界：本文件只断言**数据形态**（唯一性 / 非空 / 名字合法 / 保留名覆盖 /
//! 迁移期旧键唯一 / 冻结字面量与直连声明 / 归一查表命中与未命中 / 用户无法从
//! wire 构造 `ConfigSource::Builtin`）。`BUILTIN_MCP_INSTANCES` 是由能力表派生的
//! v4 兼容视图，测试锁定该投影而不锁定第二份权威。
//! 「字面量 == `effective_tool_name()` 输出」与「`direct` 集合 == `system_mcp_tools`
//! 集合」两条**计算侧**一致性断言归 `cargo test -p peri-middlewares --lib --
//! mcp::builtin::tests`（规则一份实现、声明表一份）。

use std::collections::HashSet;

use crate::builtin_mcp::{
    find, is_reserved_instance_name, legacy_display_name_of, model_tool_name_of,
    original_tool_name_of_effective, BUILTIN_MCP_INSTANCES, BUILTIN_RESERVED_INSTANCE_NAMES,
};
use crate::plugin::{ConfigSource, McpServerConfig};

/// 名字合法性：与模型面工具名的字符集约束一致（`^[A-Za-z0-9_-]+$`）。
fn is_legal_component(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// 仅含缺省字段的 typed 配置（`McpServerConfig` 没有 `Default`）。
fn empty_config() -> McpServerConfig {
    McpServerConfig {
        events: None,
        command: None,
        args: None,
        env: None,
        url: None,
        headers: None,
        oauth: None,
        disabled: None,
        dynamic: false,
        subscriptions: None,
        system_mcp: None,
        system_mcp_tools: None,
        system_mcp_timeout: None,
        defer_loading: None,
        source: None,
        workspace_path: None,
        allowed_tools: None,
        x_registry: None,
    }
}

#[test]
fn instances_are_non_empty_and_unique() {
    assert!(!BUILTIN_MCP_INSTANCES.is_empty(), "已实现实例表不得为空");
    let mut names = HashSet::new();
    let mut identities = HashSet::new();
    for instance in BUILTIN_MCP_INSTANCES.iter() {
        assert!(names.insert(instance.name), "实例名重复: {}", instance.name);
        assert!(
            identities.insert(instance.instance),
            "实例身份重复: {}",
            instance.instance
        );
        assert!(
            !instance.tools.is_empty(),
            "实例 {} 的工具表不得为空",
            instance.name
        );
    }
}

#[test]
fn tools_are_non_empty_and_unique_per_instance() {
    for instance in BUILTIN_MCP_INSTANCES.iter() {
        let mut originals = HashSet::new();
        let mut model_names = HashSet::new();
        let mut legacy_names = HashSet::new();
        for tool in instance.tools {
            assert!(
                originals.insert(tool.original_name),
                "实例 {} 的原始工具名重复: {}",
                instance.name,
                tool.original_name
            );
            assert!(
                model_names.insert(tool.model_name),
                "实例 {} 的 v5 模型面名字重复: {}",
                instance.name,
                tool.model_name
            );
            assert!(
                legacy_names.insert(tool.legacy_name),
                "实例 {} 的迁移期旧名重复: {}",
                instance.name,
                tool.legacy_name
            );
        }
        // 声明模板按实例收口（A4）：wave 1 的 web / artifact 必须携带模板（A9），
        // wave 2 的 cron 冻结为 `None`（声明段零变化），wave 3 的 workspace
        // 逐字搬运 7 个工具实现的既有模板（迁移前它们本就在声明段内）。
        match instance.name {
            "web" | "artifact" => {
                for tool in instance.tools {
                    let template = tool.prompt_declaration.unwrap_or_else(|| {
                        panic!(
                            "实例 {} 的工具 {} 必须携带声明模板（A9：声明段不得丢失）",
                            instance.name, tool.original_name
                        )
                    });
                    assert!(
                        template.contains("{{name}}"),
                        "实例 {} 的工具 {} 的声明模板必须含 {{{{name}}}} 占位符（渲染后为 effective name）",
                        instance.name,
                        tool.original_name
                    );
                }
            }
            // wave 2：cron 冻结 `None`（A4：声明段零变化）。
            // monitor：六个工具同样无 `BaseTool::prompt_declaration()` 文本。
            // wave 5：workflow 四项同形（无 `BaseTool::prompt_declaration()` 文本）。
            "cron" | "monitor" | "workflow" | "board" => {
                for tool in instance.tools {
                    assert!(
                        tool.prompt_declaration.is_none(),
                        "实例 {} 的工具 {} 必须无声明模板（cron / monitor / workflow / board）",
                        instance.name,
                        tool.original_name
                    );
                }
            }
            // wave 3：7 个工具迁移前都在直连声明段内，模板逐字搬运各自的
            // `BaseTool::prompt_declaration()`（工具实现侧恒返回 `Some`）。
            // v5 新增的 host-only 工具不进入 wire `tools/list`，不属于 v4 视图。
            "workspace" => {
                for tool in instance.tools.iter().filter(|tool| tool.advertised) {
                    let template = tool.prompt_declaration.unwrap_or_else(|| {
                        panic!(
                            "实例 {} 的工具 {} 必须携带声明模板（逐字搬运 BaseTool::prompt_declaration()）",
                            instance.name, tool.original_name
                        )
                    });
                    assert!(
                        template.contains("{{name}}"),
                        "实例 {} 的工具 {} 的声明模板必须含 {{{{name}}}} 占位符（渲染后为 effective name）",
                        instance.name,
                        tool.original_name
                    );
                }
            }
            other => panic!("新增实例 {other} 必须在本测试内显式登记声明模板语义"),
        }
    }
}

#[test]
fn names_and_identities_are_legal_components() {
    for instance in BUILTIN_MCP_INSTANCES.iter() {
        assert!(
            is_legal_component(instance.name),
            "非法实例名: {}",
            instance.name
        );
        assert!(
            is_legal_component(instance.instance),
            "非法实例身份: {}",
            instance.instance
        );
        for tool in instance.tools {
            assert!(
                is_legal_component(tool.original_name),
                "非法原始工具名: {}",
                tool.original_name
            );
            assert!(
                is_legal_component(tool.model_name),
                "非法 v5 模型面名字: {}",
                tool.model_name
            );
            assert!(
                is_legal_component(tool.legacy_name),
                "非法迁移期旧名: {}",
                tool.legacy_name
            );
        }
    }
}

#[test]
fn instance_identity_equals_server_name() {
    // 本批次身份三等价：配置 key == server name == TransportConfig::Builtin.instance。
    for instance in BUILTIN_MCP_INSTANCES.iter() {
        assert_eq!(
            instance.instance, instance.name,
            "实例身份与 server name 必须一致（当前两者同值）"
        );
    }
}

#[test]
fn reserved_names_superset_of_implemented_instances() {
    for instance in BUILTIN_MCP_INSTANCES.iter() {
        assert!(
            is_reserved_instance_name(instance.name),
            "已实现实例 {} 必须在保留名表内",
            instance.name
        );
    }
    // 保留名表本身冻结：六个名字逐一覆盖（全部为已实现实例）。
    for reserved in [
        "web",
        "artifact",
        "cron",
        "monitor",
        "workspace",
        "workflow",
        "board",
    ] {
        assert!(
            BUILTIN_RESERVED_INSTANCE_NAMES.contains(&reserved),
            "保留名表缺失: {reserved}"
        );
        assert!(is_reserved_instance_name(reserved));
    }
    assert!(!is_reserved_instance_name("some-user-server"));
}

#[test]
fn task_owner_scoping_is_a_registry_field() {
    let scoped: HashSet<&str> = BUILTIN_MCP_INSTANCES
        .iter()
        .filter(|instance| instance.task_owner_scoped)
        .map(|instance| instance.name)
        .collect();
    assert_eq!(
        scoped,
        HashSet::from(["monitor", "workspace"]),
        "只有 monitor 与 workspace 按发起会话隔离任务"
    );
}

#[test]
fn legacy_policy_keys_are_unique_and_frozen_for_migration() {
    let keys: HashSet<&str> = crate::builtin_mcp::legacy_policy_keys().collect();
    assert_eq!(
        keys.len(),
        crate::builtin_mcp::BUILTIN_V5_CAPABILITIES.len(),
        "旧关闭键必须逐能力唯一"
    );
    // 兼容 adapter 契约：旧键集合冻结，运行时经 `capability_of_switch` 映射到能力。
    // `"WorkflowMiddleware"` 沿用旧链槽位名，旧链已删除，见 `docs/design/31-workflow-mcp.md`。
    let expected: HashSet<&str> = [
        "WebMiddleware",
        "ArtifactMiddleware",
        "CronMiddleware",
        "MonitorMiddleware",
        "WorkspaceMiddleware",
        "WorkflowMiddleware",
        "BoardMiddleware",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        keys, expected,
        "旧关闭键集合必须保持迁移期兼容；v5 权威是能力表"
    );
}

#[test]
fn find_hits_only_implemented_instances() {
    let web = find("web").expect("web 是已实现实例");
    assert_eq!(web.name, "web");
    assert_eq!(web.tools.len(), 2);
    let artifact = find("artifact").expect("artifact 是已实现实例");
    assert_eq!(artifact.name, "artifact");
    assert_eq!(artifact.tools.len(), 1);
    let cron = find("cron").expect("cron 是已实现实例");
    assert_eq!(cron.name, "cron");
    assert_eq!(
        cron.tools.len(),
        5,
        "cron_register / cron_list / cron_remove / cron_toggle / cron_acknowledge"
    );
    let monitor = find("monitor").expect("monitor 是已实现实例");
    assert_eq!(monitor.name, "monitor");
    assert_eq!(
        monitor.tools.len(),
        4,
        "monitor_start / monitor_read / monitor_stop / monitor_list"
    );
    assert!(
        monitor.tools.iter().all(|tool| tool.model_visible),
        "monitor 没有 host-only 工具；告警由宿主任务轮询驱动"
    );
    assert!(
        monitor.tools.iter().all(|tool| !tool.direct),
        "monitor 工具全部 deferred"
    );
    let board = find("board").expect("board 是已实现实例");
    assert_eq!(board.name, "board");
    let public = board
        .tools
        .iter()
        .filter(|t| t.model_visible)
        .map(|t| t.original_name)
        .collect::<Vec<_>>();
    assert_eq!(
        public,
        [
            "BoardPlan",
            "BoardStatus",
            "BoardControl",
            "BoardMembers",
            "BoardMessage",
            "BoardReport"
        ]
    );
    assert!(board
        .tools
        .iter()
        .all(|t| !t.direct && t.advertised == t.model_visible));
    let workspace = find("workspace").expect("workspace 是已实现实例（AW3-06）");
    assert_eq!(workspace.name, "workspace");
    // 工具面成员冻结为迁移前的 7 个本地工具（AW3-03：成员集合零变化）。
    // host-only 工具不进入 wire `tools/list`，不计入 v4 advertised 视图。
    let originals: HashSet<&str> = workspace
        .tools
        .iter()
        .filter(|tool| tool.advertised)
        .map(|tool| tool.original_name)
        .collect();
    assert_eq!(
        originals,
        HashSet::from([
            "Read",
            "Write",
            "Edit",
            "Glob",
            "Grep",
            "folder_operations",
            "Bash",
        ]),
        "workspace 的工具面必须恰为迁移前的 7 个本地工具"
    );

    // 未登记的名字：不得被解析（否则会构造出无 runtime 的 transport）。
    assert!(find("").is_none());
    assert!(find("Web").is_none(), "实例名匹配区分大小写");
    assert!(find("WebSearch").is_none());
}

#[test]
fn original_tool_name_of_effective_hits_frozen_literals() {
    assert_eq!(
        original_tool_name_of_effective("WebSearch"),
        Some("WebSearch")
    );
    assert_eq!(
        original_tool_name_of_effective("WebFetch"),
        Some("WebFetch")
    );
    assert_eq!(
        original_tool_name_of_effective("artifact"),
        Some("artifact")
    );
    assert_eq!(
        original_tool_name_of_effective("mcp__cron__cron_register"),
        Some("cron_register")
    );
    assert_eq!(
        original_tool_name_of_effective("mcp__cron__cron_list"),
        Some("cron_list")
    );
    assert_eq!(
        original_tool_name_of_effective("mcp__cron__cron_remove"),
        Some("cron_remove")
    );
    assert_eq!(original_tool_name_of_effective("Read"), Some("Read"));
    assert_eq!(original_tool_name_of_effective("Write"), Some("Write"));
    assert_eq!(original_tool_name_of_effective("Edit"), Some("Edit"));
    assert_eq!(original_tool_name_of_effective("Glob"), Some("Glob"));
    assert_eq!(original_tool_name_of_effective("Grep"), Some("Grep"));
    assert_eq!(
        original_tool_name_of_effective("folder_operations"),
        Some("folder_operations")
    );
    assert_eq!(original_tool_name_of_effective("Bash"), Some("Bash"));
}

#[test]
fn original_tool_name_of_effective_misses_unknown_and_external() {
    // 未命中 ⇒ 消费点沿用既有保守语义（`mcp__*` 一律敏感；不得反拆名字）。
    for unknown in [
        "",
        "websearch",
        "Artifact",
        "mcp__some_tool",
        "mcp__web__Unknown",
        "mcp__web__websearch",
        "mcp__web__WebSearch::extra",
    ] {
        assert_eq!(
            original_tool_name_of_effective(unknown),
            None,
            "{unknown} 不得被归一（纯查表 + 区分大小写）"
        );
    }
}

/// 正方向查询（`original_tool_name_of_effective` 的逆）：全部声明项按原始名命中
/// 迁移期旧名，且两查表互逆。
#[test]
fn legacy_display_name_of_hits_frozen_literals_and_is_inverse_of_original_lookup() {
    for instance in BUILTIN_MCP_INSTANCES.iter() {
        for tool in instance.tools {
            assert_eq!(
                legacy_display_name_of(instance.instance, tool.original_name),
                Some(tool.legacy_name),
                "实例 {} 的工具 {} 必须按原始名查到迁移期旧名",
                instance.name,
                tool.original_name
            );
            let original = original_tool_name_of_effective(tool.legacy_name)
                .expect("迁移期旧名必须可反查原始名");
            assert_eq!(
                legacy_display_name_of(instance.instance, original),
                Some(tool.legacy_name),
                "两查表必须互逆：{original} → {}",
                tool.legacy_name
            );
        }
    }
    // 逐字写死两处哨兵：表驱动断言在同一次改错（改字面量又改期望）下会自洽通过。
    assert_eq!(legacy_display_name_of("workspace", "Read"), Some("Read"));
    assert_eq!(legacy_display_name_of("web", "WebFetch"), Some("WebFetch"));
    assert_eq!(
        legacy_display_name_of("cron", "cron_register"),
        Some("mcp__cron__cron_register")
    );
}

#[test]
fn model_tool_name_of_uses_single_exit_naming() {
    for instance in BUILTIN_MCP_INSTANCES.iter() {
        for tool in instance.tools {
            let expected = if tool.direct {
                tool.original_name.to_owned()
            } else {
                format!("mcp__peri__{}", tool.original_name)
            };
            assert_eq!(
                model_tool_name_of(instance.name, tool.original_name),
                Some(expected.as_str()),
                "实例 {} 的工具 {} 的 v5 模型面名字必须由能力表派生",
                instance.name,
                tool.original_name
            );
        }
    }
    assert_eq!(model_tool_name_of("workspace", "Read"), Some("Read"));
    assert_eq!(
        model_tool_name_of("cron", "cron_register"),
        Some("mcp__peri__cron_register")
    );
}

#[test]
fn v5_model_names_are_display_normalized_but_not_executable() {
    // 旧归一入口同时识别 v5 模型面名（历史事件 / 新展示），但执行路由仍只接受
    // v5 名字；旧 deferred 名在 `resolve_model_tool` 中显式拒绝。
    assert_eq!(
        original_tool_name_of_effective("mcp__peri__cron_register"),
        Some("cron_register")
    );
    assert_eq!(
        original_tool_name_of_effective("mcp__peri__Read"),
        None,
        "direct 工具不属于 mcp__ 命名空间"
    );
    assert_eq!(
        crate::builtin_mcp::v5::resolve_model_tool("mcp__cron__cron_register"),
        Err(
            crate::builtin_mcp::v5::CapabilityNameError::LegacyNameNotExecutable {
                name: "mcp__cron__cron_register".to_owned()
            }
        )
    );
}

#[test]
fn legacy_display_name_of_misses_unknown_instance_and_unknown_tool() {
    // 未登记实例：未知 / 大小写不同 / 空串一律 None ⇒ 消费点走不含工具名的兜底。
    for instance in ["", "Workspace", "workspace2", "mcp__workspace__"] {
        assert_eq!(
            legacy_display_name_of(instance, "Read"),
            None,
            "未登记实例 {instance} 不得命中"
        );
    }
    // 已登记实例但无此原始名（纯查表 + 区分大小写，不做 `mcp__` 反拆）。
    for tool in ["", "read", "READ", "ReadFile", "Read::extra"] {
        assert_eq!(
            legacy_display_name_of("workspace", tool),
            None,
            "workspace 无原始名 {tool} ⇒ None"
        );
    }
    // 跨实例不得串名：`artifact` 不在 web 实例内。
    assert_eq!(legacy_display_name_of("web", "artifact"), None);
}

#[test]
fn wave1_tools_are_all_declared_direct() {
    // wave 1 的三个工具迁移前均 `is_direct() == true`（web_fetch / web_search /
    // artifact），声明表必须逐位保持；wave 2 的 cron 三工具
    // 一律 `direct: false`（A4：主链 deferred，不进入首个请求的直连参数）；
    // wave 3 的 7 个 workspace 工具迁移前已在首个请求的直连工具表内，全 `direct: true`
    // （AW3-03：成员集合零变化）。
    for instance in BUILTIN_MCP_INSTANCES.iter() {
        for tool in instance.tools.iter().filter(|tool| tool.advertised) {
            match instance.name {
                "web" | "artifact" => assert!(
                    tool.direct,
                    "实例 {} 的工具 {} 在 wave 1 必须声明 direct",
                    instance.name, tool.original_name
                ),
                "cron" | "monitor" => assert!(
                    !tool.direct,
                    "实例 {} 的工具 {} 必须声明 direct: false（A4：deferred 工具）",
                    instance.name, tool.original_name
                ),
                // wave 5：workflow 四项一律 deferred（模型面 `mcp__workflow__*`）。
                "workflow" | "board" => assert!(
                    !tool.direct,
                    "实例 {} 的工具 {} 必须声明 direct: false（模型面 deferred）",
                    instance.name, tool.original_name
                ),
                "workspace" => assert!(
                    tool.direct,
                    "实例 {} 的工具 {} 必须声明 direct（AW3-03：迁移前即在直连工具表内）",
                    instance.name, tool.original_name
                ),
                other => panic!("新增实例 {other} 必须在本测试内显式登记 direct 语义"),
            }
        }
    }
}

#[test]
fn builtin_source_cannot_be_forged_from_wire() {
    // 身份由 `source`（`#[serde(skip)]`）承载：用户配置既不能伪造，也不会写进 wire。
    let forged: McpServerConfig = serde_json::from_str(
        r#"{"command":"npx","source":{"Builtin":{"instance":"web"}},"sourceFile":"/tmp/x"}"#,
    )
    .expect("未知 key 不得使解析失败（沿用既有宽容语义）");
    assert!(
        forged.source.is_none(),
        "用户配置不得构造 ConfigSource::Builtin: {:?}",
        forged.source
    );

    let mut config = empty_config();
    config.command = Some("npx".to_string());
    config.source = Some(ConfigSource::Builtin {
        instance: "web".to_string(),
    });
    let json = serde_json::to_value(&config).expect("序列化不得失败");
    assert!(
        json.get("source").is_none(),
        "source 是运行时标记，不得进入 wire: {json}"
    );
    assert_eq!(json["command"], serde_json::json!("npx"));
}

#[test]
fn completion_and_consumer_commands_never_enter_model_tool_catalog() {
    for instance in BUILTIN_MCP_INSTANCES.iter() {
        for tool in instance.tools {
            if matches!(
                tool.original_name,
                "cron_acknowledge"
                    | "WorkflowTaskObserved"
                    | "WorkflowAgentClaim"
                    | "WorkflowConsumerReady"
                    | "WorkflowCompletionAck"
                    | "WorkflowClose"
                    | "WorkflowToolResult"
            ) {
                assert!(!tool.model_visible && !tool.direct);
            }
        }
    }
}
