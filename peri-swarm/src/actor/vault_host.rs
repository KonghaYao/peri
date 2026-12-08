//! 构造中或待关停的 ACP 归原 Session owner 对账；未完成的句柄不能随请求退出而丢弃。

use std::collections::{hash_map::Entry, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

use super::AcpChild;

#[derive(Default)]
pub struct VaultHostHandoff {
    child: Mutex<Option<Arc<AcpChild>>>,
    may_have_started: AtomicBool,
}

impl VaultHostHandoff {
    pub(crate) fn mark_opening(&self) {
        self.may_have_started.store(true, Ordering::Release);
    }

    pub(crate) fn retain(&self, child: Arc<AcpChild>) {
        self.mark_opening();
        *self.child.lock() = Some(child);
    }

    pub(super) fn child(&self) -> Option<Arc<AcpChild>> {
        self.child.lock().clone()
    }

    pub(super) fn never_opened(&self) -> bool {
        !self.may_have_started.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub(crate) struct VaultHostStops {
    pending: Mutex<HashMap<String, Arc<VaultHostStop>>>,
    owned: Mutex<HashMap<String, (String, bool)>>,
    retired: AtomicBool,
}

impl VaultHostStops {
    pub(super) fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    pub(super) fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
    }

    pub(super) fn owns(&self, id: &str, root: &str) -> bool {
        self.owned
            .lock()
            .get(id)
            .is_some_and(|(owned, _)| owned == root)
    }

    pub(super) fn claimed(&self, id: &str, root: &str) {
        self.owned
            .lock()
            .insert(id.to_owned(), (root.to_owned(), false));
    }

    pub(super) fn confirmed(&self, id: &str, root: &str) {
        self.owned
            .lock()
            .insert(id.to_owned(), (root.to_owned(), true));
    }

    pub(super) fn is_confirmed(&self, id: &str, root: &str) -> bool {
        self.owned
            .lock()
            .get(id)
            .is_some_and(|(owned, stopped)| owned == root && *stopped)
    }

    pub(super) fn forget(&self, id: &str) {
        self.owned.lock().remove(id);
    }

    pub(super) fn session_ids(&self) -> Vec<String> {
        let mut ids: Vec<_> = self.owned.lock().keys().cloned().collect();
        ids.extend(self.pending.lock().keys().cloned());
        ids
    }

    pub(super) fn get(&self, id: &str) -> Option<Arc<VaultHostStop>> {
        self.pending.lock().get(id).cloned()
    }

    pub(super) fn begin(self: &Arc<Self>, id: &str) -> Option<VaultHostOpening> {
        let mut stops = self.pending.lock();
        let Entry::Vacant(slot) = stops.entry(id.to_owned()) else {
            return None;
        };
        let stop = Arc::new(VaultHostStop::default());
        stop.opening.store(true, Ordering::Relaxed);
        slot.insert(stop.clone());
        Some(VaultHostOpening {
            stops: self.clone(),
            id: id.to_owned(),
            stop,
            published: false,
        })
    }

    pub(super) fn retain(&self, id: &str, child: Option<Arc<AcpChild>>) -> Arc<VaultHostStop> {
        let stop = self
            .pending
            .lock()
            .entry(id.to_owned())
            .or_default()
            .clone();
        if let Some(child) = child {
            stop.host.retain(child);
        }
        stop
    }

    pub(super) fn finish(&self, id: &str, stop: &Arc<VaultHostStop>) {
        let mut stops = self.pending.lock();
        if stops
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, stop))
        {
            stops.remove(id);
        }
    }
}

#[derive(Default)]
pub(super) struct VaultHostStop {
    pub(super) host: VaultHostHandoff,
    pub(super) attempt: tokio::sync::Mutex<bool>, // 已请求 close，不能当作可重新装配的 fence。
    opening: AtomicBool,
}

impl VaultHostStop {
    pub(super) fn is_opening(&self) -> bool {
        self.opening.load(Ordering::Acquire)
    }
}

pub(super) struct VaultHostOpening {
    stops: Arc<VaultHostStops>,
    id: String,
    pub(super) stop: Arc<VaultHostStop>,
    published: bool,
}

impl VaultHostOpening {
    pub(super) fn publish(mut self) {
        self.published = true;
        self.stops.finish(&self.id, &self.stop);
    }
}

impl Drop for VaultHostOpening {
    fn drop(&mut self) {
        if !self.published {
            if let Some(child) = self.stop.host.child() {
                child.close_admission();
            }
        }
        self.stop.opening.store(false, Ordering::Release);
    }
}
