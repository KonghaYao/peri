//! Per-session Quest mode. The first accepted user request fixes the mode;
//! restored sessions read the local marker or their loaded history first.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::kit::atoms::{self, SessionQuestMode};
use crate::kit::tui_render_unit::TuiRenderUnit;

const MAX_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredMode {
    quest: bool,
}

/// 随提交冻结的模式判定，只有 consumer 确认受理后才用于固定会话模式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestRequestMode {
    pub(crate) session: String,
    pub(crate) epoch: u64,
    pub(crate) quest: bool,
}

/// 解析结果区分「已判定」与「临时显示值」：只有已判定值可以 pin/落盘。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedSessionMode {
    pub(crate) mode: bool,
    pub(crate) decided: bool,
}

fn current_identity() -> (String, u64) {
    (
        atoms::ACTIVE_SESSION_ID.state().read().clone(),
        atoms::BRIDGE_RESET_COUNTER.get(),
    )
}

pub(crate) fn session_active() -> bool {
    for _ in 0..2 {
        let identity = current_identity();
        if identity.0.is_empty() {
            return super::enabled();
        }
        let resolved = resolve_current(&identity);
        if current_identity() == identity {
            return resolved.mode;
        }
    }
    super::enabled()
}

fn resolve_current(identity: &(String, u64)) -> ResolvedSessionMode {
    let (session, epoch) = identity;
    let current = atoms::SESSION_QUEST_MODE.state().read().clone();
    let same = current.session == *session && current.epoch == *epoch;
    let pinned = (same && !current.mode_provisional)
        .then_some(current.mode)
        .flatten();
    let history = if pinned.is_some() {
        None
    } else {
        history_mode_for(identity)
    };
    let resolved = resolve_session_mode(pinned, None, history, super::enabled());
    if resolved.decided {
        return resolved;
    }
    // 临时 pin 仍决定当前显示与信封，但 decided=false 让迟到历史可以覆盖它。
    match (same && current.mode_provisional)
        .then_some(current.mode)
        .flatten()
    {
        Some(mode) => ResolvedSessionMode {
            mode,
            decided: false,
        },
        None => resolved,
    }
}

/// 非渲染路径的历史/模式同步：基于快照推断后固定并落盘，写入前后重新校验身份。
pub(crate) fn sync_session_mode() {
    let identity = current_identity();
    sync_session_mode_at(&identity);
}

fn sync_session_mode_at(identity: &(String, u64)) {
    if identity.0.is_empty() {
        return;
    }
    let current = atoms::SESSION_QUEST_MODE.state().read().clone();
    let same = current.session == identity.0 && current.epoch == identity.1;
    if same && current.mode.is_some() && !current.mode_provisional {
        // 已判定（标记、历史推断或历史就绪后的受理请求）；实时用户气泡不得提前固定。
        return;
    }
    let resolved = resolve_current(identity);
    if current_identity() != *identity {
        return;
    }
    if resolved.decided {
        pin_authoritative(&identity.0, identity.1, resolved.mode);
        if current_identity() != *identity {
            return;
        }
        persist_mark(&identity.0, resolved.mode);
        return;
    }
    if same
        && current.mode_provisional
        && current.history_ready
        && let Some(mode) = current.mode
    {
        // 历史完整且没有可推翻它的推断：临时 pin 提升为权威并重写标记。
        pin_authoritative(&identity.0, identity.1, mode);
        if current_identity() != *identity {
            return;
        }
        persist_mark(&identity.0, mode);
        return;
    }
    if same
        && current.history_ready
        && current.mode.is_none()
        && let Some(mode) = current.pending_request
    {
        // 历史完整且无可见用户消息：用待定期间首个受理请求的模式固定并落盘。
        pin_authoritative(&identity.0, identity.1, mode);
        if current_identity() != *identity {
            return;
        }
        persist_mark(&identity.0, mode);
    }
}

/// Fix the mode for the session after its first accepted user request.
pub(crate) fn record_request_mode(request: &QuestRequestMode, accepted_session: &str) {
    let session = atoms::ACTIVE_SESSION_ID.state().read().clone();
    if session.is_empty() || session != accepted_session {
        return;
    }
    let epoch = atoms::BRIDGE_RESET_COUNTER.get();
    if request.session.is_empty() {
        // 兼容空 session 的旧调用方，但仍要求请求属于当前 epoch。
        if request.epoch != epoch {
            return;
        }
    } else if request.session != session || request.epoch != epoch {
        return;
    }
    let identity = (session, epoch);
    let current = atoms::SESSION_QUEST_MODE.state().read().clone();
    let same = current.session == identity.0 && current.epoch == identity.1;
    if same && current.mode.is_some() && !current.mode_provisional {
        return;
    }
    let resolved = resolve_current(&identity);
    if current_identity() != identity {
        return;
    }
    if resolved.decided {
        // 恢复会话的历史/标记优先于提交时的临时 wire 模式。
        pin_authoritative(&identity.0, identity.1, resolved.mode);
        if current_identity() != identity {
            return;
        }
        persist_mark(&identity.0, resolved.mode);
        return;
    }
    if same && current.mode.is_some() {
        // 超时/部分历史期间已有第一个受理请求临时固定；后续请求不改写。
        return;
    }
    let (history_ready, timeout, partial) = if same {
        (
            current.history_ready,
            current.history_timeout,
            current.history_partial,
        )
    } else {
        (!atoms::SESSION_RESTORING.get(), false, false)
    };
    if !history_ready && !timeout && !partial {
        if !same {
            return;
        }
        // 恢复中的历史尚未到达：保留首个已受理请求的模式，待历史确认无用户消息后再固定。
        let atom = atoms::SESSION_QUEST_MODE.state();
        let mut state = atom.read().clone();
        if state.session != identity.0
            || state.epoch != identity.1
            || state.mode.is_some()
            || state.pending_request.is_some()
        {
            return;
        }
        state.pending_request = Some(request.quest);
        if current_identity() != identity {
            return;
        }
        atoms::SESSION_QUEST_MODE.set(state);
        return;
    }
    if current_identity() != identity {
        return;
    }
    let mode = if same {
        current.pending_request.unwrap_or(request.quest)
    } else {
        request.quest
    };
    if history_ready {
        pin_authoritative(&identity.0, identity.1, mode);
    } else {
        // 超时/部分历史只解除界面等待：先按请求临时固定并保留待纠正来源信息。
        pin_provisional(
            &identity.0,
            identity.1,
            mode,
            current.pending_live.clone(),
            timeout,
            partial,
            current.pending_load_generation.clone(),
        );
    }
    if current_identity() != identity {
        return;
    }
    persist_mark(&identity.0, mode);
}

/// Read the marker before a boundary publishes the new session identity.
pub(crate) fn marker_for_boundary(session: &str) -> Option<bool> {
    if session.is_empty() {
        None
    } else {
        read_mark(session)
    }
}

/// Install the new boundary state after history was cleared and before the
/// new session id becomes visible.
pub(crate) fn install_session_boundary(
    session: &str,
    epoch: u64,
    mark: Option<bool>,
    history_ready: bool,
) {
    atoms::SESSION_QUEST_MODE.set(SessionQuestMode {
        session: session.to_owned(),
        epoch,
        mode: mark,
        mode_provisional: false,
        history_ready: history_ready || session.is_empty(),
        history_partial: false,
        history_timeout: false,
        pending_request: None,
        pending_live: Vec::new(),
        pending_load_generation: None,
    });
}

/// 未判定会话记录本地提交文本，历史推断跳过这些实时气泡，避免首请求提前固定模式。
pub(crate) fn note_live_submission(text: &str) {
    if text.is_empty() {
        return;
    }
    let identity = current_identity();
    if identity.0.is_empty() {
        return;
    }
    let atom = atoms::SESSION_QUEST_MODE.state();
    let mut state = atom.read().clone();
    let settled = state.mode.is_some() && !state.mode_provisional;
    if state.session != identity.0 || state.epoch != identity.1 || settled {
        return;
    }
    if !state.pending_live.iter().any(|pending| pending == text) {
        state.pending_live.push(text.to_owned());
        if current_identity() != identity {
            return;
        }
        atoms::SESSION_QUEST_MODE.set(state);
    }
}

/// 恢复会话历史已权威完成（到达或确认空）时解除等待；不写 beta 回退结果。
pub(crate) fn mark_history_ready(session: &str, epoch: u64) {
    let identity = current_identity();
    if identity.0 != session || identity.0.is_empty() || identity.1 != epoch {
        return;
    }
    let atom = atoms::SESSION_QUEST_MODE.state();
    let mut state = atom.read().clone();
    if state.session != identity.0 || state.epoch != identity.1 {
        return;
    }
    state.history_ready = true;
    state.history_partial = false;
    state.history_timeout = false;
    state.pending_load_generation = None;
    // mode_provisional 不在这一步直接清除：由统一 sync 决定历史覆盖还是提升为权威。
    if current_identity() != identity {
        return;
    }
    atoms::SESSION_QUEST_MODE.set(state);
    sync_session_mode_at(&identity);
}

/// 启动恢复的界面等待超时：只允许受理请求先临时固定，不代表历史已权威为空。
pub(crate) fn mark_history_timeout(session: &str, epoch: u64) {
    let identity = current_identity();
    if identity.0 != session || identity.0.is_empty() || identity.1 != epoch {
        return;
    }
    let atom = atoms::SESSION_QUEST_MODE.state();
    let mut state = atom.read().clone();
    if state.session != identity.0
        || state.epoch != identity.1
        || state.history_ready
        || (state.mode.is_some() && !state.mode_provisional)
    {
        return;
    }
    if !state.history_timeout {
        state.history_timeout = true;
        if current_identity() != identity {
            return;
        }
        atoms::SESSION_QUEST_MODE.set(state);
    }
}

/// 历史页/加载已开始或已接纳部分页但尚未完整：只允许临时 pin，不写标记。
pub(crate) fn mark_history_partial(session: &str, epoch: u64) {
    let identity = current_identity();
    if identity.0 != session || identity.0.is_empty() || identity.1 != epoch {
        return;
    }
    let atom = atoms::SESSION_QUEST_MODE.state();
    let mut state = atom.read().clone();
    if state.session != identity.0
        || state.epoch != identity.1
        || state.history_ready
        || (state.mode.is_some() && !state.mode_provisional)
    {
        return;
    }
    if !state.history_partial {
        state.history_partial = true;
        if current_identity() != identity {
            return;
        }
        atoms::SESSION_QUEST_MODE.set(state);
    }
}

/// V1 回放开始前登记本次 loadGeneration，host 完成通知必须回显同一代次。
pub(crate) fn begin_history_load(session: &str, epoch: u64, generation: &str) {
    if generation.is_empty() {
        return;
    }
    let identity = current_identity();
    if identity.0 != session || identity.0.is_empty() || identity.1 != epoch {
        return;
    }
    let atom = atoms::SESSION_QUEST_MODE.state();
    let mut state = atom.read().clone();
    if state.session != identity.0 || state.epoch != identity.1 {
        return;
    }
    state.pending_load_generation = Some(generation.to_owned());
    if current_identity() != identity {
        return;
    }
    atoms::SESSION_QUEST_MODE.set(state);
}

/// host 的 V1 完成通知：仅当回显代次等于当前 pending load 时才确认完成。
pub(crate) fn complete_history_load_generation(session: &str, generation: &str) {
    let identity = current_identity();
    if identity.0.is_empty() || identity.0 != session || generation.is_empty() {
        return;
    }
    let matches = {
        let atom = atoms::SESSION_QUEST_MODE.state();
        let state = atom.read();
        state.session == identity.0
            && state.epoch == identity.1
            && state.pending_load_generation.as_deref() == Some(generation)
    };
    if !matches {
        return;
    }
    sync_session_mode_at(&identity);
    if current_identity() != identity {
        return;
    }
    let still_pending = {
        let atom = atoms::SESSION_QUEST_MODE.state();
        let state = atom.read();
        state.session == identity.0
            && state.epoch == identity.1
            && state.pending_load_generation.as_deref() == Some(generation)
    };
    if still_pending {
        mark_history_ready(session, identity.1);
    }
}

/// V1 历史回放通知全部进入桥接后确认完成：先按完整快照推断，再标记历史就绪。
pub(crate) fn complete_history_load(session: &str, epoch: u64) {
    let identity = current_identity();
    if identity.0.is_empty() || identity.0 != session || identity.1 != epoch {
        return;
    }
    sync_session_mode_at(&identity);
    if current_identity() != identity {
        return;
    }
    mark_history_ready(session, epoch);
}

/// Reset the pin for a session boundary and preload the target session marker.
#[cfg(test)]
pub(crate) fn session_boundary(session: &str) {
    let epoch = atoms::BRIDGE_RESET_COUNTER.get();
    let mark = marker_for_boundary(session);
    install_session_boundary(session, epoch, mark, session.is_empty());
    sync_session_mode();
}

fn pin_authoritative(session: &str, epoch: u64, mode: bool) {
    atoms::SESSION_QUEST_MODE.set(SessionQuestMode {
        session: session.to_owned(),
        epoch,
        mode: Some(mode),
        mode_provisional: false,
        history_ready: true,
        history_partial: false,
        history_timeout: false,
        pending_request: None,
        pending_live: Vec::new(),
        pending_load_generation: None,
    });
}

fn pin_provisional(
    session: &str,
    epoch: u64,
    mode: bool,
    pending_live: Vec<String>,
    history_timeout: bool,
    history_partial: bool,
    pending_load_generation: Option<String>,
) {
    atoms::SESSION_QUEST_MODE.set(SessionQuestMode {
        session: session.to_owned(),
        epoch,
        mode: Some(mode),
        mode_provisional: true,
        history_ready: false,
        history_partial,
        history_timeout,
        pending_request: None,
        pending_live,
        pending_load_generation,
    });
}

fn persist_mark(session: &str, mode: bool) {
    if let Err(error) = write_mark(session, mode) {
        tracing::warn!(
            session = %session,
            error = %format!("{error:#}"),
            "failed to persist Quest session mode"
        );
    }
}

pub(crate) fn resolve_session_mode(
    pin: Option<bool>,
    mark: Option<bool>,
    history: Option<bool>,
    beta: bool,
) -> ResolvedSessionMode {
    let decided = pin.or(mark).or(history);
    ResolvedSessionMode {
        mode: decided.unwrap_or(beta),
        decided: decided.is_some(),
    }
}

fn history_mode_for(identity: &(String, u64)) -> Option<bool> {
    let current = atoms::SESSION_QUEST_MODE.state().read().clone();
    let mut skip = if current.session == identity.0 && current.epoch == identity.1 {
        current.pending_live
    } else {
        Vec::new()
    };
    let models = atoms::VIEW_MODELS.state();
    let snapshot = models.read();
    let (mode, replay) = scan_units(snapshot.items.iter(), &mut skip);
    mode.or(replay.then_some(true))
}

#[cfg(test)]
pub(crate) fn mode_from_units(units: &[TuiRenderUnit]) -> Option<bool> {
    let (mode, replay) = scan_units(units, &mut Vec::new());
    mode.or(replay.then_some(true))
}

fn scan_units<'a>(
    units: impl IntoIterator<Item = &'a TuiRenderUnit>,
    skip: &mut Vec<String>,
) -> (Option<bool>, bool) {
    let mut replay = false;
    for unit in units {
        match unit {
            TuiRenderUnit::TuiUserBubble(bubble) if bubble.reminder.is_none() => {
                if let Some(index) = skip.iter().position(|pending| pending == &bubble.text) {
                    skip.remove(index);
                    continue;
                }
                return (Some(super::parse_user(&bubble.text).is_some()), replay);
            }
            TuiRenderUnit::TuiAssistantBubble(bubble) => {
                replay |= super::replies(&bubble.text, false).next().is_some();
            }
            TuiRenderUnit::TuiCollapsedGroup(group) => {
                let (mode, nested) = scan_units(&group.view_models, skip);
                replay |= nested;
                if let Some(mode) = mode {
                    return (Some(mode), replay);
                }
            }
            _ => {}
        }
    }
    (None, replay)
}

fn read_mark(session: &str) -> Option<bool> {
    match path(session).and_then(|path| read(&path)) {
        Ok(mode) => mode,
        Err(error) => {
            tracing::warn!(
                session = %session,
                error = %format!("{error:#}"),
                "failed to read Quest session mode"
            );
            None
        }
    }
}

fn write_mark(session: &str, quest: bool) -> Result<()> {
    path(session).and_then(|path| write(&path, quest))
}

fn path(session: &str) -> Result<PathBuf> {
    ensure!(!session.is_empty(), "missing Quest session ID");
    let home = dirs::home_dir()
        .filter(|dir| dir.is_absolute())
        .context("cannot locate user home for Quest sessions")?;
    Ok(mark_path(&home, session))
}

pub(crate) fn mark_path(home: &Path, session: &str) -> PathBuf {
    // Remote session IDs can contain path separators and platform-reserved names.
    let key: String = Sha256::digest(session.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    home.join(".peri")
        .join("quest-sessions")
        .join(format!("{key}.json"))
}

fn read(path: &Path) -> Result<Option<bool>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open Quest session mode"),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("read Quest session mode")?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "Quest session mode file too large"
    );
    let stored: StoredMode =
        serde_json::from_slice(&bytes).context("invalid Quest session mode file")?;
    Ok(Some(stored.quest))
}

fn write(path: &Path, quest: bool) -> Result<()> {
    let dir = path.parent().context("missing Quest sessions directory")?;
    fs::create_dir_all(dir).context("create Quest sessions directory")?;
    let bytes = serde_json::to_vec(&StoredMode { quest }).context("encode Quest session mode")?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "Quest session mode file too large"
    );
    let mut tmp = NamedTempFile::new_in(dir).context("create temporary Quest session mode")?;
    tmp.write_all(&bytes).context("write Quest session mode")?;
    tmp.as_file()
        .sync_all()
        .context("sync Quest session mode")?;
    tmp.persist(path).context("publish Quest session mode")?;
    Ok(())
}

#[cfg(test)]
#[path = "session_test.rs"]
mod tests;

#[cfg(test)]
#[path = "session_history_test.rs"]
mod history_tests;
