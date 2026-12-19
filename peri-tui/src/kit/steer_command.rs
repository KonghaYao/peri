//! 用户输入命令的协议载荷。

use peri_acp_types::session::UserInput;

#[derive(Clone, Debug)]
pub(crate) enum SteerCommandKind {
    Refresh,
    Enqueue(UserInput),
    Dispatch(Vec<String>),
    TakeBack { id: String, restore_draft: bool },
}

#[derive(Clone, Debug)]
pub(crate) struct SteerCommand {
    pub(crate) session_id: String,
    pub(crate) epoch: u64,
    pub(crate) command_id: String,
    pub(crate) generation: Option<String>,
    /// 入队受理后自动跟进的发送选择；失败只保留待发送项，不回退为重新入队。
    pub(crate) auto_dispatch: bool,
    pub(crate) kind: SteerCommandKind,
}
