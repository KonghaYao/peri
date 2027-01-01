use super::EntryStatus;
use super::FoldState;
use super::Line;
use super::TuiAssistantBubble;
use super::TuiNoteLevel;
use super::TuiReasoningBlock;
use super::TuiRenderUnit;
use super::TuiSystemNote;
use super::TuiTodoSummary;
use super::TuiToolCard;
use super::TuiUserBubble;

use crate::kit::message_area::grid::GridSpec;
use crate::kit::message_area::grid::ZoneTransition;
use crate::kit::message_area::render;

use super::tool_activity_tests::EDIT_DIFF;
use crate::kit::entry_render_cache::EntryRenderOptions;
use crate::kit::message_area::grid::TextLineSource;

// ── [D3 §9] 语义复制：semantic_line_text 变体分派矩阵 ────────────────────

/// 测试辅助：渲染 VM 后对 `local_idx` 行提取语义文本（复制路径语义——
/// 传入已渲染行，不重渲染 VM）。
pub(super) fn sem_at(vm: &TuiRenderUnit, local_idx: usize, grid: &GridSpec) -> Option<String> {
    let lines = render::vm_to_lines(vm, grid);
    let line = lines.get(local_idx)?;
    crate::kit::message_area::render::semantic_line_text(
        &crate::kit::entry_render_cache::RenderEnv::current(),
        vm,
        local_idx,
        line,
        grid,
    )
}

/// 普通 assistant 正文行：剥前缀列——长回复剥文本区前缀（outer + accent + gap）、
/// 短回复并入过程带后剥过程区前缀（outer + indent 留空 + 标记 + gap）；两形态
/// 语义一致：无符号无竖线。
#[test]
fn test_semantic_plain_lines_strip_prefix() {
    let grid = GridSpec::grid_for(120);
    // 短回复（<120 字）并入过程带；长回复追加第 3 段超阈值 → 留在文本区。
    // `first_row`：短回复行 0 = 前导空行（过程带前缀），正文自 1 起；
    // 长回复（Wide/Standard 长文本无节拍空行）正文自 0 起。
    for (label, text, first_row) in [
        (
            "短回复",
            "第一行\n\nsecond line with 中文".to_string(),
            1usize,
        ),
        (
            "长回复",
            format!("第一行\n\nsecond line with 中文\n\n{}", "pad ".repeat(40)),
            0usize,
        ),
    ] {
        let vm = TuiRenderUnit::TuiAssistantBubble(
            TuiAssistantBubble {
                started_at: None,
                duration_ms: None,
                // 两个 markdown 段落（段落间渲染空行）
                text,
                reasoning: None,
                message_id: None,
                content_hash: 0,
            }
            .into(),
        );
        // 行序：正文段落 1 → 段间空行 → 段落 2（相对 `first_row`）
        let l1 = sem_at(&vm, first_row, &grid).expect("段落 1");
        assert_eq!(l1, "第一行", "{label}: 段落剥前缀，实际: {l1:?}");
        let l2 = sem_at(&vm, first_row + 2, &grid).expect("段落 2");
        assert_eq!(
            l2, "second line with 中文",
            "{label}: 段落剥前缀，实际: {l2:?}"
        );
    }
}

/// §6.1/§6.2 无 role label 行：`You` / `Perihelion` 不渲染，正文从第 1 行开始。
#[test]
fn test_no_role_label_line_rendered() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(120);

    // assistant：行 0 = 前导空行（短回复并入过程带）；行 1 = 正文（无 `Perihelion` label）
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: "hello".to_string(),
            reasoning: None,
            message_id: None,
            content_hash: 0,
        }
        .into(),
    );
    let lines = render::vm_to_lines(&vm, &grid);
    let text = crate::kit::text_selection::line_to_plain_text(&lines[1]);
    assert!(
        !text.contains("Perihelion"),
        "assistant 无 role label，实际: {text:?}"
    );
    assert_eq!(
        sem_at(&vm, 1, &grid).as_deref(),
        Some("hello"),
        "正文从行 1 开始（短回复前导空行带过程带前缀）"
    );

    // user：行 0 = 正文（无 `You` label）
    let user_vm = TuiRenderUnit::TuiUserBubble(TuiUserBubble {
        text: "hello".to_string(),
        attachments: Vec::new(),
        reminder: None,
        source: None,
        message_id: None,
        content_hash: 0,
    });
    let ulines = render::vm_to_lines(&user_vm, &grid);
    let utext = crate::kit::text_selection::line_to_plain_text(&ulines[0]);
    assert!(
        !utext.contains("You"),
        "user 无 role label，实际: {utext:?}"
    );
    assert_eq!(
        sem_at(&user_vm, 0, &grid).as_deref(),
        Some("hello"),
        "正文从行 0 开始"
    );
}

/// §9.1 Edit/Write 头行只保留 diff 计数（`· +N −M`）——摘要文本含路径，
/// 与 header 的 `input_summary` 重复，不再拼接。
#[test]
fn test_semantic_tool_header_edit_write_count_only() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(120);
    let card = super::edit_card_with_diff(EDIT_DIFF);
    let vm = TuiRenderUnit::TuiToolCard(card);
    let sem = sem_at(&vm, 0, &grid).expect("header 行");
    assert_eq!(
        sem, "Edit src/main.rs \u{b7} +1 \u{b7} -1",
        "header 只含 label+path+计数，实际: {sem:?}"
    );
    assert!(
        !sem.contains("Removed") && !sem.contains("lines changed"),
        "不拼接 output_summary 原文，实际: {sem:?}"
    );

    // Write：新文件摘要（`Wrote 1 line to x.rs`）→ 同样只留计数
    let mut write = super::tool_card("Write", "/tmp/x.rs", false, false);
    write.output_summary = "Wrote 1 line to /tmp/x.rs".into();
    write.diff = crate::kit::diff_parser::parse_edit_write_summary(
        "Wrote 1 line to /tmp/x.rs",
        Some("/tmp/x.rs"),
    );
    write.recompute_hash();
    let sem = sem_at(&TuiRenderUnit::TuiToolCard(write), 0, &grid).expect("header 行");
    assert_eq!(
        sem, "Write /tmp/x.rs \u{b7} +1",
        "Write 只留计数，实际: {sem:?}"
    );
}

/// tool header 行：`{Verb} {summary}{suffix}`（无符号、无 duration）。
#[test]
fn test_semantic_tool_header() {
    let grid = GridSpec::grid_for(120);
    // Read：label + path + `— N lines` 后缀
    let mut read_card = super::tool_card("Read", "src/main.rs", false, false);
    read_card.output_summary = "line1\nline2\nline3\n".into();
    read_card.recompute_hash();
    let vm = TuiRenderUnit::TuiToolCard(read_card);
    let sem = sem_at(&vm, 0, &grid).expect("header 行");
    assert_eq!(
        sem, "Read src/main.rs \u{2014} 3 lines",
        "label+summary+suffix，无符号无时长，实际: {sem:?}"
    );

    // Bash：label + command（不展开时；label 用显示名 Shell）
    let bash_card = super::tool_card("Bash", "cargo test -p peri-tui", false, false);
    let vm = TuiRenderUnit::TuiToolCard(bash_card);
    let sem = sem_at(&vm, 0, &grid).expect("header 行");
    assert_eq!(
        sem, "Shell cargo test -p peri-tui",
        "Bash header 复制 command"
    );

    // Bash 展开态：summary 移到 `$ ` 行——header 只留 label
    let mut bash_expanded = super::tool_card("Bash", "cargo test", false, false);
    bash_expanded.fold = FoldState::Expanded;
    bash_expanded.recompute_hash();
    let vm = TuiRenderUnit::TuiToolCard(bash_expanded);
    let sem = sem_at(&vm, 0, &grid).expect("header 行");
    assert_eq!(sem, "Shell", "展开态 header 只留 label（显示名）");
}

/// §8 子 agent 工具行语义复制：`{Verb} {summary}`（与主时间线 tool header 同口径，
/// 无符号、无 duration、无缩进/竖线）；原因行 → 纯错误正文（剥缩进）；顶层
/// 单行摘要（非 running）走默认剥离。
#[test]
fn test_semantic_subagent_tool_line() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(120);
    let children = im::Vector::from(vec![
        TuiRenderUnit::TuiToolCard(super::tool_card("Grep", "pattern: x", true, false)),
        TuiRenderUnit::TuiToolCard(super::tool_card("Bash", "cargo test", false, false)),
        TuiRenderUnit::TuiToolCard(super::tool_card("Read", "src/main.rs", false, true)),
    ]);
    let running = super::subagent_group(children, true, false, None);
    // 行序：Read（running）/ Bash（completed）/ Grep（error）/ 原因行
    // ——running 有工具时无顶层单行摘要（render_subagent_group_lines 早退）
    let lines = render::vm_to_lines(&running, &grid);
    assert_eq!(lines.len(), 4, "3 工具行 + 原因行，实际 {}", lines.len());

    let sem_read = sem_at(&running, 0, &grid).expect("Read 工具行");
    assert_eq!(sem_read, "Read src/main.rs", "实际: {sem_read:?}");
    let sem_bash = sem_at(&running, 1, &grid).expect("Bash 工具行");
    assert_eq!(
        sem_bash, "Shell cargo test",
        "Bash → Shell 本地化，实际: {sem_bash:?}"
    );
    let sem_grep = sem_at(&running, 2, &grid).expect("Grep 工具行");
    assert_eq!(sem_grep, "Grep pattern: x", "实际: {sem_grep:?}");
    // 原因行 → 纯错误正文（剥缩进）
    let sem_reason = sem_at(&running, 3, &grid).expect("原因行");
    assert_eq!(
        sem_reason, "Error: something went wrong",
        "实际: {sem_reason:?}"
    );
    // 语义不含 chrome：无 ✓/×/竖线、无前导空格（§11 语义复制要点）
    for s in [&sem_read, &sem_bash, &sem_grep] {
        assert!(
            !s.contains('\u{2713}') && !s.contains('\u{d7}') && !s.contains('\u{2502}'),
            "无符号/竖线 chrome，实际: {s:?}"
        );
        assert!(!s.starts_with(' '), "无前导空格，实际: {s:?}");
    }

    // 非 running（工具行 + 原因行）：工具行语义 `{Verb} {summary}`；
    // 原因行剥缩进。genuine parent error（is_error=true），canonical reason
    // 为空时回退子工具 last_error 兜底。无顶层组头。
    let failed = super::subagent_group(
        im::Vector::from(vec![TuiRenderUnit::TuiToolCard(super::tool_card(
            "Grep", "src", true, false,
        ))]),
        false,
        true,
        None,
    );
    let sem_tool = sem_at(&failed, 0, &grid).expect("工具行");
    assert_eq!(sem_tool, "Grep src", "工具行语义，实际: {sem_tool:?}");
    assert!(
        !sem_tool.contains("Agent explorer"),
        "无顶层组头（agent_name 不出现），实际: {sem_tool:?}"
    );
    let sem_failed_reason = sem_at(&failed, 1, &grid).expect("failed 原因行");
    assert_eq!(
        sem_failed_reason, "Error: something went wrong",
        "非 running 原因行同样剥缩进，实际: {sem_failed_reason:?}"
    );
}

#[test]
fn test_semantic_subagent_without_tools_copies_entry_and_error_reason() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(80);
    let failed = super::subagent_group(im::Vector::new(), false, true, Some("child failed"));
    let lines = render::vm_to_lines(&failed, &grid);
    assert_eq!(lines.len(), 2);
    assert_eq!(sem_at(&failed, 0, &grid).as_deref(), Some("Agent explorer"));
    assert_eq!(sem_at(&failed, 1, &grid).as_deref(), Some("child failed"));
}

/// Bash 展开 `$ cmd` 行保留 command（§9）。
#[test]
fn test_semantic_bash_command_line() {
    let grid = GridSpec::grid_for(120);
    let mut bash_expanded = super::tool_card("Bash", "cargo test --workspace", false, false);
    bash_expanded.fold = FoldState::Expanded;
    bash_expanded.recompute_hash();
    let vm = TuiRenderUnit::TuiToolCard(bash_expanded);
    let lines = render::vm_to_lines(&vm, &grid);
    // 找 `$ cmd` 行（非空且含 `$ `）
    let idx = lines
        .iter()
        .position(|l| super::line_text(l).contains("$ cargo test --workspace"))
        .expect("`$ cmd` 行存在");
    let sem = sem_at(&vm, idx, &grid).expect("$ 行");
    assert_eq!(sem, "$ cargo test --workspace", "保留 $ 前缀与 command");
}

/// diff 行：剥离行号 gutter，保留 `+`/`-` patch 标记（§9）。
#[test]
fn test_semantic_diff_lines_strip_gutter() {
    let grid = GridSpec::grid_for(120);
    let card = super::edit_card_with_diff(EDIT_DIFF);
    let vm = TuiRenderUnit::TuiToolCard(card);
    let lines = render::vm_to_lines(&vm, &grid);
    let del_idx = lines
        .iter()
        .position(|l| super::line_text(l).contains("let x = 1"))
        .expect("del 行");
    let sem = sem_at(&vm, del_idx, &grid).expect("del 行");
    assert_eq!(
        sem, "-     let x = 1;",
        "patch 标记保留、行号剥离，实际: {sem:?}"
    );
    let add_idx = lines
        .iter()
        .position(|l| super::line_text(l).contains("let x = 2"))
        .expect("add 行");
    let sem = sem_at(&vm, add_idx, &grid).expect("add 行");
    assert_eq!(sem, "+     let x = 2;", "add 行同规则，实际: {sem:?}");
    // context 行：纯正文（符号为空格，剥离后无补丁标记）
    let ctx_idx = lines
        .iter()
        .position(|l| super::line_text(l).contains("fn main() {"))
        .expect("context 行");
    let sem = sem_at(&vm, ctx_idx, &grid).expect("context 行");
    assert_eq!(sem, "fn main() {", "context 行纯正文，实际: {sem:?}");
}

/// 普通输出行以数字开头（如 Bash 输出 `42  foo`）不误判为 diff 行。
#[test]
fn test_semantic_output_line_not_mistaken_for_diff() {
    let grid = GridSpec::grid_for(120);
    let mut card = super::tool_card("Bash", "echo 42", false, false);
    card.output_summary = "42  foo\nbar".into();
    card.fold = FoldState::Expanded;
    card.recompute_hash();
    let vm = TuiRenderUnit::TuiToolCard(card);
    let lines = render::vm_to_lines(&vm, &grid);
    let idx = lines
        .iter()
        .position(|l| super::line_text(l).contains("42  foo"))
        .expect("输出行");
    let sem = sem_at(&vm, idx, &grid).expect("输出行");
    assert_eq!(sem, "42  foo", "输出行不剥内容（非 diff gutter 模式）");
}

/// code block 行：剥 `│ ` gutter 与视觉背景 padding（现状无语言标签行/行号）。
#[test]
fn test_semantic_code_block_strips_gutter() {
    let grid = GridSpec::grid_for(120);
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: "```rs\nlet x = 1;\n```".to_string(),
            reasoning: None,
            message_id: None,
            content_hash: 0,
        }
        .into(),
    );
    let lines = render::vm_to_lines(&vm, &grid);
    let idx = lines
        .iter()
        .position(|l| super::line_text(l).contains("let x = 1"))
        .expect("code 行");
    let sem = sem_at(&vm, idx, &grid).expect("code 行");
    assert_eq!(sem, "let x = 1;", "剥 `│ ` gutter，实际: {sem:?}");
}

#[test]
fn test_semantic_code_block_preserves_source_trailing_spaces() {
    let grid = GridSpec::grid_for(120);
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: "```text\nvalue  \n```".to_string(),
            reasoning: None,
            message_id: None,
            content_hash: 0,
        }
        .into(),
    );
    let lines = render::vm_to_lines(&vm, &grid);
    let idx = lines
        .iter()
        .position(|line| super::line_text(line).contains("value"))
        .expect("code 行");
    let sem = sem_at(&vm, idx, &grid).expect("code 行");
    assert_eq!(sem, "value  ", "只剥视觉 padding，保留源码尾随空格");
}

/// user bubble：label 行（`You`）与正文行剥离前缀。
#[test]
fn test_semantic_user_bubble() {
    let grid = GridSpec::grid_for(120);
    let vm = TuiRenderUnit::TuiUserBubble(crate::kit::tui_render_unit::TuiUserBubble {
        text: "重构消息流".to_string(),
        attachments: Vec::new(),
        source: None,
        message_id: None,
        reminder: None,
        content_hash: 0,
    });
    // 行 0 = 正文（Wide 无前后空行；无 role label 行）
    let body = sem_at(&vm, 0, &grid).expect("正文行");
    assert_eq!(body, "重构消息流", "正文剥前缀，实际: {body:?}");
}

// ── [S3 §9] 过程区前缀（缩进 + 分叉）不进入复制语义 ──────────────────────

/// 过程区行（首行标记列符号 + `│` 续行 + 缩进留空）复制时剥净前缀：状态符号、
/// `│` 与缩进空格都不出现在语义文本里；工具行（header + 输出）与气泡混排
/// （reasoning 过程段 + md 正文段）逐行成立；台阶行（§6）返回空语义。
#[test]
fn test_semantic_process_prefix_and_step_are_stripped() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(80);

    // 工具卡：进入过程区（入口台阶独立成行）
    let tool = TuiRenderUnit::TuiToolCard(TuiToolCard {
        fold: FoldState::Expanded,
        output_summary: "out1\nout2".into(),
        ..super::tool_card("Read", "src/main.rs", false, false)
    });
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, ..) = render::vm_to_lines_with_options(
        &tool,
        &grid,
        &mut cache,
        None,
        EntryRenderOptions::isolated(ZoneTransition::EnterProcess(TextLineSource::User), false),
    );
    assert!(render::is_step_row(&lines[0]), "首行应是入口台阶");
    assert_eq!(
        sem_at_lines(&tool, &lines, 0, &grid).as_deref(),
        Some(""),
        "台阶行无用户内容（复制层整行跳过）"
    );
    assert_eq!(
        sem_at_lines(&tool, &lines, 1, &grid).as_deref(),
        Some("Read src/main.rs \u{2014} 2 lines"),
        "header 复制 label + summary + 完成后缀（无符号 / 台阶 / duration）"
    );
    assert_eq!(
        sem_at_lines(&tool, &lines, 2, &grid).as_deref(),
        Some("out1"),
        "输出行剥离缩进前缀"
    );
    assert_eq!(
        sem_at_lines(&tool, &lines, 3, &grid).as_deref(),
        Some("out2"),
        "输出行剥离缩进前缀"
    );

    // 气泡混排：reasoning 走过程区（首行标记列 `│` / 续行缩进），正文回基准列
    let bubble = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: "正文回答".to_string(),
            reasoning: Some(TuiReasoningBlock {
                text: "long thought".to_string(),
                fold: FoldState::Expanded,
                status: EntryStatus::Completed,
                is_running: false,
                started_at: None,
                duration_ms: Some(1_000),
            }),
            message_id: None,
            content_hash: 2,
        }
        .into(),
    );
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, ..) = render::vm_to_lines_with_options(
        &bubble,
        &grid,
        &mut cache,
        None,
        EntryRenderOptions::isolated(ZoneTransition::EnterProcess(TextLineSource::User), false),
    );
    let header_idx = lines
        .iter()
        .position(|l| super::line_text(l).contains("Thought for 1s"))
        .expect("reasoning header");
    assert_eq!(
        sem_at_lines(&bubble, &lines, header_idx, &grid).as_deref(),
        Some("Thought for 1s \u{b7} 1 lines"),
        "reasoning 摘要剥净前缀"
    );
    let thought_idx = lines
        .iter()
        .position(|l| super::line_text(l).contains("long thought"))
        .expect("reasoning 正文");
    assert_eq!(
        sem_at_lines(&bubble, &lines, thought_idx, &grid).as_deref(),
        Some("long thought"),
        "reasoning 续行剥净缩进"
    );
    let answer_idx = lines
        .iter()
        .position(|l| super::line_text(l).contains("正文回答"))
        .expect("正文行");
    assert_eq!(
        sem_at_lines(&bubble, &lines, answer_idx, &grid).as_deref(),
        Some("正文回答"),
        "正文段回基准列"
    );

    // 全量属性：语义文本不含任何结构字形（含台阶字形），也不以缩进空格开头
    for idx in 0..lines.len() {
        let Some(text) = sem_at_lines(&bubble, &lines, idx, &grid) else {
            continue;
        };
        assert!(
            !text.contains('\u{2502}')
                && !text.contains('\u{2500}')
                && !text.contains('\u{2570}')
                && !text.contains('\u{256d}'),
            "行 {idx} 语义文本残留结构字形：{text:?}"
        );
        assert!(
            !text.starts_with(' '),
            "行 {idx} 语义文本残留缩进空格：{text:?}"
        );
    }
}

/// 语义提取辅助：对已渲染行按 `local_idx` 取语义文本（复制路径口径）——
/// 与提取层同源：台阶行整行跳过（空语义），其后各行按「VM 自身行序」顺延
/// 1（入口台阶占 slot 行首）。
fn sem_at_lines(
    vm: &TuiRenderUnit,
    lines: &[Line<'static>],
    local_idx: usize,
    grid: &GridSpec,
) -> Option<String> {
    let line = lines.get(local_idx)?;
    let step_offset = usize::from(lines.first().is_some_and(render::is_step_row));
    crate::kit::message_area::render::semantic_line_text(
        &crate::kit::entry_render_cache::RenderEnv::current(),
        vm,
        local_idx.saturating_sub(step_offset),
        line,
        grid,
    )
}

/// 过程区符号行（系统 note / Todo 摘要）复制时同样剥净前缀与状态符号：
/// 首行语义 = 正文（`!` / `◼` 不进剪贴板），续行剥缩进，入口台阶行返回空语义。
#[test]
fn test_semantic_process_note_and_todo_strip_prefix() {
    let grid = GridSpec::grid_for(80);

    let note = TuiRenderUnit::TuiSystemNote(TuiSystemNote {
        text: "warning line\nsecond line".to_string(),
        level: TuiNoteLevel::Warning,
        content_hash: 7,
        standalone: false,
    });
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, ..) = render::vm_to_lines_with_options(
        &note,
        &grid,
        &mut cache,
        None,
        EntryRenderOptions::isolated(ZoneTransition::EnterProcess(TextLineSource::User), false),
    );
    assert!(
        render::is_step_row(&lines[0]),
        "note 首行应是入口台阶，实际 {:?}",
        super::line_text(&lines[0])
    );
    assert_eq!(
        sem_at_lines(&note, &lines, 0, &grid).as_deref(),
        Some(""),
        "台阶行无用户内容"
    );
    assert_eq!(
        sem_at_lines(&note, &lines, 1, &grid).as_deref(),
        Some("warning line"),
        "符号行剥净前缀与 `!`"
    );
    assert_eq!(
        sem_at_lines(&note, &lines, 2, &grid).as_deref(),
        Some("second line"),
        "续行剥净缩进"
    );

    let todo =
        TuiRenderUnit::TuiTodoSummary(TuiTodoSummary::new("3/7 tasks \u{b7} Running tests".into()));
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, ..) = render::vm_to_lines_with_options(
        &todo,
        &grid,
        &mut cache,
        None,
        EntryRenderOptions::isolated(ZoneTransition::EnterProcess(TextLineSource::User), false),
    );
    assert_eq!(
        sem_at_lines(&todo, &lines, 1, &grid).as_deref(),
        Some("3/7 tasks \u{b7} Running tests"),
        "Todo 摘要行剥净前缀与 `◼`"
    );
}
