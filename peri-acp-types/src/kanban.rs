//! `kanban/snapshot` 只读载荷（设计 §6 TUI 面板）。
//!
//! 只承载看板快照的线协议形状；状态与优先级保留领域字符串，不在类型层复制
//! 状态机。写入与派生字段（`blocked_by`、`stale_dispatch`）由 ACP Host 在
//! 读取 `peri-middlewares::kanban` 后统一投影。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KanbanSnapshot {
    /// 看板内容哈希；空看板为 0。
    pub revision: u64,
    #[serde(default)]
    pub goals: Vec<KanbanGoal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KanbanGoal {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: String,
    pub updated: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub tasks: Vec<KanbanTask>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KanbanTask {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub attempts: u32,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub stale_dispatch: bool,
    #[serde(default)]
    pub items: Vec<KanbanItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KanbanItem {
    pub id: String,
    pub text: String,
    pub status: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kanban_snapshot_uses_camel_case_wire_fields() {
        let snapshot = KanbanSnapshot {
            revision: 7,
            goals: vec![KanbanGoal {
                id: "goal-1".into(),
                title: "goal".into(),
                status: "active".into(),
                priority: "P1".into(),
                updated: "2026-12-10T02:30:00Z".into(),
                description: None,
                tasks: vec![KanbanTask {
                    id: "task-1".into(),
                    title: "task".into(),
                    status: "running".into(),
                    priority: "P2".into(),
                    assignee: Some("coder".into()),
                    depends_on: vec!["task-0".into()],
                    attempts: 2,
                    blocked_by: vec!["task-0".into()],
                    stale_dispatch: true,
                    items: vec![KanbanItem {
                        id: "item-1".into(),
                        text: "check".into(),
                        status: "done".into(),
                    }],
                }],
            }],
        };
        let value = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(value["goals"][0]["tasks"][0]["dependsOn"][0], "task-0");
        assert_eq!(value["goals"][0]["tasks"][0]["blockedBy"][0], "task-0");
        assert_eq!(value["goals"][0]["tasks"][0]["staleDispatch"], true);
        let decoded: KanbanSnapshot = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, snapshot);
    }

    #[test]
    fn kanban_snapshot_defaults_optional_collections() {
        let decoded: KanbanSnapshot = serde_json::from_value(serde_json::json!({
            "revision": 0,
            "goals": [{
                "id": "goal-1",
                "title": "goal",
                "status": "active",
                "priority": "P2",
                "updated": "2026-12-10T02:30:00Z",
                "tasks": [{
                    "id": "task-1",
                    "title": "task",
                    "status": "pending",
                    "priority": "P2",
                    "attempts": 0
                }]
            }]
        }))
        .unwrap();
        assert!(decoded.goals[0].tasks[0].depends_on.is_empty());
        assert!(decoded.goals[0].tasks[0].items.is_empty());
        assert!(!decoded.goals[0].tasks[0].stale_dispatch);
    }
}
