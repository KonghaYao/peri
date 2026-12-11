//! Tests for input_area

use super::ACTIVE_PANEL;
use super::AT_MENTION_ACTIVE;
use super::AVAILABLE_SLASH_COMMANDS;
use super::Block;
use super::ConfirmOutcome;
use super::FILE_LIST;
use super::FluentValue;
use super::GridSpec;
use super::Line;
use super::MENTION_PREFIX;
use super::SLASH_HINT_ACTIVE;
use super::SLASH_PREFIX;
use super::SlashActionKind;
use super::SlashCompletionItem;
use super::TextAreaState;
use super::WIZARD_ACTIVE;
use super::i18n;
use crate::app::panel_types::PanelKind;
use crate::kit::slash_projection::SlashCommandEntry;

use serial_test::serial;
use unicode_width::UnicodeWidthStr;

#[test]
fn test_apply_slash_selection_replaces_only_current_token() {
    let mut s = TextAreaState::default();
    s.insert_str("run /hel after");
    s.cursor = 8;
    super::apply_slash_selection(&mut s, "help");
    assert_eq!(s.text, "run /help  after");
    assert_eq!(s.cursor, 10);
}

#[test]
fn test_apply_slash_selection_preserves_cjk_before_token() {
    let mut s = TextAreaState::default();
    s.insert_str("你好 /he 后面");
    s.cursor = 6;
    super::apply_slash_selection(&mut s, "help");
    assert_eq!(s.text, "你好 /help  后面");
    assert_eq!(s.cursor, 9);
}

#[test]
fn test_detect_slash_token_rejects_path_or_comment() {
    assert!(super::detect_slash_token("src/foo", 7).is_none());
    assert!(super::detect_slash_token("//", 2).is_none());
}

#[test]
fn test_detect_slash_token_accepts_line_start() {
    assert_eq!(
        super::detect_slash_token("hello\n/com", 10),
        Some(("com".to_string(), 6))
    );
}

fn reset_popup_atoms() {
    *AT_MENTION_ACTIVE.state().write() = false;
    *SLASH_HINT_ACTIVE.state().write() = false;
    MENTION_PREFIX.state().write().clear();
    SLASH_PREFIX.state().write().clear();
}

#[test]
#[serial]
fn test_update_popup_prefix_slash_token_at_cursor() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("say /hel");
    popup::update_popup_prefix(&s);
    assert!(!*AT_MENTION_ACTIVE.state().read());
    assert!(*SLASH_HINT_ACTIVE.state().read());
    assert_eq!(SLASH_PREFIX.state().read().as_str(), "hel");
}

#[test]
#[serial]
fn test_update_popup_prefix_slash_with_space_disables_after_token() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("say /hel o");
    popup::update_popup_prefix(&s);
    assert!(!*SLASH_HINT_ACTIVE.state().read());
}

#[test]
#[serial]
fn test_update_popup_prefix_mention_trigger() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("see @auth");
    popup::update_popup_prefix(&s);
    assert!(*AT_MENTION_ACTIVE.state().read());
    assert_eq!(MENTION_PREFIX.state().read().as_str(), "auth");
}

#[test]
#[serial]
fn test_update_popup_prefix_mention_with_space_disables() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("see @auth service");
    popup::update_popup_prefix(&s);
    assert!(!*AT_MENTION_ACTIVE.state().read());
}

/// Slice 3a：prompt 前缀宽度 = outer1 + accent1 + gap（§3.1 对齐）。
/// gap=1（Compact/Narrow）→ 3 列；gap=2（Wide/Standard）→ 4 列；
/// prompt_and_border_width 各加右预留 2 列。
#[test]
fn test_prompt_prefix_aligns_with_grid_content_start() {
    crate::kit::atoms::init_atoms();
    let narrow = GridSpec::grid_for(40); // Compact, gap=1
    let wide = GridSpec::grid_for(120); // Wide, gap=2
    assert_eq!(narrow.gap, 1);
    assert_eq!(wide.gap, 2);
    assert_eq!(render::prompt_and_border_width(narrow), 5);
    assert_eq!(render::prompt_and_border_width(wide), 6);

    // 正文起点 = 前缀宽度 = transcript first_prefix_width（outer+accent+gap）。
    let lines = render::build_composer_lines(vec![Line::from("hi".to_string())], false, narrow);
    let first = &lines[0].spans[0];
    assert_eq!(first.content, " ❯ ", "gap=1：前缀 3 列（1 空 + ❯ + 1 空）");
    assert_eq!(first.content.width(), narrow.first_prefix_width());

    let lines = render::build_composer_lines(vec![Line::from("hi".to_string())], false, wide);
    let first = &lines[0].spans[0];
    assert_eq!(first.content, " ❯  ", "gap=2：前缀 4 列（1 空 + ❯ + 2 空）");
    assert_eq!(first.content.width(), wide.first_prefix_width());

    // 续行前缀与首行同宽（accent 位置留空）。
    let multi = render::build_composer_lines(
        vec![Line::from("a".to_string()), Line::from("b".to_string())],
        false,
        wide,
    );
    assert_eq!(multi[1].spans[0].content.width(), wide.first_prefix_width());
}

/// Slice 3b：composer 上方 queued 队列行——`· {text}` 截断 + `· · ·` 溢出行。
/// 组件层先 take(QUEUE_VISIBLE_MAX=5) 再渲染：5 条 + 溢出标记 = 6 行。
#[test]
fn test_build_queue_lines_caps_at_five_and_more_row() {
    crate::kit::atoms::init_atoms();
    let items: Vec<String> = (0..5).map(|i| format!("prompt {i}")).collect();
    let lines = render::build_queue_lines(&items, true, 40);
    assert_eq!(lines.len(), 6, "5 条 + 1 行溢出标记");
    assert!(lines[0].spans[0].content.starts_with('·'));
    assert!(
        lines[5].spans[0].content.contains("· · ·"),
        "溢出行 `· · ·`"
    );
    // 无溢出标记时只有 items 行。
    assert_eq!(render::build_queue_lines(&items, false, 40).len(), 5);
    // 空队列 → 无行（不占高度）。
    assert!(render::build_queue_lines(&[], false, 40).is_empty());
    // 超长文本按宽度严格截断（含省略号 ≤ max_width）。
    let long = render::build_queue_lines(&["x".repeat(100)], false, 10);
    assert_eq!(long[0].spans[1].content.width(), 10);
}

/// 渲染 Block 到 TestBackend，返回按行拼接的文本（titles 是私有字段，
/// 经真实渲染验证标题行内容与降级组合）。
fn render_block_text(block: &Block<'static>, w: u16, h: u16) -> Vec<String> {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h))
        .expect("TestBackend 可创建");
    terminal
        .draw(|f| {
            f.render_widget(block.clone(), f.area());
        })
        .expect("渲染成功");
    let buf = terminal.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

/// Slice 3a：composer 标题/footer 行（§10）——show_top/show_bottom 组合。
#[test]
fn test_build_composer_block_titles_and_degrades() {
    crate::kit::atoms::init_atoms();
    i18n::init(None);
    // 全显示：top 仅保留 session title；footer 左 files 右资源线（CPU·MEM·ctx）。
    let full = render::build_composer_block(
        false,
        "session",
        Some("@ 2 files"),
        Some(Line::from(" CPU 75% · MEM 512MB · 42% ctx ")),
        true,
        true,
        80,
    );
    let rows = render_block_text(&full, 80, 4);
    assert!(
        !rows[0].contains("Auto Mode") && !rows[0].contains("gpt-5"),
        "title_top 不应重复显示状态栏已有的 mode/model：{:?}",
        rows[0]
    );
    assert!(
        rows[0].contains("session"),
        "title_top 右侧保留 session title"
    );
    assert!(
        rows[3].contains("@ 2 files"),
        "title_bottom 左侧附件计数：{:?}",
        rows[3]
    );
    assert!(
        rows[3].contains("MEM 512MB") && rows[3].contains("42% ctx"),
        "title_bottom 右侧资源线（MEM · ctx）：{:?}",
        rows[3]
    );

    // h<12：隐藏 session title。
    let no_top = render::build_composer_block(
        false,
        "session",
        Some("f"),
        Some(Line::from(" c ")),
        false,
        true,
        80,
    );
    let rows = render_block_text(&no_top, 80, 4);
    assert!(
        !rows[0].contains("session") && !rows[0].contains("·"),
        "h<12 隐藏 title_top 整行：{:?}",
        rows[0]
    );

    // h<8：title_bottom 也隐藏。
    let all_hidden = render::build_composer_block(
        false,
        "session",
        Some("f"),
        Some(Line::from(" c ")),
        false,
        false,
        80,
    );
    let rows = render_block_text(&all_hidden, 80, 4);
    assert!(
        !rows[0].contains("session") && !rows[3].contains("files"),
        "h<8 全部标题行隐藏"
    );
}

/// [回归测试] 空闲直接输入保持隐藏 Pending 行，但 composer 必须显示真实提交状态。
#[test]
#[serial]
fn test_composer_shows_submitting_without_delivery_or_session_title() {
    crate::kit::atoms::init_atoms();
    for language in ["en", "zh-CN"] {
        i18n::init(Some(language));
        let title = i18n::tr("composer-submitting");
        let block = render::build_composer_block(false, &title, None, None, true, false, 80);
        let rows = render_block_text(&block, 80, 3);
        assert!(rows[0].replace(' ', "").contains(&title));
        let narrow_title = crate::truncate::truncate_by_width(&title, 5);
        let narrow = render::build_composer_block(false, &narrow_title, None, None, true, false, 8);
        let rows = render_block_text(&narrow, 8, 3);
        assert!(
            rows[0].replace(' ', "").contains(&narrow_title),
            "{language}: title={narrow_title:?}, rendered={:?}",
            rows[0]
        );
    }
}

#[test]
#[serial]
fn test_filter_files_empty_prefix_returns_top_20() {
    crate::kit::atoms::init_atoms();
    // 写 25 个文件
    {
        let state = FILE_LIST.state();
        let mut list = state.write();
        *list = (0..25).map(|i| format!("file{i}.rs")).collect();
        list.sort();
    }
    let result = popup::filter_files_for_mention("");
    assert_eq!(result.len(), 20);
}

/// C2 回归测试：filter_files_for_mention 按大小写不敏感子串过滤。
#[test]
#[serial]
fn test_filter_files_substring_case_insensitive() {
    crate::kit::atoms::init_atoms();
    *FILE_LIST.state().write() = vec![
        "auth.rs".into(),
        "oauth.rs".into(),
        "OAUTH.md".into(),
        "utils.rs".into(),
    ];
    let result = popup::filter_files_for_mention("AUTH");
    // 三个含 auth/AUTH 的文件应被过滤出来（大小写不敏感）
    assert_eq!(result.len(), 3);
    assert!(result.contains(&"auth.rs".to_string()));
    assert!(result.contains(&"oauth.rs".to_string()));
    assert!(result.contains(&"OAUTH.md".to_string()));
}

/// C2 回归测试：prefix 开头的文件优先于子串匹配的。
#[test]
#[serial]
fn test_filter_files_prefix_start_priority() {
    crate::kit::atoms::init_atoms();
    *FILE_LIST.state().write() = vec![
        "myauth.rs".into(), // 子串匹配
        "auth.rs".into(),   // 开头匹配，应优先
        "oauth.rs".into(),  // 子串匹配
    ];
    let result = popup::filter_files_for_mention("auth");
    assert_eq!(result.first().expect("filter files prefix start priority: the fixture collection must contain the expected entry"), "auth.rs");
}

/// M5：`exit_history_mode_if_active` 在游标处于浏览态时调用
/// `reset_history_cursor`，清空 index 与草稿。为 None 时为 no-op。
#[test]
#[serial]
fn test_exit_history_mode_helper_resets_index_and_keeps_draft_unused() {
    use crate::kit::atoms::INPUT_HISTORY_CURSOR;
    crate::kit::atoms::init_atoms();
    // 先推入一条历史并进入 history 浏览模式（history_up 会保存草稿）。
    crate::kit::input_history::push_history("a");
    let _ = crate::kit::input_history::history_up(Some("orig"));
    assert!(INPUT_HISTORY_CURSOR.state().read().index().is_some());
    assert!(INPUT_HISTORY_CURSOR.state().read().draft().is_some());

    submit::exit_history_mode_if_active();
    // helper 应清空 index + 草稿，回到"编辑新文本"状态。
    assert!(INPUT_HISTORY_CURSOR.state().read().index().is_none());
    assert!(INPUT_HISTORY_CURSOR.state().read().draft().is_none());

    // 非历史模式调用应为 no-op，不 panic。
    submit::exit_history_mode_if_active();
    assert!(INPUT_HISTORY_CURSOR.state().read().index().is_none());
}

/// L13：粘贴分支应清空 slash/mention 激活态而非重新检测。
///
/// 构造 mention 激活（`see @auth`），随后调用 reset_mention_popup + reset_slash_popup
/// （与粘贴分支等价的清理路径），断言 AT_MENTION_ACTIVE / SLASH_HINT_ACTIVE 均为 false。
#[test]
#[serial]
fn test_paste_does_not_trigger_slash_or_mention_popup() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("see @auth");
    popup::update_popup_prefix(&s);
    // 触发了 mention 弹窗。
    assert!(*AT_MENTION_ACTIVE.state().read());

    // 模拟粘贴分支：先 reset，而不是 update_popup_prefix。
    popup::reset_mention_popup();
    popup::reset_slash_popup();
    assert!(!*AT_MENTION_ACTIVE.state().read());
    assert!(!*SLASH_HINT_ACTIVE.state().read());
}

// ── 会话标题标签 ─────────────────────────────────────────────────────────────

#[test]
fn test_stable_hash_is_deterministic() {
    // 同一标题跨调用 hash 稳定（跨进程稳定的前提）
    assert_eq!(
        super::stable_hash("修复登录"),
        super::stable_hash("修复登录")
    );
    // 不同标题大概率不同色（hash 不同）
    assert_ne!(
        super::stable_hash("修复登录"),
        super::stable_hash("重构状态机")
    );
    // 与直接实现比对，锁定算法不漂移（FNV-1a 64）
    assert_eq!(super::stable_hash("hello"), 0xa430_d846_80aa_bd0b_u64);
}

#[test]
fn test_truncate_title_to_width_handles_cjk() {
    // 32 个半角字符预算
    let s = "a".repeat(40);
    let t = super::truncate_title_to_width(&s, 32);
    assert!(t.ends_with('…'));
    assert_eq!(t.width(), 32, "省略号计入预算");

    // CJK 双宽字符：16 个汉字 = 32 列，不截断
    let cjk = "字".repeat(16);
    assert_eq!(super::truncate_title_to_width(&cjk, 32), cjk);

    // 17 个汉字 = 34 列 → 截断到 32 列（16 字 + 省略号）
    let t = super::truncate_title_to_width(&"字".repeat(17), 32);
    assert!(t.ends_with('…'));
}

#[test]
fn test_readable_fg_contrast() {
    use ratatui::style::Color;
    // 深底 → 白字；浅底 → 黑字
    assert_eq!(super::readable_fg(Color::Rgb(18, 52, 26)), Color::White);
    assert_eq!(super::readable_fg(Color::Rgb(240, 215, 205)), Color::Black);
    // 非 RGB（如 Reset）fallback 白字
    assert_eq!(super::readable_fg(Color::Reset), Color::White);
}

#[test]
fn test_build_session_title_line_has_palette_bg() {
    crate::kit::atoms::init_atoms();
    let line = super::build_session_title_line("修复登录");
    let span = &line.spans[0];
    let style = span.style;
    // 底色来自主题 palette（非 Reset），前景与底色对比
    assert_ne!(style.bg, Some(ratatui::style::Color::Reset));
    assert_ne!(style.fg, Some(ratatui::style::Color::Reset));
    assert!(style.add_modifier.contains(ratatui::style::Modifier::BOLD));
    // 文本带两侧空格（标签内边距）
    assert!(span.content.starts_with(' '));
    assert!(span.content.ends_with(' '));
}

// ── 焦点回退：输入内容变化 → 清除消息区 entry 导航焦点 ──────────────────────

/// 点击 chat entry 展开后直接键入：清除 FOCUSED_ENTRY，Enter 才能回到提交语义。
#[test]
#[serial]
fn test_exit_entry_focus_on_edit_clears_focused_entry() {
    crate::kit::atoms::init_atoms();
    *crate::kit::atoms::FOCUSED_ENTRY.state().write() =
        Some(crate::kit::atoms::FocusedEntry { slot: 0, key: None });
    super::exit_entry_focus_on_edit();
    assert!(
        crate::kit::atoms::FOCUSED_ENTRY.state().read().is_none(),
        "输入内容变化后 entry 导航焦点必须清除（焦点回到输入态）"
    );
}

/// 无 entry 焦点时零副作用（保持 None，不产生无谓 wake 写入）。
#[test]
#[serial]
fn test_exit_entry_focus_on_edit_noop_when_no_focus() {
    crate::kit::atoms::init_atoms();
    *crate::kit::atoms::FOCUSED_ENTRY.state().write() = None;
    super::exit_entry_focus_on_edit();
    assert!(crate::kit::atoms::FOCUSED_ENTRY.state().read().is_none());
}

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

// ── Phase 4 步骤 4：on_select 选中行为收敛（resolve_ui_command 统一拦截） ──

/// 构造测试条目：label 为显示形态，fullname 为唯一键。
fn slash_item(label: &str, fullname: &str) -> SlashCompletionItem {
    SlashCompletionItem {
        label: label.to_string(),
        insert_text: label.to_string(),
        description: String::new(),
        kind: SlashActionKind::Command,
        label_lowercase: label.to_lowercase(),
        fullname: fullname.to_string(),
        search_lowercase: SlashCompletionItem::make_search_lowercase(
            &label.to_lowercase(),
            fullname,
        ),
        args: None,
    }
}

/// 选中裸名 history（ui 域别名）→ resolve_ui_command 命中 → 清空输入框 +
/// open_panel（ThreadBrowser），不再回退 apply_slash_selection。
#[test]
#[serial]
fn test_slash_on_select_history_alias_opens_thread_browser() {
    crate::kit::atoms::init_atoms();
    super::reset_submit_side_effect_state();
    let mut s = TextAreaState::default();
    s.insert_str("/hist");
    s.cursor = 5;
    let item = slash_item("history", "ui:history");
    popup::handle_slash_selection(&mut s, &item);
    assert!(s.text.is_empty(), "命中 ui 域命令后输入框必须清空");
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::ThreadBrowser));
}

/// 选中 `ui:` 前缀显式形态（ui:model）→ resolve_ui_command 归一化命中 →
/// Model 面板。
#[test]
#[serial]
fn test_slash_on_select_ui_prefix_opens_model_panel() {
    crate::kit::atoms::init_atoms();
    super::reset_submit_side_effect_state();
    let mut s = TextAreaState::default();
    s.insert_str("/ui:mo");
    s.cursor = 6;
    let item = slash_item("model", "ui:model");
    popup::handle_slash_selection(&mut s, &item);
    assert!(s.text.is_empty(), "命中 ui 域命令后输入框必须清空");
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Model));
}

/// 选中 setup（ui 域）→ 本地激活 Setup Wizard（不发 ACP）。
#[test]
#[serial]
fn test_slash_on_select_setup_activates_wizard() {
    crate::kit::atoms::init_atoms();
    super::reset_submit_side_effect_state();
    *WIZARD_ACTIVE.state().write() = false;
    let mut s = TextAreaState::default();
    s.insert_str("/set");
    s.cursor = 4;
    let item = slash_item("setup", "ui:setup");
    popup::handle_slash_selection(&mut s, &item);
    assert!(s.text.is_empty(), "命中 ui 域命令后输入框必须清空");
    assert!(
        *WIZARD_ACTIVE.state().read(),
        "setup 选中后必须激活 Wizard（本地拦截，不发 ACP）"
    );
}

/// 回归（空补全弹窗吞 Enter）：弹窗激活但无候选时 Confirm 必须落到提交分支，
/// 且该分支落点（`submit_text`）把 `/plugin` 解析成本地开面板——两端任一退化
/// 都会复现「/plugin 打不开面板、输入被静默吞掉」。
#[test]
#[serial]
fn test_empty_slash_popup_enter_submits_and_opens_plugin_panel() {
    super::reset_submit_side_effect_state();
    assert_eq!(
        super::confirm_outcome(0, 0),
        ConfirmOutcome::Submit,
        "无候选（列表空/无匹配）时 Enter 必须走提交分支，不得只关弹窗"
    );
    super::submit_text("/plugin".to_string());
    assert_eq!(
        *ACTIVE_PANEL.state().read(),
        Some(PanelKind::Plugin),
        "提交路径须把 /plugin 落到 plugin 面板"
    );
}

/// 未命中 ui 域（core:compact 全名形态，TUI 只拦截 ui 域）→
/// apply_slash_selection 落输入框（display 即 lexical）。
#[test]
#[serial]
fn test_slash_on_select_non_ui_command_applies_selection() {
    crate::kit::atoms::init_atoms();
    super::reset_submit_side_effect_state();
    *WIZARD_ACTIVE.state().write() = false;
    let mut s = TextAreaState::default();
    s.insert_str("/com");
    s.cursor = 4;
    let item = slash_item("compact", "core:compact");
    popup::handle_slash_selection(&mut s, &item);
    assert_eq!(
        s.text, "/compact ",
        "未命中 ui 域应落输入框（display 即 lexical）"
    );
    assert_eq!(*ACTIVE_PANEL.state().read(), None);
    assert!(!*WIZARD_ACTIVE.state().read());
}

// ── 粘贴图片附件：输入区标签与整张移除 ─────────────────────────────────────

fn png_attachment() -> PendingAttachment {
    PendingAttachment::image("image/png", "AQID")
}

/// 单张图片：标签使用稳定的 `[Image #n]` 编号，不再只显示 `@ 1 个文件`。
#[test]
#[serial]
fn test_composer_label_single_image_attachment() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    assert_eq!(
        render::build_attachments_label(&[png_attachment()]).as_deref(),
        Some("[Image #1]")
    );
}

/// 多张图片：逐张可区分（序号与提交顺序一致）。
#[test]
#[serial]
fn test_composer_label_multiple_images_are_distinguishable() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let attachments = vec![png_attachment(), png_attachment(), png_attachment()];
    assert_eq!(
        render::build_attachments_label(&attachments).as_deref(),
        Some("[Image #1] · [Image #2] · [Image #3]")
    );
}

/// 超过 [`ATTACHMENT_NAMES_MAX`] 张：列前 3 个标签后以 `…` 截断。
#[test]
#[serial]
fn test_composer_label_caps_listed_names() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let attachments = vec![
        png_attachment(),
        png_attachment(),
        png_attachment(),
        png_attachment(),
    ];
    assert_eq!(
        render::build_attachments_label(&attachments).as_deref(),
        Some("[Image #1] · [Image #2] · [Image #3] · …")
    );
}

/// 非图片附件保持原计数文案（本次只改图片呈现）。
#[test]
#[serial]
fn test_composer_label_non_image_keeps_file_count() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let doc = PendingAttachment::image("application/pdf", "AQID");
    assert_eq!(
        render::build_attachments_label(&[doc]).as_deref(),
        Some("@ 1 个文件")
    );
    assert_eq!(render::build_attachments_label(&[]), None);
}

/// 插件选择标签只列插件 ID，空选择不产生标签。
#[test]
#[serial]
fn test_composer_plugin_label_lists_selected_ids() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    assert_eq!(
        render::build_plugin_label(&[
            peri_acp_types::session::PluginSelection::new("alpha"),
            peri_acp_types::session::PluginSelection::new("beta@market"),
        ])
        .as_deref(),
        Some("插件: alpha · beta@market")
    );
    assert_eq!(render::build_plugin_label(&[]), None);
}

/// 插件选择在附件之前，两者都存在时共用一个标签行。
#[test]
#[serial]
fn test_composer_tags_put_plugin_selection_before_attachments() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    assert_eq!(
        render::build_composer_tags(
            render::build_plugin_label(&[peri_acp_types::session::PluginSelection::new("alpha")]),
            render::build_attachments_label(&[png_attachment()]),
            80,
        )
        .as_deref(),
        Some("插件: alpha · [Image #1]")
    );
    assert_eq!(render::build_composer_tags(None, None, 80), None);
}

/// 40 列 composer + 两个长插件 ID：插件标签截断，附件提示必须仍在行尾可见，
/// 不能被插件 ID 挤出或被右侧资源线覆盖。
#[test]
#[serial]
fn test_composer_tags_keep_attachment_visible_in_narrow_composer() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let plugin = render::build_plugin_label(&[
        peri_acp_types::session::PluginSelection::new("alpha-tools@market"),
        peri_acp_types::session::PluginSelection::new("beta-tools@market"),
    ]);
    let attachment = render::build_attachments_label(&[png_attachment()]);
    // 40 列 composer 减去右侧 " MEM 512MB "（11 列）与左右各 1 列 padding。
    let tags = render::build_composer_tags(plugin, attachment, 27)
        .expect("插件与附件同时存在时必须生成标签");
    assert!(
        tags.ends_with("[Image #1]"),
        "附件提示必须保留在行尾: {tags:?}"
    );
    assert!(tags.contains('…'), "插件 ID 放不下时应截断: {tags:?}");

    let block = render::build_composer_block(
        false,
        "",
        Some(&tags),
        Some(Line::from(" MEM 512MB ")),
        false,
        true,
        40,
    );
    let rows = render_block_text(&block, 40, 3);
    assert!(
        rows[2].replace(' ', "").contains("[Image"),
        "40 列下附件提示必须可见: {:?}",
        rows[2]
    );
    assert!(
        rows[2].contains("MEM 512MB"),
        "右侧资源线必须保留: {:?}",
        rows[2]
    );
}

/// 标签 + 边框：composer 底栏确实显示图片标签（端到端，不只测生成函数）。
#[test]
#[serial]
fn test_composer_block_renders_image_attachment_label() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let label = render::build_attachments_label(&[png_attachment(), png_attachment()])
        .expect("两张图片应有标签");
    let block = render::build_composer_block(false, "session", Some(&label), None, true, true, 80);
    let rows = render_block_text(&block, 80, 4);
    // 逐格取样会为宽字符补位（CJK 后跟空格），比较前先去空白。
    let left = rows[3].replace(' ', "");
    assert!(
        left.contains("[Image#1]·[Image#2]"),
        "title_bottom 左栏应显示图片标签，实际: {:?}",
        rows[3]
    );
    assert!(
        !left.contains("个文件"),
        "图片附件不再显示文件计数，实际: {:?}",
        rows[3]
    );
}

/// 新增文案两种语言都落地（缺键会回退成 key 本身）。
#[test]
fn test_attachment_label_keys_localized_in_both_locales() {
    for lang in ["en", "zh-CN"] {
        let lc = i18n::LcRegistry::new(Some(lang));
        let name = lc.tr_args(
            "attachment-image-name",
            &[("index".to_string(), FluentValue::from(1u64))],
        );
        assert_ne!(
            name, "attachment-image-name",
            "{lang}: 缺 attachment-image-name"
        );
        assert!(name.contains('1'), "{lang}: 序号未代入（{name}）");

        let meta = lc.tr_args(
            "user-attachment-image-meta",
            &[
                ("name".to_string(), FluentValue::from(name.clone())),
                ("size".to_string(), FluentValue::from("1.0 KB")),
            ],
        );
        assert_ne!(
            meta, "user-attachment-image-meta",
            "{lang}: 缺 user-attachment-image-meta"
        );
        assert!(
            meta.contains(&name) && meta.contains("1.0 KB"),
            "{lang}: {meta}"
        );
    }
}

use crate::kit::atoms::PendingAttachment;

use super::{popup, render};

use super::submit;

#[test]
fn composer_row_cap_respects_degraded_mode_and_remaining_space() {
    assert_eq!(super::effective_max_editor_rows(None, None), 10);
    assert_eq!(super::effective_max_editor_rows(Some(2), None), 2);
    assert_eq!(super::effective_max_editor_rows(None, Some(4)), 4);
    assert_eq!(
        super::effective_max_editor_rows(Some(2), Some(5)),
        2,
        "降级上限更小时取降级上限"
    );
    assert_eq!(
        super::effective_max_editor_rows(None, Some(0)),
        1,
        "剩余空间不足时 composer 至少保留一行"
    );
}

#[test]
fn composer_click_uses_the_rendered_viewport_window() {
    let text = "1\n2\n3\n4\n5";
    let wrap = peri_tui_components::textarea::wrap_text(text, text.chars().count(), 80);
    assert_eq!(wrap.total_visual_rows, 5);
    // 可见 3 行时窗口以光标行（4）为中心 → [2,5)：点击第 0 行对应文本第 2 行。
    assert_eq!(super::clicked_visual_row(&wrap, 0, 3), Some(2));
    assert_eq!(super::clicked_visual_row(&wrap, 2, 3), Some(4));
    assert_eq!(
        super::clicked_visual_row(&wrap, 3, 3),
        None,
        "窗口外的填充行不映射到文本"
    );
    // 放得下时窗口从 0 开始，点击行即文本行。
    assert_eq!(super::clicked_visual_row(&wrap, 0, 10), Some(0));
    assert_eq!(super::clicked_visual_row(&wrap, 4, 10), Some(4));
}
