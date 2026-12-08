//! Doctor 页签状态：诊断树、过滤、选中与深度检查反馈。

use peri_middlewares::mcp::{DiagnosticNode, DiagnosticReport, DiagnosticScope, DiagnosticStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum DoctorFilter {
    #[default]
    All,
    Problems,
}

pub(crate) struct DoctorState {
    pub report: Option<DiagnosticReport>,
    pub filter: DoctorFilter,
    pub selected: usize,
    pub expanded: Vec<String>,
    pub feedback: Option<String>,
    pub loading: bool,
    /// 是否已自动跑过一次静态检查（进入 Doctor 页签触发）。
    pub checked_once: bool,
    /// 扁平可见行：完整节点路径（父/子 id），用于稳定选中与展开。
    pub visible: Vec<VisibleRow>,
}

#[derive(Debug, Clone)]
pub(crate) struct VisibleRow {
    /// 从根到当前节点的完整路径；子节点 id 会在不同实例间重复，不能单独作 key。
    pub id: String,
    pub instance: Option<String>,
    pub scope: Option<DiagnosticScope>,
    pub transport: Option<String>,
    pub depth: usize,
    pub message: String,
    pub status: DiagnosticStatus,
    pub blocking: bool,
    pub has_children: bool,
}

impl Default for DoctorState {
    fn default() -> Self {
        Self {
            report: None,
            filter: DoctorFilter::All,
            selected: 0,
            expanded: Vec::new(),
            feedback: None,
            loading: false,
            checked_once: false,
            visible: Vec::new(),
        }
    }
}

impl DoctorState {
    pub fn set_report(&mut self, report: DiagnosticReport) {
        // 重检后行号会重排：按节点路径保住用户当前选中的那一项。
        let keep = self.visible.get(self.selected).map(|row| row.id.clone());
        self.report = Some(report);
        self.rebuild_visible();
        self.selected = keep
            .and_then(|id| self.visible.iter().position(|row| row.id == id))
            .unwrap_or(0)
            .min(self.visible.len().saturating_sub(1));
        self.loading = false;
    }

    pub fn toggle_filter(&mut self) {
        self.filter = match self.filter {
            DoctorFilter::All => DoctorFilter::Problems,
            DoctorFilter::Problems => DoctorFilter::All,
        };
        self.rebuild_visible();
        self.selected = 0;
    }

    pub fn toggle_expand(&mut self) {
        let Some(row) = self.visible.get(self.selected) else {
            return;
        };
        if !row.has_children {
            return;
        }
        if let Some(pos) = self.expanded.iter().position(|id| id == &row.id) {
            self.expanded.remove(pos);
        } else {
            self.expanded.push(row.id.clone());
        }
        let keep = row.id.clone();
        self.rebuild_visible();
        if let Some(idx) = self.visible.iter().position(|row| row.id == keep) {
            self.selected = idx;
        }
    }

    pub fn selected_instance(&self) -> Option<String> {
        self.visible
            .get(self.selected)
            .and_then(|row| row.instance.clone())
    }

    pub fn problem_count(&self) -> usize {
        self.report
            .as_ref()
            .map(|report| {
                report
                    .roots
                    .iter()
                    .filter(|node| {
                        node.blocking
                            || matches!(
                                node.status,
                                DiagnosticStatus::Fail | DiagnosticStatus::Warn
                            )
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    fn rebuild_visible(&mut self) {
        self.visible.clear();
        let roots = self
            .report
            .as_ref()
            .map(|report| report.roots.clone())
            .unwrap_or_default();
        for root in &roots {
            self.push_node(root, 0, "");
        }
    }

    fn push_node(&mut self, node: &DiagnosticNode, depth: usize, parent: &str) {
        let path = if parent.is_empty() {
            node.id.clone()
        } else {
            format!("{parent}/{}", node.id)
        };
        let is_problem =
            node.blocking || matches!(node.status, DiagnosticStatus::Fail | DiagnosticStatus::Warn);
        if self.filter == DoctorFilter::Problems && !is_problem && depth == 0 {
            // 根节点无问题时整棵跳过；子节点仍可因父展开而出现——过滤只看实例根。
            return;
        }
        let expanded = self.expanded.iter().any(|id| id == &path);
        self.visible.push(VisibleRow {
            id: path.clone(),
            instance: node.instance.clone(),
            scope: node.scope,
            transport: node.transport.clone(),
            depth,
            message: node.message.clone(),
            status: node.status,
            blocking: node.blocking,
            has_children: !node.children.is_empty(),
        });
        if expanded {
            for child in &node.children {
                self.push_node(child, depth + 1, &path);
            }
        }
    }

    /// 树形箭头只表达「是否展开」，不能借用选中态——否则收起的行也显示 ▾。
    pub fn is_expanded(&self, row: &VisibleRow) -> bool {
        row.has_children && self.expanded.iter().any(|id| id == &row.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peri_middlewares::mcp::{DiagnosticMode, DiagnosticNode};

    fn leaf(id: &str) -> DiagnosticNode {
        DiagnosticNode::leaf(
            id,
            Some("instance"),
            None,
            DiagnosticStatus::Pass,
            false,
            id,
            None,
            "now",
            DiagnosticMode::Static,
        )
    }

    fn group(id: &str, instance: &str, children: Vec<DiagnosticNode>) -> DiagnosticNode {
        DiagnosticNode::group(
            id,
            Some(instance),
            None,
            id,
            "now",
            DiagnosticMode::Static,
            children,
        )
    }

    fn report(roots: Vec<DiagnosticNode>) -> DiagnosticReport {
        DiagnosticReport {
            mode: DiagnosticMode::Static,
            observed_at: "now".into(),
            roots,
        }
    }

    fn two_instances() -> DiagnosticReport {
        report(vec![
            group("server:a", "a", vec![leaf("probe")]),
            group("server:b", "b", vec![leaf("probe")]),
        ])
    }

    #[test]
    fn repeated_child_ids_expand_independently_per_instance() {
        let mut state = DoctorState::default();
        state.set_report(two_instances());

        state.selected = 0;
        state.toggle_expand();
        assert_eq!(state.visible.len(), 3);
        assert_eq!(state.visible[1].id, "server:a/probe");
        assert!(state.is_expanded(&state.visible[0]));
        assert!(!state.is_expanded(&state.visible[1]));

        state.selected = 2;
        state.toggle_expand();
        assert_eq!(state.visible.len(), 4);
        assert_eq!(state.visible[3].id, "server:b/probe");

        // 收起 a 不能连带收起 b 下同名 id 的子节点。
        state.selected = 0;
        state.toggle_expand();
        assert_eq!(
            state
                .visible
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            vec!["server:a", "server:b", "server:b/probe"]
        );
        assert!(!state.is_expanded(&state.visible[0]));
        assert!(state.is_expanded(&state.visible[1]));
    }

    #[test]
    fn set_report_keeps_selected_path_when_rows_reorder() {
        let mut state = DoctorState::default();
        state.set_report(two_instances());
        state.selected = 1;
        assert_eq!(state.visible[state.selected].id, "server:b");

        let mut reordered = two_instances();
        reordered.roots.reverse();
        state.set_report(reordered);
        assert_eq!(state.selected, 0);
        assert_eq!(state.visible[state.selected].id, "server:b");
    }
}
