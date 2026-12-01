use std::sync::Arc;

use super::super::vault_mount::VaultHostHandoff;
use super::AcpChild;

/// 从 spawn 到发布期间，错误、取消和 unwind 都先关闭 ACP admission。
/// 专用宿主交回 Session owner 继续 drain；不能把 abort 请求当成停止证据。
pub(super) struct SpawnGuard<'a> {
    child: Option<AcpChild>,
    handoff: Option<&'a VaultHostHandoff>,
}

impl<'a> SpawnGuard<'a> {
    pub(super) fn new(child: AcpChild, handoff: Option<&'a VaultHostHandoff>) -> Self {
        Self {
            child: Some(child),
            handoff,
        }
    }

    pub(super) fn child(&mut self) -> &mut AcpChild {
        self.child.as_mut().expect("ACP spawn guard is armed")
    }

    pub(super) fn publish(mut self) -> AcpChild {
        self.child.take().expect("ACP spawn guard is armed")
    }
}

impl Drop for SpawnGuard<'_> {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        child.client.close();
        if let Some(handoff) = self.handoff {
            handoff.retain(Arc::new(child));
        } else if let Some(reader) = child.reader.get_mut().as_ref() {
            reader.abort();
        }
        // 普通宿主未交接时，由 AcpHostHandle::drop 中止尚未退出的 host loop。
    }
}
