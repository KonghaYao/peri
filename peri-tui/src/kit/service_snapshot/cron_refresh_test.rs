//! 按需重读的测试接缝：记录「用户已请求重试」而不真正发起 RPC。

use std::cell::Cell;

thread_local! {
    static REFRESH_REQUESTS: Cell<u32> = const { Cell::new(0) };
    static ARMED: Cell<bool> = const { Cell::new(false) };
}

/// 测试接缝：接管一次重试请求并记录；未接管时返回 false（走真实发送分支）。
pub(super) fn intercept_refresh() -> bool {
    if !ARMED.with(Cell::get) {
        return false;
    }
    REFRESH_REQUESTS.with(|count| count.set(count.get() + 1));
    true
}

/// 重试请求记录器：安装期间不真正调用 ACP。
pub struct RefreshGuard;

impl RefreshGuard {
    pub fn install() -> Self {
        ARMED.with(|armed| armed.set(true));
        REFRESH_REQUESTS.with(|count| count.set(0));
        Self
    }

    pub fn requests() -> u32 {
        REFRESH_REQUESTS.with(Cell::get)
    }
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        ARMED.with(|armed| armed.set(false));
        REFRESH_REQUESTS.with(|count| count.set(0));
    }
}
