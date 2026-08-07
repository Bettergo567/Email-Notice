use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OAuthRefreshErrorKind {
    Network,
    TemporarilyUnavailable,
    ReauthorizationRequired,
    InvalidResponse,
}

impl OAuthRefreshErrorKind {
    pub fn is_retryable(self) -> bool {
        !matches!(self, Self::ReauthorizationRequired)
    }
}

#[derive(Debug, Error)]
pub enum AppError {
    #[error("无效输入：{0}")]
    Validation(String),
    #[error("账户不存在")]
    AccountNotFound,
    #[error("凭证不可用：{0}")]
    Credential(String),
    #[error("本地状态库错误：{0}")]
    Storage(String),
    #[error("邮件服务器错误：{0}")]
    Mail(String),
    #[error("OAuth 授权失败：{0}")]
    OAuth(String),
    #[error("Google token 刷新失败：{detail}")]
    OAuthRefresh {
        kind: OAuthRefreshErrorKind,
        detail: String,
    },
    #[error("系统错误：{0}")]
    System(String),
}

impl From<rusqlite::Error> for AppError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Storage(value.to_string())
    }
}

impl serde::Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

pub type AppResult<T> = Result<T, AppError>;
