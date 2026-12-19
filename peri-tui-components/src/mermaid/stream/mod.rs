//! Mermaid 语句级增量确认。
//!
//! [Why 自己拆语句] 上游 0.58.0 的流图拆分只看引号与括号，`A -- x;y --> B`
//! 和 `A -->|x;y| B` 会在标签分号处断句，产生并不存在的节点。这里按图型维护
//! 扫描游标，只提交完整且能识别的语句；作用域（`subgraph/end`、`alt/end` 等）
//! 在最外层闭合后才整组进入已确认前缀。

/// 首行声明的图型。只有流图与时序图支持边生成边预览；其余类型在围栏闭合后
/// 整份渲染。`SourceOnly` 只留给库能画但当前不接入的未知类型。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiagramMode {
    /// 首行还不完整，无法判断类型。
    #[default]
    Unknown,
    Flowchart,
    Sequence,
    State,
    Class,
    Er,
    Pie,
    Journey,
    Gantt,
    Timeline,
    GitGraph,
    Mindmap,
    Quadrant,
    Requirement,
    Sankey,
    XyChart,
    Architecture,
    Packet,
    /// `radar-beta`：limu-ascii 0.2.2 起可画。
    Radar,
    /// `treeView-beta`：limu-ascii 0.2.2 起可画。
    TreeView,
    /// `block` / `block-beta`：由 limu 后端绘制，闭合后才排终稿。
    ///
    /// 只有 `EnginePolicy` 选中 limu 时才出现；按图型回退 mermaid-text 时按
    /// [`Self::SourceOnly`] 处理（只展示源码，不画图、不报能力错误）。
    Block,
    /// `kanban`：limu-ascii 可画，闭合后整份渲染。
    Kanban,
    /// `C4Context` / `C4Container` / `C4Component` / `C4Dynamic` / `C4Deployment`。
    C4,
    /// `agentflow-beta`。
    AgentFlow,
    /// `cynefin-beta`（可带 `:` 前缀分隔）。
    Cynefin,
    /// `eventmodeling`。
    EventModeling,
    /// `info`。
    Info,
    /// `ishikawa` / `ishikawa-beta`。
    Ishikawa,
    /// `railroad-beta` 及其 EBNF/ABNF/PEG 方言。
    Railroad,
    /// `swimlane-beta`。
    Swimlane,
    /// `treemap` / `treemap-beta`。
    Treemap,
    /// `usecase-beta`。
    UseCase,
    /// `venn-beta`。
    Venn,
    /// `wardley-beta`。
    Wardley,
    /// 其他未知类型保留源码。
    SourceOnly,
}

impl DiagramMode {
    /// 变体数量；引擎策略用定长数组存放按图型覆盖。
    pub(crate) const COUNT: usize = 35;

    /// 全部图型，按声明顺序；默认表、env 覆盖与逐类断言共用。
    pub const ALL: [Self; Self::COUNT] = [
        Self::Unknown,
        Self::Flowchart,
        Self::Sequence,
        Self::State,
        Self::Class,
        Self::Er,
        Self::Pie,
        Self::Journey,
        Self::Gantt,
        Self::Timeline,
        Self::GitGraph,
        Self::Mindmap,
        Self::Quadrant,
        Self::Requirement,
        Self::Sankey,
        Self::XyChart,
        Self::Architecture,
        Self::Packet,
        Self::Radar,
        Self::TreeView,
        Self::Block,
        Self::Kanban,
        Self::C4,
        Self::AgentFlow,
        Self::Cynefin,
        Self::EventModeling,
        Self::Info,
        Self::Ishikawa,
        Self::Railroad,
        Self::Swimlane,
        Self::Treemap,
        Self::UseCase,
        Self::Venn,
        Self::Wardley,
        Self::SourceOnly,
    ];

    pub(crate) fn index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub fn streams(self) -> bool {
        matches!(self, Self::Flowchart | Self::Sequence)
    }

    /// 只有 limu 后端能画的图型：`block`、radar/treeView 与 13 类 limu-only 图型。
    ///
    /// 这些图型没有等价的 mermaid-text 渲染器；按图型回退时只展示源码，
    /// 不排队排版，也不产生能力错误。
    #[must_use]
    pub(crate) fn limu_only(self) -> bool {
        matches!(
            self,
            Self::Block
                | Self::Radar
                | Self::TreeView
                | Self::Kanban
                | Self::C4
                | Self::AgentFlow
                | Self::Cynefin
                | Self::EventModeling
                | Self::Info
                | Self::Ishikawa
                | Self::Railroad
                | Self::Swimlane
                | Self::Treemap
                | Self::UseCase
                | Self::Venn
                | Self::Wardley
        )
    }

    #[must_use]
    pub fn renders_when_closed(self) -> bool {
        matches!(
            self,
            Self::Flowchart
                | Self::Sequence
                | Self::State
                | Self::Class
                | Self::Er
                | Self::Pie
                | Self::Journey
                | Self::Gantt
                | Self::Timeline
                | Self::GitGraph
                | Self::Mindmap
                | Self::Quadrant
                | Self::Requirement
                | Self::Sankey
                | Self::XyChart
                | Self::Architecture
                | Self::Packet
                | Self::Radar
                | Self::TreeView
                | Self::Block
                | Self::Kanban
                | Self::C4
                | Self::AgentFlow
                | Self::Cynefin
                | Self::EventModeling
                | Self::Info
                | Self::Ishikawa
                | Self::Railroad
                | Self::Swimlane
                | Self::Treemap
                | Self::UseCase
                | Self::Venn
                | Self::Wardley
        )
    }
}

/// 只检查首行是否已经完整到达；未完整的行仍可能被下一个 token 改写。
///
/// 起始的 YAML frontmatter（`---` … `---`）会被跳过再判断图型。两个后端都不直接
/// 消费原文：渲染入口统一用 [`strip_frontmatter`] 去头后再解析，因此所有图型都能
/// 识别 frontmatter。frontmatter 尚未闭合时无法判断类型。
#[must_use]
pub fn detect_mode(source: &str, terminal: bool) -> DiagramMode {
    let content_start = match scan_frontmatter(source, terminal) {
        Frontmatter::None => 0,
        Frontmatter::Closed(end) => end,
        Frontmatter::Open => return DiagramMode::Unknown,
    };
    let Some(line) = first_content_line(&source[content_start..], terminal) else {
        return DiagramMode::Unknown;
    };
    let raw = line.split_whitespace().next().unwrap_or_default();
    match raw {
        // 原有 20 类沿用 main 的宽松识别：首词不分大小写，主路径行为不变。
        keyword if keyword.eq_ignore_ascii_case("graph") => DiagramMode::Flowchart,
        keyword if keyword.eq_ignore_ascii_case("flowchart") => DiagramMode::Flowchart,
        keyword if keyword.eq_ignore_ascii_case("sequencediagram") => DiagramMode::Sequence,
        keyword
            if keyword.eq_ignore_ascii_case("statediagram")
                || keyword.eq_ignore_ascii_case("statediagram-v2") =>
        {
            DiagramMode::State
        }
        keyword if keyword.eq_ignore_ascii_case("classdiagram") => DiagramMode::Class,
        keyword if keyword.eq_ignore_ascii_case("erdiagram") => DiagramMode::Er,
        keyword if keyword.eq_ignore_ascii_case("pie") => DiagramMode::Pie,
        keyword if keyword.eq_ignore_ascii_case("journey") => DiagramMode::Journey,
        keyword if keyword.eq_ignore_ascii_case("gantt") => DiagramMode::Gantt,
        keyword if keyword.eq_ignore_ascii_case("timeline") => DiagramMode::Timeline,
        keyword if keyword.eq_ignore_ascii_case("gitgraph") => DiagramMode::GitGraph,
        keyword if keyword.eq_ignore_ascii_case("mindmap") => DiagramMode::Mindmap,
        keyword if keyword.eq_ignore_ascii_case("quadrantchart") => DiagramMode::Quadrant,
        keyword if keyword.eq_ignore_ascii_case("requirementdiagram") => DiagramMode::Requirement,
        keyword
            if keyword.eq_ignore_ascii_case("sankey")
                || keyword.eq_ignore_ascii_case("sankey-beta") =>
        {
            DiagramMode::Sankey
        }
        keyword
            if keyword.eq_ignore_ascii_case("xychart")
                || keyword.eq_ignore_ascii_case("xychart-beta") =>
        {
            DiagramMode::XyChart
        }
        keyword
            if keyword.eq_ignore_ascii_case("architecture")
                || keyword.eq_ignore_ascii_case("architecture-beta") =>
        {
            DiagramMode::Architecture
        }
        keyword
            if keyword.eq_ignore_ascii_case("packet")
                || keyword.eq_ignore_ascii_case("packet-beta") =>
        {
            DiagramMode::Packet
        }
        keyword
            if keyword.eq_ignore_ascii_case("block")
                || keyword.eq_ignore_ascii_case("block-beta") =>
        {
            DiagramMode::Block
        }
        // limu 0.2.2 的 detector 对 radar/treeView 要求 `-beta` 且大小写敏感。
        "radar-beta" => DiagramMode::Radar,
        "treeView-beta" => DiagramMode::TreeView,
        // 13 类 limu-only 图型只按原始首词大小写敏感匹配：limu 0.2.2 的 detector
        // 只接受这些原样写法，大小写变体（`KANBAN`、`c4context`）在改动前一直是
        // 源码视图；若先小写再匹配，它们会进入 limu 并得到 `Unsupported`。
        // 别名逐条对照 0.2.2 的 detector 与 parser：parser 实际接受的首行写法
        // （含全部 `*-beta`）。注意 ishikawa/railroad/wardley 的 parser 自身折叠
        // 大小写，但 detector 不折叠；Peri 跟随 detector，保持改动前的回退口径。
        "kanban" => DiagramMode::Kanban,
        "C4Context" | "C4Container" | "C4Component" | "C4Dynamic" | "C4Deployment" => {
            DiagramMode::C4
        }
        "agentflow-beta" => DiagramMode::AgentFlow,
        "cynefin-beta" | "cynefin-beta:" => DiagramMode::Cynefin,
        "eventmodeling" => DiagramMode::EventModeling,
        "info" => DiagramMode::Info,
        "ishikawa" | "ishikawa-beta" => DiagramMode::Ishikawa,
        "railroad-beta" | "railroad-ebnf-beta" | "railroad-abnf-beta" | "railroad-peg-beta" => {
            DiagramMode::Railroad
        }
        "swimlane-beta" => DiagramMode::Swimlane,
        "treemap" | "treemap-beta" => DiagramMode::Treemap,
        "usecase-beta" => DiagramMode::UseCase,
        "venn-beta" => DiagramMode::Venn,
        "wardley-beta" => DiagramMode::Wardley,
        _ => DiagramMode::SourceOnly,
    }
}

/// 渲染用规范源码：去掉开头闭合的 YAML frontmatter。
///
/// 只影响解析、布局与概览；消息区展示、尾部切片与复制仍使用原文。frontmatter
/// 不存在或未闭合时原样返回，让解析器给出确定的错误，而不是静默丢弃正文。
#[must_use]
pub fn strip_frontmatter(source: &str) -> &str {
    match scan_frontmatter(source, true) {
        Frontmatter::Closed(end) => &source[end..],
        Frontmatter::None | Frontmatter::Open => source,
    }
}

/// 首个内容行之前的 YAML frontmatter 扫描结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frontmatter {
    /// 没有 frontmatter。
    None,
    /// 闭合 frontmatter 在 `end`（闭合行之后）结束。
    Closed(usize),
    /// 起始 `---` 已出现但还没有闭合行。
    Open,
}

fn scan_frontmatter(source: &str, terminal: bool) -> Frontmatter {
    let Some(start) = first_content_offset(source, terminal) else {
        return Frontmatter::None;
    };
    let Some((mut cursor, line)) = line_at(source, start, terminal) else {
        return Frontmatter::None;
    };
    let opening = line.trim_end();
    let indent = &opening[..opening.len() - opening.trim_start().len()];
    if opening.trim_start() != "---" {
        return Frontmatter::None;
    }
    // 闭合行必须与开头同缩进：YAML 块标量里缩进的 `---` 只是内容。
    while let Some((next, line)) = line_at(source, cursor, terminal) {
        cursor = next;
        if line.trim_end().strip_prefix(indent) == Some("---") {
            return Frontmatter::Closed(cursor);
        }
    }
    Frontmatter::Open
}

/// 首个非空、非 `%%` 注释内容行的起始字节；未完整到达的行不参与判断。
fn first_content_offset(source: &str, terminal: bool) -> Option<usize> {
    let mut cursor = 0;
    while let Some((next, line)) = line_at(source, cursor, terminal) {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with("%%") {
            return Some(cursor);
        }
        cursor = next;
    }
    None
}

/// 读取 `start` 起的一整行；返回 (下一行起点, 去掉行尾 CR 的文本)。
/// 最后一行没有换行且未 terminal 时返回 `None`。
fn line_at(source: &str, start: usize, terminal: bool) -> Option<(usize, &str)> {
    if start >= source.len() {
        return None;
    }
    match source[start..].find('\n') {
        Some(index) => {
            let end = start + index;
            Some((end + 1, source[start..end].trim_end_matches('\r')))
        }
        None => terminal.then_some((source.len(), source[start..].trim_end_matches('\r'))),
    }
}

fn first_content_line(source: &str, terminal: bool) -> Option<&str> {
    for segment in source.split_inclusive('\n') {
        let completed = segment.ends_with('\n') || terminal;
        if !completed {
            return None;
        }
        let line = segment.trim_end_matches('\n').trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        return Some(line);
    }
    None
}

/// 闭合围栏的完整语义校验。流图/时序图走与流式相同的语句识别器；
/// 状态图、类图、ER 图交给上游解析器验收。
pub fn validate_final(source: &str, mode: DiagramMode) -> Result<(), String> {
    if !mode.streams() {
        return Ok(());
    }
    let mut stream = MermaidStream::new();
    let update = stream.observe(source, true);
    if update.mode == DiagramMode::Unknown {
        return Err("diagram header is missing or incomplete".to_string());
    }
    if let Some(reason) = update.paused {
        return Err(reason.to_string());
    }
    if let Some(reason) = update.final_issue {
        return Err(reason.to_string());
    }
    Ok(())
}

/// 最外层尚未闭合的作用域，供预览界面显示组名与内部语句数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenScopeView<'a> {
    pub label: &'a str,
    pub statements: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct StreamUpdate<'a> {
    pub mode: DiagramMode,
    /// 已经确认、可以交给渲染器的源码前缀。
    pub trusted: &'a str,
    /// 已确认前缀在原始正文中的结束字节位置。
    pub trusted_end: usize,
    /// 已经消费的语句数（含作用域内部）。只供测试诊断。
    #[cfg(test)]
    pub statements: usize,
    /// 是否已有可画的节点/参与者/消息/边。
    pub drawable: bool,
    pub paused: Option<&'a str>,
    pub open_scope: Option<OpenScopeView<'a>>,
    /// 仅在 `terminal` 为真时给出：未闭合作用域或未完成语句。
    pub final_issue: Option<&'a str>,
}

/// 一个 Mermaid 正文的增量确认状态。接收完整正文，只扫描新增字节。
#[derive(Debug, Default)]
pub struct MermaidStream {
    mode: DiagramMode,
    source_seen: String,
    scanned: usize,
    trusted: String,
    trusted_end: usize,
    statements: usize,
    drawable: bool,
    header_seen: bool,
    messages_started: bool,
    paused: Option<String>,
    incomplete: Option<String>,
    final_issue: Option<String>,
    frontmatter_committed: bool,
    scopes: Vec<Scope>,
}

#[derive(Debug)]
struct Scope {
    kind: ScopeKind,
    label: String,
    raw_start: usize,
    statements: usize,
    drawable: bool,
}

#[derive(Debug)]
enum ScopeKind {
    Subgraph,
    Sequence(SequenceBlock),
    Box,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SequenceBlock {
    Loop,
    Alt,
    Opt,
    Par,
    Critical,
    Break,
    Rect,
}

impl SequenceBlock {
    fn continuation(self) -> Option<&'static str> {
        match self {
            Self::Alt => Some("else"),
            Self::Par => Some("and"),
            Self::Critical => Some("option"),
            Self::Loop | Self::Opt | Self::Break | Self::Rect => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Loop => "loop",
            Self::Alt => "alt",
            Self::Opt => "opt",
            Self::Par => "par",
            Self::Critical => "critical",
            Self::Break => "break",
            Self::Rect => "rect",
        }
    }
}

impl MermaidStream {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 观察整份正文。`terminal` 表示正文已经真实闭合（或消息 EOF）。
    pub fn observe(&mut self, source: &str, terminal: bool) -> StreamUpdate<'_> {
        if !source.starts_with(self.source_seen.as_str()) {
            *self = Self::new();
        }
        if self.source_seen.as_str() != source {
            self.source_seen.clear();
            self.source_seen.push_str(source);
        }
        if self.mode == DiagramMode::Unknown {
            self.mode = detect_mode(source, terminal);
        }
        if self.mode.streams() && self.paused.is_none() {
            if self.frontmatter_committed {
                self.scan(source, terminal);
            } else {
                match scan_frontmatter(source, terminal) {
                    Frontmatter::None => {
                        self.frontmatter_committed = true;
                        self.scan(source, terminal);
                    }
                    Frontmatter::Closed(end) => {
                        // frontmatter 是图配置而不是可画语句：整段进入可信前缀，
                        // 让 limu 收到完整源码，同时避免 tail 重复出现。
                        self.commit_frontmatter(source, end);
                        self.scan(source, terminal);
                    }
                    // 未闭合时 `detect_mode` 仍返回 Unknown，不会走到这里。
                    Frontmatter::Open => {}
                }
            }
        }
        self.final_issue = if terminal && self.mode.streams() && self.paused.is_none() {
            self.terminal_issue(source)
        } else {
            None
        };
        StreamUpdate {
            mode: self.mode,
            trusted: &self.trusted,
            trusted_end: self.trusted_end,
            #[cfg(test)]
            statements: self.statements,
            drawable: self.drawable,
            paused: self.paused.as_deref(),
            open_scope: self.scopes.last().map(|scope| OpenScopeView {
                label: &scope.label,
                statements: scope.statements,
            }),
            final_issue: self.final_issue.as_deref(),
        }
    }

    fn terminal_issue(&self, source: &str) -> Option<String> {
        if let Some(reason) = &self.incomplete {
            return Some(reason.clone());
        }
        if let Some(scope) = self.scopes.last() {
            return Some(match &scope.kind {
                ScopeKind::Subgraph => format!("unclosed subgraph {:?}", scope.label),
                ScopeKind::Sequence(block) => {
                    format!("unclosed {} block", block.label())
                }
                ScopeKind::Box => "unclosed box group".to_string(),
            });
        }
        if self.scanned < source.len() && !source[self.scanned..].trim().is_empty() {
            return Some("incomplete trailing statement".to_string());
        }
        None
    }

    fn scan(&mut self, source: &str, terminal: bool) {
        loop {
            let mut start = self.scanned;
            while let Some(character) = source[start..].chars().next() {
                if !character.is_whitespace() {
                    break;
                }
                start += character.len_utf8();
            }
            if start >= source.len() {
                self.scanned = source.len();
                self.incomplete = None;
                break;
            }
            match if self.mode == DiagramMode::Sequence {
                scan_sequence_statement(source, start, terminal)
            } else {
                scan_flow_statement(source, start, terminal)
            } {
                StatementScan::None => {
                    self.incomplete = None;
                    break;
                }
                StatementScan::Incomplete(reason) => {
                    self.incomplete = Some(reason);
                    break;
                }
                StatementScan::Statement {
                    start,
                    text_end,
                    consumed_end,
                } => {
                    self.incomplete = None;
                    let statement = source[start..text_end].trim();
                    if statement.is_empty() {
                        self.scanned = consumed_end;
                        continue;
                    }
                    if !self.accept(source, start, statement, consumed_end) {
                        break;
                    }
                    self.scanned = consumed_end;
                }
            }
        }
    }

    fn accept(&mut self, source: &str, start: usize, statement: &str, consumed_end: usize) -> bool {
        if self.mode == DiagramMode::Sequence {
            self.accept_sequence(source, start, statement, consumed_end)
        } else {
            self.accept_flow(source, start, statement, consumed_end)
        }
    }

    fn accept_flow(
        &mut self,
        source: &str,
        start: usize,
        statement: &str,
        consumed_end: usize,
    ) -> bool {
        match classify_flow(statement) {
            FlowClass::Ignorable => true,
            FlowClass::Unknown => {
                self.pause(statement);
                false
            }
            FlowClass::Header => {
                if self.header_seen || !self.scopes.is_empty() {
                    self.pause(statement);
                    return false;
                }
                self.header_seen = true;
                self.commit(statement, consumed_end, false);
                true
            }
            FlowClass::Subgraph(label) => {
                self.scopes.push(Scope {
                    kind: ScopeKind::Subgraph,
                    label,
                    raw_start: start,
                    statements: 0,
                    drawable: false,
                });
                true
            }
            FlowClass::End => {
                if self.scopes.is_empty() {
                    self.pause(statement);
                    return false;
                }
                self.close_scope(source, consumed_end);
                true
            }
            FlowClass::Directive => {
                self.commit_or_count(statement, consumed_end, false);
                true
            }
            FlowClass::Drawable => {
                self.commit_or_count(statement, consumed_end, true);
                true
            }
        }
    }

    fn accept_sequence(
        &mut self,
        source: &str,
        start: usize,
        statement: &str,
        consumed_end: usize,
    ) -> bool {
        let in_box = matches!(
            self.scopes.last().map(|scope| &scope.kind),
            Some(ScopeKind::Box)
        );
        match classify_sequence(statement, self.messages_started) {
            SequenceClass::Ignorable => true,
            SequenceClass::Unknown => {
                self.pause(statement);
                false
            }
            SequenceClass::Header => {
                if self.header_seen || !self.scopes.is_empty() {
                    self.pause(statement);
                    return false;
                }
                self.header_seen = true;
                self.commit(statement, consumed_end, false);
                true
            }
            SequenceClass::ScopeOpen(block, label) => {
                if in_box {
                    self.pause(statement);
                    return false;
                }
                self.scopes.push(Scope {
                    kind: ScopeKind::Sequence(block),
                    label,
                    raw_start: start,
                    statements: 0,
                    drawable: false,
                });
                true
            }
            SequenceClass::Box => {
                if in_box {
                    self.pause(statement);
                    return false;
                }
                self.scopes.push(Scope {
                    kind: ScopeKind::Box,
                    label: "box".to_string(),
                    raw_start: start,
                    statements: 0,
                    drawable: false,
                });
                true
            }
            SequenceClass::Continuation(keyword) => {
                if in_box {
                    self.pause(statement);
                    return false;
                }
                let Some(scope) = self.scopes.last() else {
                    self.pause(statement);
                    return false;
                };
                let matches = match &scope.kind {
                    ScopeKind::Sequence(block) => block.continuation() == Some(keyword),
                    ScopeKind::Subgraph | ScopeKind::Box => false,
                };
                if !matches {
                    self.pause(statement);
                    return false;
                }
                true
            }
            SequenceClass::End => {
                if self.scopes.is_empty() {
                    self.pause(statement);
                    return false;
                }
                self.close_scope(source, consumed_end);
                true
            }
            SequenceClass::Directive => {
                let drawable = is_sequence_message_directive(statement);
                if in_box && !drawable {
                    self.pause(statement);
                    return false;
                }
                self.commit_or_count(statement, consumed_end, drawable);
                true
            }
            SequenceClass::Message => {
                if in_box {
                    self.pause(statement);
                    return false;
                }
                self.messages_started = true;
                self.commit_or_count(statement, consumed_end, true);
                true
            }
        }
    }

    fn pause(&mut self, statement: &str) {
        self.paused = Some(format!(
            "unrecognized statement: {}",
            statement.chars().take(80).collect::<String>()
        ));
    }

    fn commit_or_count(&mut self, statement: &str, consumed_end: usize, drawable: bool) {
        if self.scopes.is_empty() {
            self.commit(statement, consumed_end, drawable);
        } else {
            self.count_statement(drawable);
        }
    }

    fn count_statement(&mut self, drawable: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.statements += 1;
            scope.drawable |= drawable;
            return;
        }
        self.statements += 1;
        self.drawable |= drawable;
    }

    fn commit_frontmatter(&mut self, source: &str, end: usize) {
        if self.trusted.is_empty() {
            self.trusted.push_str(&source[..end]);
            if !self.trusted.ends_with('\n') {
                self.trusted.push('\n');
            }
        }
        self.trusted_end = end;
        self.scanned = end;
        self.frontmatter_committed = true;
    }

    fn commit(&mut self, statement: &str, consumed_end: usize, drawable: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.statements += 1;
            scope.drawable |= drawable;
            return;
        }
        if !self.trusted.is_empty() && !self.trusted.ends_with('\n') {
            self.trusted.push('\n');
        }
        self.trusted.push_str(statement);
        self.trusted.push('\n');
        self.trusted_end = consumed_end;
        self.statements += 1;
        self.drawable |= drawable;
    }

    fn close_scope(&mut self, source: &str, consumed_end: usize) {
        let scope = self
            .scopes
            .pop()
            .expect("close_scope only runs after an opener was recorded");
        if let Some(parent) = self.scopes.last_mut() {
            parent.statements += scope.statements.saturating_add(1);
            parent.drawable |= scope.drawable;
            return;
        }
        if !self.trusted.is_empty() && !self.trusted.ends_with('\n') {
            self.trusted.push('\n');
        }
        self.trusted
            .push_str(&source[scope.raw_start..consumed_end]);
        if !self.trusted.ends_with('\n') {
            self.trusted.push('\n');
        }
        self.trusted_end = consumed_end;
        self.statements += scope.statements.saturating_add(1);
        self.drawable |= scope.drawable;
    }
}

enum StatementScan {
    None,
    Incomplete(String),
    Statement {
        start: usize,
        text_end: usize,
        consumed_end: usize,
    },
}

mod flow;
mod sequence;

use flow::{FlowClass, classify_flow, scan_flow_statement};
use sequence::{
    SequenceClass, classify_sequence, is_sequence_message_directive, scan_sequence_statement,
};

#[cfg(test)]
#[path = "../stream_test.rs"]
mod tests;
