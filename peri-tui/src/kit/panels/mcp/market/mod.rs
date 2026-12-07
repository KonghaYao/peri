//! MCP Market 页签：Registry 浏览、搜索、分页、安装预览。

mod fetch;
mod handler;
mod render;
mod state;

pub(crate) use fetch::dispatch_browse;
pub(crate) use handler::handle_market_event;
pub(crate) use render::render_market;
pub(crate) use state::{MarketFetchStatus, MarketListItem, MarketState};
