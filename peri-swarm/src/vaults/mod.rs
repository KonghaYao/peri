//! Vault 的非密投影、受约束写入和独立于传输的密文封装。

pub mod crypto;
pub mod limits;
pub mod model;
pub mod service;
pub mod session;
pub mod snapshot;
pub mod validation;

pub use service::VaultService;

#[cfg(test)]
pub(crate) mod test_support;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum VaultError {
    #[error("invalid vault field: {0}")]
    Invalid(&'static str),
    #[error("vault not found")]
    UnknownVault,
    #[error("vault credential not found")]
    UnknownCredential,
    #[error("vault session not found")]
    UnknownSession,
    #[error("vault storage identity conflict")]
    Conflict,
    #[error("vault quota exceeded")]
    Quota,
    #[error("vaults are disabled")]
    Disabled,
    #[error("vault key unavailable")]
    KeyUnavailable,
    #[error("vault credential unavailable")]
    CredentialUnavailable,
    #[error("vault snapshot unavailable")]
    SnapshotUnavailable,
    #[error("vault preflight changed before committing the snapshot")]
    PreflightChanged,
    #[error("vault storage unavailable")]
    Unavailable,
    #[error("vault transaction outcome is unavailable")]
    CommitUnknown,
}

impl VaultError {
    /// 稳定分类，不依赖驱动或密码库错误文本。
    pub const fn status_code(self) -> u16 {
        match self {
            Self::Invalid(_) => 400,
            Self::UnknownVault | Self::UnknownCredential | Self::UnknownSession => 404,
            Self::Conflict | Self::Quota => 409,
            Self::Disabled
            | Self::KeyUnavailable
            | Self::CredentialUnavailable
            | Self::SnapshotUnavailable
            | Self::PreflightChanged
            | Self::Unavailable
            | Self::CommitUnknown => 503,
        }
    }
}
