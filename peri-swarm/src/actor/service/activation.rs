//! 执行者代次的共享激活（P2 S4）。
//!
//! 一个 key 的第一代执行者要把上一代留下的持久事实收敛成可服务状态：结算
//! 无法再作答的审批、锁存 Vault 的停止未确认态，并回读恢复尾游标。这些动作
//! 原先只存在于 Cluster actor 的 `on_start`，Mini 因此缺少同一语义。现在由
//! 执行者在首个入口处完成一次；`open_stream` 仍然只注册通道，不读行、不激活。

use super::*;
use crate::domain::InputState;
use serde_json::json;

/// 一代执行者恢复出的只读事实。
///
/// 只有 `rivet` 的 actor 读取这些字段填恢复快照；执行者本身在两种 feature
/// 组合里都要完成激活副作用，因此非 rivet 构建允许字段未读。
#[cfg_attr(not(feature = "rivet"), allow(dead_code))]
#[derive(Debug)]
pub(crate) struct Activation {
    /// key 还没有持久行时为 `None`（create 之前的预激活）。
    pub(crate) row: Option<SwarmSessionRow>,
    /// 持久尾游标；`MAX(seq)` 失败时回退到行内的 `last_item_seq`。
    pub(crate) last_item_seq: u64,
}

impl Activation {
    fn absent() -> Self {
        Self {
            row: None,
            last_item_seq: 0,
        }
    }
}

impl AcpSwarmService {
    /// 每代执行者只成功一次。
    ///
    /// 独立构造器没有代次 key（它是测试装配，可服务多个 id 并直接注入宿主），
    /// 因此不激活。目录拥有的执行者把加载交给共享初始化门：并发入口共享成功、
    /// 失败、panic 与超时，调用方取消不会撤销初始化。失败不写缓存，下一次入口
    /// 重试；成功停在门内，直到 `reset_activation`。
    pub(crate) async fn activate(&self) -> Result<Arc<Activation>, SwarmError> {
        let Some(key) = self.key.clone() else {
            return Ok(Arc::new(Activation::absent()));
        };
        let Some(this) = self.self_arc() else {
            return self.activation_inline(&key).await;
        };
        let gate = Arc::clone(&this.activation);
        let tasks = Arc::clone(&this.tasks);
        let budget = this.init_wait_budget();
        gate.run(
            budget,
            true,
            move || {
                let this = Arc::clone(&this);
                async move { this.load_activation(&key).await.map(Arc::new) }
            },
            move |future, publish| spawn_init_task(&tasks, future, publish),
        )
        .await
    }

    /// 非 `Arc` 拥有的执行者（standalone 与 Cluster builder）保持原有串行缓存。
    async fn activation_inline(&self, key: &LogicalId) -> Result<Arc<Activation>, SwarmError> {
        let mut cache = self.activation_inline.lock().await;
        if let Some(current) = cache.as_ref() {
            return Ok(Arc::clone(current));
        }
        let loaded = Arc::new(self.load_activation(key).await?);
        *cache = Some(Arc::clone(&loaded));
        Ok(loaded)
    }

    /// 同一 key 的重建走新一代激活。
    pub(super) async fn reset_activation(&self) {
        self.activation.reset();
        *self.activation_inline.lock().await = None;
    }

    async fn load_activation(&self, key: &LogicalId) -> Result<Activation, SwarmError> {
        let Some(mut row) = self
            .store
            .swarm_get_session(key.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?
        else {
            return Ok(Activation::absent());
        };
        if is_vault_session(&row) {
            // 新实例没有旧 ACP 的停止证明，只能把行锁存为停止未确认；这不是
            // 审批结算，旧审批留在 Vault 的专用恢复路径里。
            // A failed fence must not become a cached successful activation.
            if self.latch_vault_stop(&row).await? {
                row.state = SessionState::VaultStopUnconfirmed;
            }
        } else if !matches!(
            row.state,
            SessionState::Creating | SessionState::VaultCreating
        ) {
            // 中断的 create 不可能已开始 turn，且 create 路径的
            // `recover_creating_row` 负责它的恢复；这里结算会与其竞争。
            match crate::service::settle_orphan_approvals(self.store.as_ref(), key.as_str()).await {
                Ok(0) => {}
                Ok(settled) => tracing::warn!(
                    logical_id = key.as_str(),
                    settled,
                    "swarm settled approvals orphaned by the previous generation"
                ),
                Err(error) => {
                    // Do not cache a partial activation: the next command must
                    // retry the settlement instead of leaving an orphaned
                    // approval pending forever behind a cached success.
                    return Err(error);
                }
            }
        }
        let last_item_seq = match self.store.swarm_last_seq(key.as_str()).await {
            Ok(seq) => seq,
            Err(error) => {
                tracing::warn!(
                    logical_id = key.as_str(),
                    error = %error,
                    "swarm activation could not read MAX(seq); using the session row"
                );
                row.last_item_seq
            }
        };
        Ok(Activation {
            row: Some(row),
            last_item_seq,
        })
    }
    /// D5: fail accepted turns that no runner ever claimed.
    ///
    /// Called on the write entry points (`create`/`accept input`), not on reads:
    /// a read-only process does not settle another process's queued row. The
    /// scan is one bounded page; a longer backlog is settled by the next write.
    pub(crate) async fn settle_unstarted_turns(&self, key: &LogicalId) -> Result<(), SwarmError> {
        // Ownership proof: an unstarted turn can only be owned by a live host
        // or a registered handoff in this process. Without either, the row is
        // from a previous generation (D5).
        if self.slot.lock().is_some() {
            return Ok(());
        }
        // A concurrent attach can publish the owner while the store is read.
        // Serialize the absence proof with structural changes, then recheck.
        let _structure = self.structure.lock().await;
        if self.slot.lock().is_some() || self.tasks.active() > 0 || self.deferred_turns() > 0 {
            return Ok(());
        }
        let Some(row) = self
            .store
            .swarm_get_session(key.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?
        else {
            return Ok(());
        };
        if is_vault_session(&row) {
            return Ok(());
        }
        let turns = self
            .store
            .swarm_turn_page(
                key.as_str(),
                &crate::domain::TurnsWindow {
                    order: crate::domain::ItemOrder::Desc,
                    after: None,
                    limit: 200,
                },
            )
            .await
            .map_err(|error| store_failure("turn_page", error))?;
        for turn in turns
            .into_iter()
            .filter(|turn| turn.status == crate::domain::TurnStatus::Queued)
        {
            let mut failed = turn;
            failed.status = crate::domain::TurnStatus::Failed;
            failed.completed_at = Some(crate::domain::official::unix_now());
            failed.error = Some(json!({
                "code": "internal_error",
                "message": crate::service::TurnSettlement::Interrupted.message(),
            }));
            let turn_id = failed.turn_id.clone();
            self.store
                .swarm_upsert_turn(failed)
                .await
                .map_err(|error| store_failure("settle_unstarted_turn", error))?;
            if let Some(input_id) = turn_id.strip_prefix("turn_input_") {
                self.store
                    .swarm_set_input_state(key.as_str(), input_id, InputState::Failed)
                    .await
                    .map_err(|error| store_failure("settle_unstarted_receipt", error))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "activation_test.rs"]
mod activation_test;
