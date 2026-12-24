use super::DiagramMode;
use super::MermaidStream;
use super::StreamUpdate;
use super::{detect_mode, strip_frontmatter};

use crate::mermaid::engine::render_inline;

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    mode: DiagramMode,
    trusted: String,
    trusted_end: usize,
    statements: usize,
    drawable: bool,
    paused: Option<String>,
    open_scope: Option<(String, usize)>,
    final_issue: Option<String>,
}

fn snapshot(update: &StreamUpdate<'_>) -> Snapshot {
    Snapshot {
        mode: update.mode,
        trusted: update.trusted.to_string(),
        trusted_end: update.trusted_end,
        statements: update.statements,
        drawable: update.drawable,
        paused: update.paused.map(str::to_string),
        open_scope: update
            .open_scope
            .map(|scope| (scope.label.to_string(), scope.statements)),
        final_issue: update.final_issue.map(str::to_string),
    }
}

fn replay_bytes(text: &str, chunk: usize) -> Snapshot {
    let mut stream = MermaidStream::new();
    let mut buffer = Vec::new();
    let mut last = None;
    for piece in text.as_bytes().chunks(chunk) {
        buffer.extend_from_slice(piece);
        if let Ok(prefix) = std::str::from_utf8(&buffer) {
            last = Some(snapshot(&stream.observe(prefix, false)));
        }
    }
    if let Ok(prefix) = std::str::from_utf8(&buffer) {
        last = Some(snapshot(&stream.observe(prefix, false)));
    }
    last.expect("at least one chunk was observed")
}

#[test]
fn flowchart_commits_only_complete_statements() {
    let mut stream = MermaidStream::new();
    let first = stream.observe("graph TD\n 用户--", false);
    assert_eq!(first.mode, DiagramMode::Flowchart);
    assert_eq!(first.trusted, "graph TD\n");
    assert_eq!(first.trusted_end, "graph TD\n".len());
    assert!(!first.drawable);

    let second = stream.observe("graph TD\n 用户-->系统\n 系统-->", false);
    assert!(second.trusted.contains("用户-->系统"));
    assert!(!second.trusted.contains("系统-->"));
    assert!(second.trusted_end <= "graph TD\n 用户-->系统\n".len());
    assert!(second.drawable);
}

#[test]
fn utf8_cuts_at_one_two_three_seven_sixty_four_and_4096_bytes_agree() {
    let body = "graph TD\n  用户-->系统\n  系统-->用户\n  用户 -- 发送;请求 --> 系统\n";
    let expected = "graph TD\n用户-->系统\n系统-->用户\n用户 -- 发送;请求 --> 系统\n";
    for chunk in [1, 2, 3, 7, 64, 4096] {
        let observed = replay_bytes(body, chunk);
        assert_eq!(observed.mode, DiagramMode::Flowchart, "chunk {chunk}");
        assert_eq!(observed.trusted, expected, "chunk {chunk}");
        assert!(
            observed.paused.is_none(),
            "chunk {chunk}: {:?}",
            observed.paused
        );
        assert_eq!(observed.statements, 4, "chunk {chunk}");
        assert!(observed.drawable, "chunk {chunk}");
    }
}

#[test]
fn arrow_split_between_chunks_is_not_committed_early() {
    let mut stream = MermaidStream::new();
    assert_eq!(
        stream.observe("graph TD\nA --", false).trusted,
        "graph TD\n"
    );
    assert_eq!(
        stream.observe("graph TD\nA --> B", false).trusted,
        "graph TD\n"
    );
    let completed = stream.observe("graph TD\nA --> B\n", false);
    assert_eq!(completed.trusted, "graph TD\nA --> B\n");
}

#[test]
fn semicolons_inside_flowchart_labels_do_not_split_statements() {
    let body = "graph TD\nA[\"x;y\"]-->B\nC -- p;q --> D\nE -->|r;s| F\n";
    let mut stream = MermaidStream::new();
    let update = stream.observe(body, false);
    assert!(
        update.paused.is_none(),
        "unexpected pause: {:?}",
        update.paused
    );
    assert_eq!(
        update.trusted,
        "graph TD\nA[\"x;y\"]-->B\nC -- p;q --> D\nE -->|r;s| F\n"
    );
    assert_eq!(update.statements, 4);
    assert_eq!(update.trusted.matches("x;y").count(), 1);
    assert_eq!(update.trusted.matches("r;s").count(), 1);
}

#[test]
fn nested_subgraphs_commit_only_after_the_outer_end() {
    let mut stream = MermaidStream::new();
    let opening = stream.observe(
        "graph TD\nA-->B\nsubgraph S[Group]\nC-->D\nsubgraph N\nE-->F\n",
        false,
    );
    assert_eq!(opening.trusted, "graph TD\nA-->B\n");
    assert_eq!(
        opening
            .open_scope
            .map(|scope| (scope.label.to_string(), scope.statements)),
        Some(("N".to_string(), 1))
    );

    let closed = stream.observe(
        "graph TD\nA-->B\nsubgraph S[Group]\nC-->D\nsubgraph N\nE-->F\nend\nend\nG-->H\n",
        false,
    );
    assert_eq!(closed.open_scope, None);
    assert_eq!(
        closed.trusted,
        "graph TD\nA-->B\nsubgraph S[Group]\nC-->D\nsubgraph N\nE-->F\nend\nend\nG-->H\n"
    );
    assert!(closed.drawable);
}

#[test]
fn incomplete_sequence_message_never_becomes_a_participant() {
    let mut stream = MermaidStream::new();
    let partial = stream.observe(
        "sequenceDiagram\nparticipant 用户\nparticipant 系统\n用户->>",
        false,
    );
    assert_eq!(
        partial.trusted,
        "sequenceDiagram\nparticipant 用户\nparticipant 系统\n"
    );
    assert!(partial.open_scope.is_none());
    assert!(partial.drawable);
    let participants_trusted = partial.trusted.to_string();

    let completed = stream.observe(
        "sequenceDiagram\nparticipant 用户\nparticipant 系统\n用户->>系统: 发送请求\n",
        false,
    );
    assert_eq!(
        completed.trusted,
        "sequenceDiagram\nparticipant 用户\nparticipant 系统\n用户->>系统: 发送请求\n"
    );
    assert!(!completed.trusted.contains("> 系统"));

    let participants_only = render_inline(&participants_trusted, DiagramMode::Sequence, 60)
        .expect("participant-only prefix renders")
        .lines()
        .join("\n");
    assert!(
        !participants_only.contains('>'),
        "incomplete arrow must not become a participant: {participants_only}"
    );
}

#[test]
fn sequence_semicolon_belongs_to_the_message() {
    let mut stream = MermaidStream::new();
    let update = stream.observe("sequenceDiagram\nA->>B: x;y\n", false);
    assert!(update.paused.is_none());
    assert_eq!(update.trusted, "sequenceDiagram\nA->>B: x;y\n");
    assert_eq!(update.statements, 2);
}

#[test]
fn sequence_alt_else_end_commits_after_the_outer_end() {
    let mut stream = MermaidStream::new();
    let opening = stream.observe(
        "sequenceDiagram\nparticipant A\nparticipant B\nalt ok\nA->>B: hi\nelse no\nA->>B: ho\n",
        false,
    );
    assert_eq!(
        opening.trusted,
        "sequenceDiagram\nparticipant A\nparticipant B\n"
    );
    assert_eq!(
        opening
            .open_scope
            .map(|scope| (scope.label.to_string(), scope.statements)),
        Some(("ok".to_string(), 2))
    );

    let closed = stream.observe(
        "sequenceDiagram\nparticipant A\nparticipant B\nalt ok\nA->>B: hi\nelse no\nA->>B: ho\nend\n",
        false,
    );
    assert_eq!(closed.open_scope, None);
    assert_eq!(
        closed.trusted,
        "sequenceDiagram\nparticipant A\nparticipant B\nalt ok\nA->>B: hi\nelse no\nA->>B: ho\nend\n"
    );
}

#[test]
fn mismatched_sequence_continuation_pauses() {
    let mut stream = MermaidStream::new();
    let update = stream.observe("sequenceDiagram\nloop x\nA->>B: hi\nelse no\nend\n", false);
    let paused = update.paused.expect("mismatched else must pause");
    assert!(
        paused.contains("unrecognized"),
        "unexpected pause: {paused}"
    );
    assert_eq!(update.trusted, "sequenceDiagram\n");
}

#[test]
fn unknown_complete_statement_pauses_and_keeps_the_tail() {
    let source = "graph TD\nA-->B\nthis is not valid\nC-->D\n";
    let mut stream = MermaidStream::new();
    let update = stream.observe(source, false);
    assert_eq!(update.trusted, "graph TD\nA-->B\n");
    assert!(update.paused.is_some());
    assert_eq!(update.trusted_end, "graph TD\nA-->B\n".len());

    let later = stream.observe(&format!("{source}E-->F\n"), false);
    assert_eq!(later.trusted, "graph TD\nA-->B\n");
    assert!(later.paused.is_some());
}

#[test]
fn terminal_unclosed_scope_is_reported() {
    let mut stream = MermaidStream::new();
    let update = stream.observe("graph TD\nsubgraph S\nA-->B\n", true);
    assert_eq!(update.trusted, "graph TD\n");
    assert!(
        update
            .final_issue
            .is_some_and(|reason| reason.contains("unclosed subgraph")),
        "unexpected terminal issue: {:?}",
        update.final_issue
    );
}

#[test]
fn terminal_commits_a_final_statement_without_newline() {
    let mut stream = MermaidStream::new();
    let update = stream.observe("graph TD\nA-->B", true);
    assert_eq!(update.trusted, "graph TD\nA-->B\n");
    assert!(update.final_issue.is_none());
}

#[test]
fn source_replacement_resets_the_incremental_state() {
    let mut stream = MermaidStream::new();
    let first = stream.observe("graph TD\nA-->B\n", false);
    assert_eq!(first.trusted, "graph TD\nA-->B\n");
    let replaced = stream.observe("graph LR\nC-->D\n", false);
    assert_eq!(replaced.trusted, "graph LR\nC-->D\n");
}

#[test]
fn mode_detection_requires_a_complete_header_line() {
    assert_eq!(detect_mode("graph TD", false), DiagramMode::Unknown);
    assert_eq!(detect_mode("graph TD\n", false), DiagramMode::Flowchart);
    assert_eq!(detect_mode("flowchart LR\n", false), DiagramMode::Flowchart);
    assert_eq!(detect_mode("sequ", false), DiagramMode::Unknown);
    assert_eq!(
        detect_mode("sequenceDiagram\n", false),
        DiagramMode::Sequence
    );
    assert_eq!(detect_mode("stateDiagram-v2\n", false), DiagramMode::State);
    assert_eq!(detect_mode("classDiagram\n", false), DiagramMode::Class);
    assert_eq!(detect_mode("erDiagram\n", false), DiagramMode::Er);
    assert_eq!(detect_mode("pie\n", false), DiagramMode::Pie);
    assert_eq!(detect_mode("journey\n", false), DiagramMode::Journey);
    assert_eq!(detect_mode("gantt\n", false), DiagramMode::Gantt);
    assert_eq!(detect_mode("timeline\n", false), DiagramMode::Timeline);
    assert_eq!(detect_mode("gitGraph\n", false), DiagramMode::GitGraph);
    assert_eq!(detect_mode("mindmap\n", false), DiagramMode::Mindmap);
    assert_eq!(detect_mode("quadrantChart\n", false), DiagramMode::Quadrant);
    assert_eq!(
        detect_mode("requirementDiagram\n", false),
        DiagramMode::Requirement
    );
    assert_eq!(detect_mode("sankey-beta\n", false), DiagramMode::Sankey);
    assert_eq!(detect_mode("xychart-beta\n", false), DiagramMode::XyChart);
    assert_eq!(
        detect_mode("architecture-beta\n", false),
        DiagramMode::Architecture
    );
    assert_eq!(detect_mode("packet-beta\n", false), DiagramMode::Packet);
    assert_eq!(detect_mode("block-beta\n", false), DiagramMode::Block);
    assert_eq!(detect_mode("radar-beta\n", false), DiagramMode::Radar);
    assert_eq!(detect_mode("treeView-beta\n", false), DiagramMode::TreeView);
    for mode in [
        DiagramMode::State,
        DiagramMode::Pie,
        DiagramMode::GitGraph,
        DiagramMode::Packet,
        DiagramMode::Radar,
        DiagramMode::TreeView,
    ] {
        assert!(mode.renders_when_closed(), "{mode:?} 闭合后应交由渲染器");
        assert!(!mode.streams(), "{mode:?} 不支持边生成边预览");
    }
}

#[test]
fn sequence_box_after_messages_pauses() {
    let mut stream = MermaidStream::new();
    let update = stream.observe(
        "sequenceDiagram\nA->>B: hi\nbox \"group\"\nparticipant C\nend\n",
        false,
    );
    assert!(update.paused.is_some());
    assert_eq!(update.trusted, "sequenceDiagram\nA->>B: hi\n");
}

#[test]
fn plain_dotted_and_thick_edges_are_recognized() {
    let body = "graph TD\nA -.- B\nA -.-> C\nA === D\nA ~~~ E\n";
    let mut stream = MermaidStream::new();
    let update = stream.observe(body, false);
    assert!(
        update.paused.is_none(),
        "unexpected pause: {:?}",
        update.paused
    );
    assert_eq!(
        update.trusted,
        "graph TD\nA -.- B\nA -.-> C\nA === D\nA ~~~ E\n"
    );
    assert_eq!(update.statements, 5);
}

#[test]
fn ampersand_fan_out_is_recognized() {
    let body = "graph LR\nA & B --> C & D\n";
    let mut stream = MermaidStream::new();
    let update = stream.observe(body, false);
    assert!(
        update.paused.is_none(),
        "unexpected pause: {:?}",
        update.paused
    );
    assert_eq!(update.trusted, body);
    assert!(update.drawable);
}

/// 流式切分回归：中文标签、`<br/>`、点线边标签与引号内的标点，
/// 在任意 chunk 边界都只能提交完整语句。
#[test]
fn chunked_labels_br_tags_dotted_labels_and_quotes_commit_only_whole_statements() {
    let body = "graph TD\n  用户[\"中文<br/>标签\"] -.-> 系统\n  系统 -- \"引号, 标签\" --> 用户\n  用户 -. 点线文字 .-> 系统\n";
    let expected = "graph TD\n用户[\"中文<br/>标签\"] -.-> 系统\n系统 -- \"引号, 标签\" --> 用户\n用户 -. 点线文字 .-> 系统\n";
    for chunk in [1, 2, 3, 5, 7, 64] {
        let observed = replay_bytes(body, chunk);
        assert_eq!(observed.mode, DiagramMode::Flowchart, "chunk {chunk}");
        assert!(
            observed.paused.is_none(),
            "chunk {chunk}: {:?}",
            observed.paused
        );
        assert_eq!(observed.trusted, expected, "chunk {chunk}");
        assert_eq!(observed.statements, 4, "chunk {chunk}");
        assert!(observed.drawable, "chunk {chunk}");
    }
}

/// 在箭头、引号标签与点线标签内部切分：切点前不得提交半条语句。
#[test]
fn cuts_inside_arrows_quotes_and_dotted_labels_never_commit_half_a_statement() {
    let full = "graph TD\nA[\"开始<br/>结束\"] -.-> B\nB -- \"x, y\" --> C\nC -. 点线 .-> D\n";
    for cut in 1..full.len() {
        if !full.is_char_boundary(cut) {
            continue;
        }
        let mut stream = MermaidStream::new();
        let first = stream.observe(&full[..cut], false);
        assert!(
            full.starts_with(first.trusted)
                && (first.trusted.is_empty() || first.trusted.ends_with('\n')),
            "cut {cut} committed a partial statement: {:?}",
            first.trusted
        );
        assert!(first.paused.is_none(), "cut {cut}: {:?}", first.paused);
        let second = stream.observe(full, false);
        assert_eq!(second.trusted, full, "cut {cut}");
        assert!(second.paused.is_none(), "cut {cut}: {:?}", second.paused);
        assert_eq!(second.statements, 4, "cut {cut}");
    }
}

#[test]
fn sequence_title_is_not_committed_because_the_renderer_cannot_consume_it() {
    let mut stream = MermaidStream::new();
    let update = stream.observe("sequenceDiagram\nA->>B: hi\ntitle Flow\n", false);
    assert!(update.paused.is_some());
    assert_eq!(update.trusted, "sequenceDiagram\nA->>B: hi\n");
}

#[test]
fn messages_inside_a_participant_box_pause() {
    let mut stream = MermaidStream::new();
    let update = stream.observe("sequenceDiagram\nbox \"group\"\nA->>B: hi\nend\n", false);
    assert!(update.paused.is_some());
    assert_eq!(update.trusted, "sequenceDiagram\n");
}

#[test]
fn a_single_dash_stays_part_of_the_node_id() {
    let mut stream = MermaidStream::new();
    let update = stream.observe("graph TD\nA-1 --> B\n", false);
    assert!(
        update.paused.is_none(),
        "unexpected pause: {:?}",
        update.paused
    );
    assert_eq!(update.trusted, "graph TD\nA-1 --> B\n");
}

#[test]
fn a_multiline_quoted_label_stays_one_statement() {
    let body = "graph TD\nA[\"第一行\n第二行\"] --> B\n";
    let mut stream = MermaidStream::new();
    let update = stream.observe(body, false);
    assert!(
        update.paused.is_none(),
        "unexpected pause: {:?}",
        update.paused
    );
    assert_eq!(update.trusted, body);
}

#[test]
fn block_and_block_beta_are_recognized_without_streaming() {
    for header in ["block\n", "block-beta\n", "Block\n"] {
        let mode = detect_mode(header, false);
        assert_eq!(mode, DiagramMode::Block, "header {header:?}");
        assert!(!mode.streams(), "block 只能闭合后整份排版");
        assert!(mode.renders_when_closed(), "block 闭合后应排终稿");
    }
    assert_eq!(
        detect_mode("bloc\n", false),
        DiagramMode::SourceOnly,
        "未识别的关键字保持源码"
    );
}

/// 13 类新增 limu 图型：关键字按 limu 0.2.2 detect 实际接受的首行。
#[test]
fn additional_diagrams_are_recognized_by_their_keywords() {
    for (header, expected) in [
        ("kanban\n", DiagramMode::Kanban),
        ("C4Context\n", DiagramMode::C4),
        ("C4Container\n", DiagramMode::C4),
        ("C4Component\n", DiagramMode::C4),
        ("C4Dynamic\n", DiagramMode::C4),
        ("C4Deployment\n", DiagramMode::C4),
        ("agentflow-beta LR\n", DiagramMode::AgentFlow),
        ("cynefin-beta\n", DiagramMode::Cynefin),
        ("cynefin-beta:\n", DiagramMode::Cynefin),
        ("eventmodeling\n", DiagramMode::EventModeling),
        ("info\n", DiagramMode::Info),
        ("ishikawa\n", DiagramMode::Ishikawa),
        ("ishikawa-beta\n", DiagramMode::Ishikawa),
        ("railroad-beta\n", DiagramMode::Railroad),
        ("railroad-ebnf-beta\n", DiagramMode::Railroad),
        ("railroad-abnf-beta\n", DiagramMode::Railroad),
        ("railroad-peg-beta\n", DiagramMode::Railroad),
        ("swimlane-beta LR\n", DiagramMode::Swimlane),
        ("treemap\n", DiagramMode::Treemap),
        ("treemap-beta\n", DiagramMode::Treemap),
        ("usecase-beta\n", DiagramMode::UseCase),
        ("venn-beta\n", DiagramMode::Venn),
        ("wardley-beta\n", DiagramMode::Wardley),
        ("radar-beta\n", DiagramMode::Radar),
        ("treeView-beta\n", DiagramMode::TreeView),
    ] {
        assert_eq!(detect_mode(header, false), expected, "header {header:?}");
    }
    // limu 只接受带 -beta 的 agentflow；裸关键字不能误判为可绘制。
    assert_eq!(detect_mode("agentflow\n", false), DiagramMode::SourceOnly);
    assert_eq!(detect_mode("treemaps\n", false), DiagramMode::SourceOnly);
}

#[test]
fn strict_keywords_keep_their_source_only_case_variants() {
    // limu 0.2.2 的 detector 大小写敏感；这些输入在识别改宽之前只展示源码。
    for header in [
        "KANBAN\n",
        "c4context\n",
        "TREEMAP-BETA\n",
        "AgentFlow-beta\n",
        "Cynefin-Beta\n",
        "EVENTMODELING\n",
        "Info\n",
        "ISHIKAWA\n",
        "Railroad-Beta\n",
        "Swimlane-Beta\n",
        "UseCase-Beta\n",
        "Venn-Beta\n",
        "Wardley-Beta\n",
        "RADAR-BETA\n",
        "TreeView-Beta\n",
    ] {
        assert_eq!(
            detect_mode(header, false),
            DiagramMode::SourceOnly,
            "大小写变体必须保持源码视图: {header:?}"
        );
    }
    // 原有 20 类主路径仍按 main 的宽松大小写识别。
    for (header, expected) in [
        ("GRAPH TD\n", DiagramMode::Flowchart),
        ("SEQUENCEDIAGRAM\n", DiagramMode::Sequence),
        ("Block\n", DiagramMode::Block),
        ("Architecture-Beta\n", DiagramMode::Architecture),
    ] {
        assert_eq!(detect_mode(header, false), expected, "header {header:?}");
    }
}

#[test]
fn new_limu_diagrams_render_only_after_closure() {
    for mode in [
        DiagramMode::Kanban,
        DiagramMode::C4,
        DiagramMode::AgentFlow,
        DiagramMode::Cynefin,
        DiagramMode::EventModeling,
        DiagramMode::Info,
        DiagramMode::Ishikawa,
        DiagramMode::Railroad,
        DiagramMode::Swimlane,
        DiagramMode::Treemap,
        DiagramMode::UseCase,
        DiagramMode::Venn,
        DiagramMode::Wardley,
        DiagramMode::Radar,
        DiagramMode::TreeView,
    ] {
        assert!(!mode.streams(), "{mode:?} 不做流式预览");
        assert!(mode.renders_when_closed(), "{mode:?} 闭合后应排终稿");
    }
}

#[test]
fn frontmatter_is_skipped_before_detecting_the_diagram_type() {
    let source = "---\ntitle: Orders\n---\nflowchart TD\nA-->B\n";
    assert_eq!(detect_mode(source, false), DiagramMode::Flowchart);
    assert_eq!(
        detect_mode("---\ntitle: Orders\n---\n", false),
        DiagramMode::Unknown,
        "frontmatter 之后还没有图型头"
    );
    assert_eq!(
        detect_mode("---\ntitle: Orders\nflowchart TD\n", false),
        DiagramMode::Unknown,
        "未闭合 frontmatter 不能猜图型"
    );
    // 渲染入口统一用 `strip_frontmatter` 去头后再解析，因此所有图型都能识别
    // frontmatter；不再是「只有 limu 支持的图型才识别」的旧口径。
    assert_eq!(
        detect_mode(
            "---\ntitle: Orders\n---\nstateDiagram-v2\n[*] --> A\n",
            true
        ),
        DiagramMode::State
    );
    assert_eq!(
        strip_frontmatter("---\ntitle: Orders\n---\nstateDiagram-v2\n[*] --> A\n"),
        "stateDiagram-v2\n[*] --> A\n"
    );
    assert_eq!(
        strip_frontmatter("graph TD\nA-->B\n"),
        "graph TD\nA-->B\n",
        "没有 frontmatter 时原样返回"
    );
    assert_eq!(
        strip_frontmatter("---\ntitle: Orders\nflowchart TD\n"),
        "---\ntitle: Orders\nflowchart TD\n",
        "未闭合 frontmatter 不丢正文，交给解析器报错"
    );
}

/// YAML 块标量里的缩进 `---` 是内容，不是闭合行；闭合行必须与开头同缩进。
#[test]
fn frontmatter_block_scalar_keeps_indented_separators() {
    let source = "---\ntitle: |\n  ---\n---\nflowchart LR\nA-->B\n";
    assert_eq!(detect_mode(source, true), DiagramMode::Flowchart);
    assert_eq!(
        strip_frontmatter(source),
        "flowchart LR\nA-->B\n",
        "`title: |` 下的缩进 `---` 必须保留在 frontmatter 内容里"
    );

    let mut stream = MermaidStream::new();
    let update = stream.observe(source, false);
    assert_eq!(update.mode, DiagramMode::Flowchart);
    assert_eq!(
        update.trusted, source,
        "整段 frontmatter（含块标量内容）进入可信前缀"
    );
}

#[test]
fn frontmatter_enters_the_trusted_prefix_once() {
    let source = "---\ntitle: Orders\n---\nflowchart TD\nA-->B\n";
    let mut stream = MermaidStream::new();
    let partial = stream.observe("---\ntitle: Orders\n", false);
    assert_eq!(partial.mode, DiagramMode::Unknown);
    assert!(partial.trusted.is_empty());

    let update = stream.observe(source, false);
    assert_eq!(update.mode, DiagramMode::Flowchart);
    assert_eq!(update.trusted, source);
    assert_eq!(update.trusted_end, source.len());
    assert!(update.drawable);

    // 同一份源码重复观察不能把 frontmatter 再提交一次。
    let again = stream.observe(source, false);
    assert_eq!(again.trusted, source);
}

#[test]
fn block_frontmatter_is_fully_closed_before_it_is_trusted() {
    let source = "---\ntitle: Groups\n---\nblock\n  A B\n";
    let mut stream = MermaidStream::new();
    let update = stream.observe(source, false);
    // block 不流式：流状态仍识别类型，但可信前缀保持为空，由闭合终稿整份渲染。
    assert_eq!(update.mode, DiagramMode::Block);
    assert!(update.trusted.is_empty());
}
