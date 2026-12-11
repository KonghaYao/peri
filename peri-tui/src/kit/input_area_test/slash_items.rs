//! slash 补全项构建。

use super::*;

/// Phase 4 步骤 3：build_slash_items 纯投影映射——kind/level 直接来自结构化
/// 投影（无 SKILL_NAMES / MCP_SKILL_NAMES 反推）；label 经 display_name 按
/// level 变换（1 裸名 / 2 全名），insert_text == label（display 即 lexical）。
#[test]
#[serial]
fn test_build_slash_items_uses_projection_kind_level() {
    crate::kit::atoms::init_atoms();
    *AVAILABLE_SLASH_COMMANDS.state().write() = vec![
        SlashCommandEntry {
            fullname: "demo:hello".to_string(),
            description: "MCP skill".to_string(),
            kind: SlashActionKind::McpSkill,
            level: 2,
            ..Default::default()
        },
        SlashCommandEntry {
            fullname: "MySkill".to_string(),
            description: "本地 skill".to_string(),
            kind: SlashActionKind::Skill,
            level: 1,
            ..Default::default()
        },
        SlashCommandEntry {
            fullname: "compact".to_string(),
            description: "Compact".to_string(),
            kind: SlashActionKind::Command,
            level: 1,
            ..Default::default()
        },
    ];

    let items = super::build_slash_items();
    let find = |label: &str| {
        items
            .iter()
            .find(|i| i.label == label)
            .unwrap_or_else(|| panic!("未找到 slash 条目 {label}"))
    };
    // level 2 → 全名原样
    let mcp = find("demo:hello");
    assert_eq!(mcp.kind, SlashActionKind::McpSkill);
    assert_eq!(mcp.insert_text, "demo:hello");
    // 无冒号全名 → 原样（裸名即全名）
    let skill = find("MySkill");
    assert_eq!(skill.kind, SlashActionKind::Skill);
    assert_eq!(skill.insert_text, "MySkill");
    // level 1 → wire 即裸名（display_name 幂等原样），fullname 无域前缀
    let compact = find("compact");
    assert_eq!(compact.kind, SlashActionKind::Command);
    assert_eq!(compact.insert_text, "compact");
    assert_eq!(compact.fullname, "compact");
    // 双索引（步骤 4）：search_lowercase = label + fullname 小写合并——
    // 全名条目也能被词法首段前缀（如 /demo:）模糊搜到
    assert_eq!(mcp.search_lowercase, "demo:hello demo:hello");
    assert_eq!(compact.search_lowercase, "compact compact");
    // 全名形态不得再出现（display 即 lexical，解析器严格命中）
    assert!(items.iter().all(|i| i.label != "core:compact"));
    // 步骤 6 收口：条目全部来自投影——无 PANELS/setup 本地合成
    assert_eq!(items.len(), 3, "不得存在投影之外的本地合成条目");
}

/// Phase 4 步骤 6：纯投影收口——不预置投影则无任何条目（PANELS 合成与
/// /setup 硬编码已删除，history/setup 不再凭空出现）；预置投影时
/// label == insert_text（display 即 lexical）。
#[test]
#[serial]
fn test_build_slash_items_display_is_lexical() {
    crate::kit::atoms::init_atoms();
    // 显式清空投影——init_atoms 为空操作，不重置 atom；并行测试（如
    // acp_notifier 投影解析测试）可能已写入 AVAILABLE_SLASH_COMMANDS
    *AVAILABLE_SLASH_COMMANDS.state().write() = Vec::new();
    // 步骤 6：不预置投影 → 空列表（无本地合成兜底）
    let items = super::build_slash_items();
    assert!(
        items.is_empty(),
        "纯投影收口后不预置投影不得有任何条目（PANELS 合成与 /setup 硬编码已删除）"
    );
    assert!(
        items
            .iter()
            .all(|i| i.label != "history" && i.label != "setup"),
        "history/setup 条目只能来自投影，不得本地合成"
    );

    *AVAILABLE_SLASH_COMMANDS.state().write() = vec![
        SlashCommandEntry {
            fullname: "compact".to_string(),
            description: "Compact".to_string(),
            level: 1,
            ..Default::default()
        },
        SlashCommandEntry {
            fullname: "demo:hello".to_string(),
            description: "MCP skill".to_string(),
            level: 2,
            ..Default::default()
        },
    ];

    let items = super::build_slash_items();
    assert!(!items.is_empty(), "预置投影后应有条目");
    for item in &items {
        assert_eq!(
            item.label, item.insert_text,
            "label 必须等于 insert_text（display 即 lexical）"
        );
    }
}

/// 投影条目 aliases 必须生成独立补全条目：门控反转后旧 UI_COMMANDS 裸名
/// 广播（`history`）消失，别名只经 `_meta.periAliases` 挂载（ui:threads →
/// history/his/resume；core:clear → cls/reset）。若 build_slash_items 不消费
/// aliases，这些别名补全条目会随之丢失。
#[test]
#[serial]
fn test_build_slash_items_projection_aliases() {
    crate::kit::atoms::init_atoms();
    *AVAILABLE_SLASH_COMMANDS.state().write() = vec![
        SlashCommandEntry {
            fullname: "threads".to_string(),
            description: "Thread browser".to_string(),
            kind: SlashActionKind::Panel,
            aliases: vec!["history".into(), "his".into(), "resume".into()],
            level: 1,
            ..Default::default()
        },
        SlashCommandEntry {
            fullname: "clear".to_string(),
            description: "Clear".to_string(),
            kind: SlashActionKind::Command,
            aliases: vec!["cls".into(), "reset".into()],
            level: 1,
            ..Default::default()
        },
    ];

    let items = super::build_slash_items();
    let find = |label: &str| {
        items
            .iter()
            .find(|i| i.label == label)
            .unwrap_or_else(|| panic!("未找到 slash 条目 {label}"))
    };
    // 主条目正常生成
    let threads = find("threads");
    assert_eq!(threads.fullname, "threads");
    assert_eq!(threads.kind, SlashActionKind::Panel);
    // ui 域别名条目：继承主条目元数据，display 即 lexical
    for alias in ["history", "his", "resume"] {
        let item = find(alias);
        assert_eq!(item.insert_text, alias);
        assert_eq!(item.fullname, "threads", "alias 条目归属主条目");
        assert_eq!(item.kind, SlashActionKind::Panel);
        assert_eq!(item.description, "Thread browser");
    }
    // core 域别名条目同样生成（提交时经 ACP 注册表 alias 索引解析）
    find("clear");
    for alias in ["cls", "reset"] {
        let item = find(alias);
        assert_eq!(item.fullname, "clear");
        assert_eq!(item.kind, SlashActionKind::Command);
    }
    // alias 可被补全过滤命中（search_lowercase 预计算含 alias）
    assert!(
        items
            .iter()
            .any(|i| i.search_lowercase.starts_with("history ")),
        "alias 必须进入 search_lowercase 双索引"
    );
}

/// Phase 4 步骤 6：双写窗口去重（R2 防御）——同 display 名多条时优先保留
/// 「携带 kind 元数据（非缺省回退）的条目」：wire 裸名化后投影 name 不携带
/// 域信息（Level1 裸名），缺省回退条目（kind=Command）与上送注册的 ui 面板
/// 条目（`history` + periKind=panel）并存时，按 kind 判断后者胜出。
#[test]
#[serial]
fn test_build_slash_items_dedup_prefers_ui_kind_meta() {
    crate::kit::atoms::init_atoms();
    *AVAILABLE_SLASH_COMMANDS.state().write() = vec![
        // 缺省回退形态（无 _meta → kind=Command / level=1）
        SlashCommandEntry {
            fullname: "history".to_string(),
            description: "legacy broadcast".to_string(),
            ..Default::default()
        },
        // TUI 上送注册（Level1 裸名 + 显式 kind 元数据）
        SlashCommandEntry {
            fullname: "history".to_string(),
            description: "Thread browser".to_string(),
            kind: SlashActionKind::Panel,
            level: 1,
            ..Default::default()
        },
    ];

    let items = super::build_slash_items();
    let history: Vec<&SlashCompletionItem> =
        items.iter().filter(|i| i.label == "history").collect();
    assert_eq!(
        history.len(),
        1,
        "同 display 名必须去重为一条（双写窗口防御）"
    );
    assert_eq!(
        history[0].kind,
        SlashActionKind::Panel,
        "优先保留携带 kind 元数据（非缺省回退）的条目"
    );
    assert_eq!(history[0].fullname, "history");
    assert_eq!(history[0].insert_text, "history");
}
