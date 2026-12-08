//! MCP 面板页签切换（复用 Plugin 页签组织，不复用 Plugin 生命周期）。

use crate::kit::atoms::McpViewTab;

#[must_use]
pub(super) fn cycle_forward(tab: McpViewTab) -> McpViewTab {
    match tab {
        McpViewTab::Installed => McpViewTab::Market,
        McpViewTab::Market => McpViewTab::Doctor,
        McpViewTab::Doctor => McpViewTab::Installed,
    }
}

#[must_use]
pub(super) fn cycle_backward(tab: McpViewTab) -> McpViewTab {
    match tab {
        McpViewTab::Installed => McpViewTab::Doctor,
        McpViewTab::Doctor => McpViewTab::Market,
        McpViewTab::Market => McpViewTab::Installed,
    }
}

/// 页签栏相对内容区的行号（面板边框下一行）。
pub(super) const TAB_BAR_ROW: u16 = 0;

/// 三个页签的标签与命中宽度（含两侧空格）。
pub(super) fn tab_labels() -> [(McpViewTab, String); 3] {
    [
        (
            McpViewTab::Installed,
            crate::i18n::tr("panel-mcp-tab-installed"),
        ),
        (McpViewTab::Market, crate::i18n::tr("panel-mcp-tab-market")),
        (McpViewTab::Doctor, crate::i18n::tr("panel-mcp-tab-doctor")),
    ]
}

/// 鼠标点中页签栏时返回对应页签。
#[must_use]
pub(super) fn hit_tab(col_in_content: u16) -> Option<McpViewTab> {
    use unicode_width::UnicodeWidthStr;

    let mut cursor = 0u16;
    for (tab, label) in tab_labels() {
        // 标签含 CJK 双宽字符，必须按终端显示列而不是 chars 计数。
        let width = u16::try_from(format!("  {label}  ").width()).unwrap_or(u16::MAX);
        if col_in_content >= cursor && col_in_content < cursor.saturating_add(width) {
            return Some(tab);
        }
        cursor = cursor.saturating_add(width);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tab_is_installed() {
        assert_eq!(McpViewTab::default(), McpViewTab::Installed);
    }

    #[test]
    fn cycle_visits_all_tabs() {
        let mut tab = McpViewTab::Installed;
        tab = cycle_forward(tab);
        assert_eq!(tab, McpViewTab::Market);
        tab = cycle_forward(tab);
        assert_eq!(tab, McpViewTab::Doctor);
        tab = cycle_forward(tab);
        assert_eq!(tab, McpViewTab::Installed);
        tab = cycle_backward(tab);
        assert_eq!(tab, McpViewTab::Doctor);
    }

    #[test]
    fn hit_tab_hits_first_label() {
        assert_eq!(hit_tab(1), Some(McpViewTab::Installed));
    }

    #[test]
    fn hit_tab_boundaries_follow_display_width() {
        use unicode_width::UnicodeWidthStr;

        let (first, first_label) = tab_labels()[0].clone();
        let width = format!("  {first_label}  ").width() as u16;
        assert_eq!(hit_tab(width - 1), Some(first));
        assert_eq!(hit_tab(width), Some(McpViewTab::Market));
    }
}
