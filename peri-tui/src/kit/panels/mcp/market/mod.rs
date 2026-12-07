//! MCP Market 页签：Registry 浏览、搜索、分页、安装预览。

mod fetch;
mod handler;
mod render;
mod state;

pub(crate) use fetch::dispatch_browse;
pub(crate) use handler::handle_market_event;
pub(crate) use render::{build_table, render_market};
pub(crate) use state::{MarketFetchStatus, MarketState};
// 列表项只在测试里经 `market::` 构造；普通构建没有消费者，单独给测试可见性。
#[cfg(test)]
pub(crate) use state::MarketListItem;
