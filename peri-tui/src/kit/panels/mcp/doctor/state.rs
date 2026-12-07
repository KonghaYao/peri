//! Doctor 页签状态：诊断树、过滤、选中与深度检查反馈。

use peri_middlewares::mcp::{DiagnosticNode, DiagnosticReport, DiagnosticStatus};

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
    /// 扁平可见行：node id 路径，用于跳回实例。
    pub visible: Vec<VisibleRow>,
}

#[derive(Debug, Clone)]
pub(crate) struct VisibleRow {
    pub id: String,
    pub instance: Option<String>,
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
        self.report = Some(report);
        self.rebuild_visible();
        self.selected = self.selected.min(self.visible.len().saturating_sub(1));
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
                    .filter(|node| node.blocking || matches!(node.status, DiagnosticStatus::Fail | DiagnosticStatus::Warn))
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
            self.push_node(root, 0);
        }
    }

    fn push_node(&mut self, node: &DiagnosticNode, depth: usize) {
        let is_problem = node.blocking
            || matches!(
                node.status,
                DiagnosticStatus::Fail | DiagnosticStatus::Warn
            );
        if self.filter == DoctorFilter::Problems && !is_problem && depth == 0 {
            // 根节点无问题时整棵跳过；子节点仍可因父展开而出现——过滤只看实例根。
            return;
        }
        let expanded = self.expanded.iter().any(|id| id == &node.id);
        self.visible.push(VisibleRow {
            id: node.id.clone(),
            instance: node.instance.clone(),
            depth,
            message: node.message.clone(),
            status: node.status,
            blocking: node.blocking,
            has_children: !node.children.is_empty(),
        });
        if expanded {
            for child in &node.children {
                self.push_node(child, depth + 1);
            }
        }
    }
}
