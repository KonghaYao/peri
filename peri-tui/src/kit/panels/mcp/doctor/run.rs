//! Doctor 诊断执行：静态重新检查 + 基于会话投影的观察型深度检查。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use peri_middlewares::mcp::{
    diagnose_static, DiagnosticMode, DiagnosticNode, DiagnosticReport, DiagnosticStatus,
    ProcessEnv,
};
use ratatui_kit::prelude::State;

use super::state::DoctorState;
use crate::i18n;
use crate::kit::atoms::MCP_SERVERS;

pub(crate) fn dispatch_recheck(doctor: State<DoctorState>) {
    {
        let mut state = doctor.write();
        if state.loading {
            return;
        }
        state.loading = true;
        state.feedback = None;
    }
    tokio::task::spawn_blocking(move || {
        let report = run_static();
        apply_doctor_result(doctor, move |state| match report {
            Ok(report) => {
                state.feedback = Some(i18n::tr("panel-mcp-doctor-rechecked"));
                state.set_report(report);
            }
            Err(message) => {
                state.loading = false;
                state.feedback = Some(message);
            }
        });
    });
}

pub(crate) fn dispatch_deep(doctor: State<DoctorState>) {
    let instance = {
        let mut state = doctor.write();
        if state.loading {
            return;
        }
        let Some(instance) = state.selected_instance() else {
            state.feedback = Some(i18n::tr("panel-mcp-doctor-select-instance"));
            return;
        };
        state.loading = true;
        instance
    };
    let instance_for_task = instance.clone();
    tokio::task::spawn_blocking(move || {
        let report = run_static().map(|mut report| {
            attach_observational_deep(&mut report, &instance_for_task);
            report
        });
        apply_doctor_result(doctor, move |state| match report {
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
        });
    });
}

/// 后台结果写回必须等渲染释放读守卫。
///
/// `State::try_write` 在组件渲染持有读锁或组件已卸载时都会失败；单次尝试
/// 会把「暂时借出」误判成「没有观察者」，`loading` 永远停在检查中。
/// 重试窗口覆盖一次长树渲染，卸载时只是多等一会儿，不会 panic。
fn apply_doctor_result(doctor: State<DoctorState>, apply: impl FnOnce(&mut DoctorState)) {
    const RETRIES: usize = 500;
    for _ in 0..RETRIES {
        if let Some(mut state) = doctor.try_write() {
            apply(&mut state);
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    tracing::warn!("mcp doctor: result dropped; state unavailable for 1s");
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
