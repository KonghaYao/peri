//! 会话投影只读已挂载的公开 ID，不依赖密钥、live Vault 或执行桥。

use std::collections::BTreeMap;

use crate::store::{SwarmSessionRow, SwarmStore};
use crate::vaults::session::dedicated;

pub(crate) async fn public_mounts(
    store: &dyn SwarmStore,
    rows: &[SwarmSessionRow],
) -> BTreeMap<String, Vec<String>> {
    let ids: Vec<_> = rows
        .iter()
        .filter(|row| row.environment.id.as_deref().is_some_and(dedicated))
        .map(|row| row.logical_id.as_str())
        .collect();
    if ids.is_empty() {
        return BTreeMap::new();
    }
    match store.swarm_vaults() {
        Ok(vaults) => match vaults.get_mounts(&ids).await {
            Ok(mounts) => return mounts,
            Err(error) => tracing::warn!(%error, "无法读取会话的公开 Vault 挂载"),
        },
        Err(error) => tracing::warn!(%error, "会话的公开 Vault 挂载不可用"),
    }
    // 非秘密历史仍可读取。运行路径不使用此投影作准入判断。
    BTreeMap::new()
}

pub(crate) async fn public_mount(store: &dyn SwarmStore, row: &SwarmSessionRow) -> Vec<String> {
    public_mounts(store, std::slice::from_ref(row))
        .await
        .remove(&row.logical_id)
        .unwrap_or_default()
}
