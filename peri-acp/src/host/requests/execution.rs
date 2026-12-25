//! Same-thread execution target selection. Only the global host document can
//! declare endpoints. Nothing in the workspace or in tool arguments can add one.
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

use anyhow::{anyhow, ensure, Context, Result};
use peri_acp_types::{
    ports::PeripheralTasks,
    session::{MessageKind, MessageSource, QueuedMessage},
    session_resources::{SessionMetaPatch, SessionResourceErrorKind, SessionResources},
    system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    },
    workspace_execution::{ExecutionReceipt, ExecutionTarget, WorkspaceRuntime, WorkspaceSlot},
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::host::{workspace::SessionEnvironment, AcpServerConfig, SessionState, SharedSessions};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Targets {
    default_target: Option<String>,
    targets: BTreeMap<String, ExecutionTarget>,
}

impl Targets {
    fn parse(raw: Option<&str>, root: &str) -> Result<Option<Self>> {
        let Some(raw) = raw else { return Ok(None) };
        let doc: Value = serde_json::from_str(raw)?;
        let Some(value) = doc.get("execution") else {
            return Ok(None);
        };
        let mut cfg: Self =
            serde_json::from_value(value.clone()).context("invalid execution configuration")?;
        cfg.targets
            .entry("local".into())
            .or_insert_with(|| ExecutionTarget {
                kind: "local".into(),
                start_dir: ".".into(),
                ..Default::default()
            });
        for (id, t) in &mut cfg.targets {
            ensure!(
                !id.is_empty()
                    && id.len() <= 64
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
                "invalid workspace target id"
            );
            if id == "local" {
                ensure!(
                    t.kind == "local"
                        && t.host.is_none()
                        && t.root.is_empty()
                        && t.start_dir == "."
                        && t.base_url.is_none()
                        && t.protocol.is_none()
                        && t.credential_ref.is_none(),
                    "local is reserved for the original workspace"
                );
                t.root = root.into();
            } else {
                if t.kind.is_empty() {
                    t.kind = "ssh".into();
                }
                let valid = match t.kind.as_str() {
                    "ssh" => {
                        t.host.as_deref().is_some_and(|h| {
                            !h.is_empty()
                                && !h.starts_with('-')
                                && h.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                        }) && t.base_url.is_none()
                            && t.credential_ref.is_none()
                            && t.protocol.is_none()
                    }
                    "http" => {
                        t.host.is_none()
                            && t.base_url.is_some()
                            && t.protocol.as_deref() == Some("opensandbox-execd")
                    }
                    _ => false,
                };
                ensure!(
                    valid
                        && t.root.starts_with('/')
                        && !t.root.split('/').any(|s| s == "..")
                        && !t.root.contains("//")
                        && !t.start_dir.contains("//")
                        && !t.start_dir.is_empty()
                        && !t.start_dir.starts_with('/')
                        && !t.start_dir.split('/').any(|s| s == "..")
                        && !t
                            .root
                            .chars()
                            .chain(t.start_dir.chars())
                            .any(char::is_control),
                    "invalid workspace target {id}"
                );
            }
        }
        ensure!(
            cfg.targets
                .contains_key(cfg.default_target.as_deref().unwrap_or("local")),
            "unknown default workspace target"
        );
        Ok(Some(cfg))
    }

    async fn prepare(
        &self,
        id: &str,
        epoch: u64,
        local_cwd: &str,
        resources: &peri_mcp_workspace::WorkspaceResourcesInput,
        cancel: CancellationToken,
    ) -> Result<WorkspaceRuntime> {
        let target = self
            .targets
            .get(id)
            .context("workspace target no longer registered")?;
        let mut view = WorkspaceRuntime {
            epoch,
            target_id: id.into(),
            cwd: local_cwd.into(),
            root: target.root.clone(),
            ..Default::default()
        };
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(target)?);
        if id != "local" {
            let peer = peri_middlewares::workspace_transport::prepare(target, cancel).await?;
            view.root = peer.root;
            view.cwd = peer.cwd;
            digest.update(peer.identity.as_bytes());
            view.transport = Some(peer.transport);
            view.runtime_env = Some(probe_environment(&view).await?);
            view.instructions = Some(Arc::new(
                peri_mcp_workspace::remote_instructions_with_policy(&view, resources).await?,
            ));
        } else if epoch > 0 {
            view.instructions = Some(Arc::new(
                peri_mcp_workspace::local_instructions(local_cwd, resources).await?,
            ));
        }
        use std::fmt::Write;
        for byte in digest.finalize() {
            write!(view.identity, "{byte:02x}")?;
        }
        Ok(view)
    }
}

async fn probe_environment(
    view: &WorkspaceRuntime,
) -> Result<peri_acp_types::frozen::FrozenRuntimeEnv> {
    let probe = view
        .collect(
            peri_acp_types::workspace_execution::BashRequest {
                script: r#"printf '%s\n' "$OSTYPE"
p=$PWD
while :; do
    if [[ -e "$p/.git" ]]; then printf yes; break; fi
    if [[ "$p" == / ]]; then printf no; break; fi
    p=${p%/*}; p=${p:-/}
done"#
                    .into(),
                cwd: None,
                timeout: Some(Duration::from_secs(5)),
            },
            CancellationToken::new(),
            512,
        )
        .await?;
    let raw = std::str::from_utf8(&probe.stdout)?;
    let (os, git) = raw.split_once('\n').context("missing remote platform")?;
    ensure!(
        probe.exit_code == 0
            && !os.is_empty()
            && os
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && matches!(git, "yes" | "no"),
        "invalid remote platform"
    );
    Ok(peri_acp_types::frozen::FrozenRuntimeEnv {
        platform: os.split('-').next().unwrap_or(os).to_owned(),
        os_version: os.into(),
        is_git_repo: git == "yes",
    })
}

fn receipt(view: &WorkspaceRuntime, switch_id: Uuid) -> ExecutionReceipt {
    ExecutionReceipt {
        epoch: view.epoch,
        revision: view.identity.clone(),
        target_id: view.target_id.clone(),
        root: view.root.clone(),
        cwd: view.cwd.clone(),
        switch_id,
    }
}

pub(crate) struct Execution {
    pub(crate) slot: WorkspaceSlot,
    config: Targets,
    input: peri_mcp_workspace::WorkspaceResourcesInput,
    local_cwd: String,
}

impl Execution {
    pub(crate) async fn open(
        host: &AcpServerConfig,
        id: &str,
        cwd: &str,
        root: Option<&Path>,
        restoring: bool,
        enabled: bool,
        input: &peri_mcp_workspace::WorkspaceResourcesInput,
    ) -> Result<Option<Self>> {
        let global = host.config_source.raw_global();
        let root = root.and_then(Path::to_str).unwrap_or(cwd);
        let config = Targets::parse(global, root)?;
        let storage = &host.session_resources;
        let thread = id.to_owned();
        let saved = if restoring && storage.execution_writer().is_some() {
            match storage.load_session_meta(&thread).await {
                Ok(meta) => ExecutionReceipt::read(meta.config.as_deref())?,
                // The host also assembles local environments before a durable
                // thread exists. A frozen prompt alone is not a stored binding.
                Err(error)
                    if config.is_none()
                        && matches!(error.kind(), SessionResourceErrorKind::NotFound) =>
                {
                    return Ok(None)
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            None
        };
        let Some(config) = config else {
            ensure!(
                saved.as_ref().is_none_or(|s| s.target_id == "local"),
                "saved workspace is unavailable; restore its host registration"
            );
            return Ok(None);
        };
        ensure!(
            enabled && storage.execution_writer().is_some(),
            "switchable workspaces require writable local sessions, builtin Workspace and no Board, Vault or WorkspaceRemote binding"
        );
        let initial = if restoring {
            "local"
        } else {
            config.default_target.as_deref().unwrap_or("local")
        };
        let target = saved.as_ref().map_or(initial, |r| r.target_id.as_str());
        let epoch = saved.as_ref().map_or(0, |r| r.epoch);
        let runtime = peri_time::timeout(
            Duration::from_secs(40),
            config.prepare(target, epoch, cwd, input, CancellationToken::new()),
        )
        .await
        .context("workspace preparation timed out")??;
        if let Some(saved) = saved {
            ensure!(
                saved == receipt(&runtime, saved.switch_id),
                "saved workspace destination changed"
            );
        } else if target != "local" {
            // Only a new unpublished draft reaches this branch. Preserve the chosen
            // default across future changes to the global target registry.
            storage
                .update_session_meta(
                    &thread,
                    &SessionMetaPatch {
                        config: Some(Some(
                            json!({"workspaceExecution":receipt(&runtime,Uuid::new_v4())})
                                .to_string(),
                        )),
                        ..Default::default()
                    },
                )
                .await?;
        }
        let slot = WorkspaceSlot::new(runtime, config.targets.keys().cloned().collect());
        Ok(Some(Self {
            config,
            slot,
            input: input.clone(),
            local_cwd: cwd.to_owned(),
        }))
    }

    fn response(&self, view: &WorkspaceRuntime) -> Value {
        let targets = self
            .config
            .targets
            .iter()
            .map(|(id, spec)| {
                let start = if id == "local" {
                    Path::new(&self.local_cwd)
                        .strip_prefix(&spec.root)
                        .ok()
                        .and_then(Path::to_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(".")
                } else {
                    &spec.start_dir
                };
                json!({
                    "targetId": id, "transport": spec.kind, "host": spec.host,
                    "root": spec.root, "startDir": start,
                })
            })
            .collect::<Vec<_>>();
        json!({
            "enabled": true, "workspaceEpoch": view.epoch, "activeTarget": view.target_id,
            "cwd": view.cwd, "targets": targets, "proposal": self.slot.proposal()
        })
    }

    pub(crate) async fn check_current(
        &self,
        resources: &dyn SessionResources,
        id: &peri_acp_types::thread::ThreadId,
    ) -> Result<Option<ExecutionReceipt>> {
        let view = self.slot.try_acquire()?;
        let meta = resources.load_session_meta(id).await?;
        let saved = ExecutionReceipt::read(meta.config.as_deref())?;
        ensure!(
            match &saved {
                Some(last) => last == &receipt(&view, last.switch_id),
                None => view.epoch == 0 && view.target_id == "local",
            },
            "workspace changed in another host; reload this session"
        );
        Ok(saved)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Switch {
    session_id: String,
    target_id: String,
    workspace_epoch: u64,
    switch_id: Uuid,
    request_id: Option<String>,
}

pub(crate) fn targets(state: &SessionState) -> Result<Value> {
    let Some(exec) = state
        .environment
        .as_ref()
        .and_then(|env| env.execution.as_ref())
    else {
        return Ok(
            json!({"enabled":false,"workspaceEpoch":0,"activeTarget":"local","cwd":state.cwd,"targets":[]}),
        );
    };
    let lease = exec.slot.try_acquire()?;
    exec.slot.enable_interactive();
    Ok(exec.response(&lease))
}

fn idle(state: &SessionState, env: &SessionEnvironment) -> bool {
    let tasks = env.task_manager();
    !state.view_only
        && !state.closing
        && state.close_in_flight == 0
        && state.cancel_token.is_none()
        && !state.continuation_armed
        && !state.continuation_in_flight
        && !state.continuation_mq_steering_pending
        && !state.recovery_settlement_pending
        && !env.cfg.session_manager.is_idle_suspended(&state.session_id)
        && tasks.is_execution_idle()
        && !tasks.has_pending_deliveries()
}

fn changed(from: &str, to: &WorkspaceRuntime) -> Result<peri_acp_types::session::MqInput> {
    let body = format!(
        "Workspace switched from {from} to {} (epoch {}). Root: {}. Working directory: {}. \
         Conversation retained. Files and processes did not migrate. \
         Recheck paths, Git and previous command results before using them.",
        to.target_id, to.epoch, to.root, to.cwd
    );
    let reminder = TrustedSystemReminderFactory::for_producer().construct(SystemReminder {
        version: SYSTEM_REMINDER_VERSION,
        category: ReminderCategory::Lifecycle,
        source: ReminderSource("workspace".into()),
        kind: "workspace_changed".into(),
        severity: ReminderSeverity::Info,
        delivery: ReminderDelivery::Required,
        audiences: ReminderAudiences(vec![ReminderAudience::Model, ReminderAudience::Tui]),
        summary: Some(format!("Workspace: {} · {}", to.target_id, to.cwd)),
        body,
        metadata: json!({"workspaceEpoch":to.epoch,"targetId":to.target_id}),
    })?;
    Ok(QueuedMessage::system_reminder_with_delivery_id(
        MessageKind::Info,
        MessageSource::SystemInjected,
        reminder,
        Default::default(),
    )
    .into_mq_input())
}

pub(crate) async fn switch(
    params: Value,
    sessions: &SharedSessions,
    cancel: CancellationToken,
) -> Result<Value> {
    let req: Switch = serde_json::from_value(params)?;
    let id = &req.session_id;
    let (env, thread) = {
        let map = sessions.lock().await;
        let state = map.get(id).context("session not found")?;
        let env = state
            .environment
            .clone()
            .context("missing session environment")?;
        ensure!(idle(state, &env), "workspace_busy");
        (env, state.thread_id.clone())
    };
    let exec = env
        .execution
        .as_ref()
        .context("workspace switching disabled")?;
    ensure!(!cancel.is_cancelled(), "workspace switch cancelled");
    ensure!(
        exec.slot.targets().contains(&req.target_id),
        "unregistered workspace target"
    );
    let resources = env.cfg.session_resources.as_ref();
    let _dispatch = crate::host::dispatch_lock::acquire(resources, &thread)
        .await
        .map_err(anyhow::Error::msg)?
        .context("workspace_busy")?;
    let last = exec.check_current(resources, &thread).await?;
    let old = exec.slot.try_acquire()?;
    if last.as_ref().is_some_and(|r| r.switch_id == req.switch_id) {
        ensure!(
            old.target_id == req.target_id && req.workspace_epoch.checked_add(1) == Some(old.epoch),
            "switch id conflict"
        );
        return Ok(exec.response(&old));
    }
    if let Some(rid) = req.request_id.as_ref() {
        ensure!(
            exec.slot
                .proposal()
                .is_some_and(|p| p.request_id == *rid && p.target_id == req.target_id),
            "workspace proposal expired"
        );
    }
    ensure!(old.epoch == req.workspace_epoch, "workspace_stale");
    if old.target_id == req.target_id {
        exec.slot.clear_proposal();
        return Ok(exec.response(&old));
    }
    drop(old);
    let mut current = exec.slot.try_switch(req.workspace_epoch)?;
    ensure!(env.workspace_delegations_idle().await, "workspace_busy");
    if let Some(mailbox) = env.cfg.session_manager.user_input_mailbox_for(id) {
        let queue = mailbox.snapshot().await;
        ensure!(
            queue.items.is_empty() && queue.active_request_id.is_none(),
            "workspace_busy"
        );
    }
    let pool = env.cfg.mcp_pool.as_ref().context("workspace unavailable")?;
    pool.verify_shared_environment_close(id)
        .await
        .map_err(anyhow::Error::msg)?;
    match pool.workspace_live_tasks(id).await {
        PeripheralTasks::Known(tasks) if tasks.is_empty() => {}
        PeripheralTasks::Unknown { detail } => {
            return Err(anyhow!("workspace_task_unknown: {detail}"))
        }
        _ => return Err(anyhow!("workspace_busy")),
    }
    let next = current
        .epoch
        .checked_add(1)
        .context("workspace version exhausted")?;
    let candidate = peri_time::timeout(
        Duration::from_secs(40),
        exec.config.prepare(
            &req.target_id,
            next,
            &exec.local_cwd,
            &exec.input,
            cancel.clone(),
        ),
    )
    .await
    .context("workspace preparation timed out")??;
    let notice = changed(&current.target_id, &candidate)?;
    let saved = receipt(&candidate, req.switch_id);
    {
        let map = sessions.lock().await;
        let state = map.get(id).context("session closed")?;
        ensure!(
            !cancel.is_cancelled()
                && idle(state, &env)
                && state
                    .environment
                    .as_ref()
                    .is_some_and(|e| Arc::ptr_eq(e, &env)),
            "workspace_busy"
        );
    }
    // Do not race cancellation against this transaction. A dropped future or
    // uncertain commit must prevent execution with the old in-memory binding.
    let writer = resources
        .execution_writer()
        .context("atomic switching unavailable")?;
    exec.slot.set_blocked(true);
    if let Err(error) = writer.commit_execution(&thread, &saved, notice).await {
        if !error.is_persistence_uncertain() {
            exec.slot.set_blocked(false);
        }
        return Err(error.into());
    }
    pool.workspace_changed().await;
    env.revoke_workspace_invocations();
    *current = candidate;
    exec.slot.clear_proposal();
    exec.slot.set_blocked(false);
    Ok(exec.response(&current))
}

#[cfg(test)]
#[path = "execution_config_test.rs"]
mod config_tests;
