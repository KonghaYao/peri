//! 执行者代次的共享激活（P2 S4）。
//!
//! 一个 key 的第一代执行者要把上一代留下的持久事实收敛成可服务状态：结算
//! 无法再作答的审批、锁存 Vault 的停止未确认态，并回读恢复尾游标。这些动作
//! 原先只存在于 Cluster actor 的 `on_start`，Mini 因此缺少同一语义。现在由
//! 执行者在首个入口处完成一次；`open_stream` 仍然只注册通道，不读行、不激活。

use super::*;

/// 一代执行者恢复出的只读事实。
///
/// 只有 `full` 的 actor 读取这些字段填恢复快照；执行者本身在两种 feature
/// 组合里都要完成激活副作用，因此非 full 构建允许字段未读。
#[cfg_attr(not(feature = "full"), allow(dead_code))]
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
    /// 因此不激活。失败不写缓存，下一次入口重试。
    pub(crate) async fn activate(&self) -> Result<Arc<Activation>, SwarmError> {
        let Some(key) = self.key.as_ref() else {
            return Ok(Arc::new(Activation::absent()));
        };
        let mut activation = self.activation.lock().await;
        if let Some(current) = activation.as_ref() {
            return Ok(Arc::clone(current));
        }
        let loaded = Arc::new(self.load_activation(key).await?);
        *activation = Some(Arc::clone(&loaded));
        Ok(loaded)
    }

    /// 同一 key 的重建走新一代激活。
    pub(super) async fn reset_activation(&self) {
        *self.activation.lock().await = None;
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
            match self.latch_vault_stop(&row).await {
                Ok(true) => row.state = SessionState::VaultStopUnconfirmed,
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    logical_id = key.as_str(),
                    error = %error,
                    "swarm activation could not record an unconfirmed Vault stop"
                ),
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
                Err(error) => tracing::warn!(
                    logical_id = key.as_str(),
                    error = %error,
                    "swarm could not settle orphaned approvals"
                ),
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
}

#[cfg(test)]
#[path = "activation_test.rs"]
mod activation_test;
