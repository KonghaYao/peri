//! Doctor 诊断执行：静态重新检查 + 基于会话投影的观察型深度检查。

use std::collections::BTreeMap;
use std::path::PathBuf;

use peri_middlewares::mcp::{
    diagnose_static, DiagnosticMode, DiagnosticNode, DiagnosticReport, DiagnosticStatus,
    ProcessEnv,
};
use ratatui_kit::prelude::State;

use super::state::DoctorState;
use crate::i18n;
use crate::kit::atoms::MCP_SERVERS;

pub(crate) fn dispatch_recheck(doctor: State<DoctorState>) {
    doctor.write().loading = true;
    doctor.write().feedback = None;
    tokio::task::spawn_blocking(move || {
        let report = run_static();
        let Some(mut state) = doctor.try_write() else {
            return;
        };
        match report {
            Ok(report) => {
                state.feedback = Some(i18n::tr("panel-mcp-doctor-rechecked"));
                state.set_report(report);
            }
            Err(message) => {
                state.loading = false;
                state.feedback = Some(message);
            }
        }
    });
}

pub(crate) fn dispatch_deep(doctor: State<DoctorState>) {
    let instance = doctor.read().selected_instance();
    let Some(instance) = instance else {
        doctor.write().feedback = Some(i18n::tr("panel-mcp-doctor-select-instance"));
        return;
    };
    doctor.write().loading = true;
    let instance_for_task = instance.clone();
    tokio::task::spawn_blocking(move || {
        let report = run_static().and_then(|mut report| {
            attach_observational_deep(&mut report, &instance_for_task);
            Ok(report)
        });
        let Some(mut state) = doctor.try_write() else {
            return;
        };
        match report {
            Ok(report) => {
                state.feedback = Some(i18n::tr_args(
                    "panel-mcp-doctor-deep-done",
                    &[("name".into(), instance.into())],
                ));
                state.set_report(report);
            }
            Err(message) => {
                state.loading = false;
                state.feedback = Some(message);
            }
        }
    });
}

fn run_static() -> Result<DiagnosticReport, String> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    // 测试与非交互路径不得触碰用户 ~/.peri：优先 CONFIG 重定向后的全局路径父目录。
    let claude_home = peri_acp::provider::config_path()
        .parent()
        .map(PathBuf::from)
        .unwrap_or(home);
    let merged = peri_middlewares::mcp::load_merged_config(&cwd, &claude_home)
        .map_err(|error| error.to_string())?;
    let servers: BTreeMap<_, _> = merged.mcp_servers.into_iter().collect();
    Ok(diagnose_static(&servers, &ProcessEnv))
}

fn attach_observational_deep(report: &mut DiagnosticReport, instance: &str) {
    let status = MCP_SERVERS
        .state()
        .read()
        .iter()
        .find(|server| server.name == instance)
        .map(|server| server.status.clone());
    let observed_at = chrono::Utc::now().to_rfc3339();
    let (diag_status, message) = match status.as_deref() {
        Some("connected") => (
            DiagnosticStatus::Pass,
            format!("observational deep: {instance} is connected"),
        ),
        Some("skipped") => (
            DiagnosticStatus::Skip,
            format!("observational deep: {instance} is skipped"),
        ),
        Some("failed") => (
            DiagnosticStatus::Fail,
            format!("observational deep: {instance} failed"),
        ),
        Some("disabled") => (
            DiagnosticStatus::Skip,
            format!("observational deep: {instance} is disabled"),
        ),
        Some(other) => (
            DiagnosticStatus::Unknown,
            format!("observational deep: {instance} status={other}"),
        ),
        None => (
            DiagnosticStatus::Unknown,
            format!("observational deep: {instance} not in session projection"),
        ),
    };
    let deep_node = DiagnosticNode::leaf(
        format!("deep.{instance}"),
        Some(instance),
        None,
        diag_status,
        matches!(diag_status, DiagnosticStatus::Fail),
        message,
        Some("Pool deep probe requires host-side ACP; this is projection-only.".into()),
        observed_at,
        DiagnosticMode::Deep,
    );
    if let Some(root) = report
        .roots
        .iter_mut()
        .find(|node| node.instance.as_deref() == Some(instance))
    {
        root.children.push(deep_node);
    } else {
        report.roots.push(deep_node);
    }
    report.mode = DiagnosticMode::Deep;
}

#[allow(dead_code)]
fn empty_servers() -> BTreeMap<String, peri_acp_types::plugin::McpServerConfig> {
    BTreeMap::new()
}
