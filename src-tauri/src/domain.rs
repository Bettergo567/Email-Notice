use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Gmail,
    QqMail,
    IcloudMail,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gmail => "gmail",
            Self::QqMail => "qq_mail",
            Self::IcloudMail => "icloud_mail",
        }
    }

    pub fn requires_oauth(self) -> bool {
        matches!(self, Self::Gmail)
    }
}

impl TryFrom<&str> for Provider {
    type Error = crate::error::AppError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "gmail" => Ok(Self::Gmail),
            "qq_mail" => Ok(Self::QqMail),
            "icloud_mail" => Ok(Self::IcloudMail),
            _ => Err(crate::error::AppError::Validation(
                "不支持的邮箱类型".into(),
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewMode {
    CountOnly,
    SenderOnly,
    SenderAndSubject,
}

impl PreviewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CountOnly => "count_only",
            Self::SenderOnly => "sender_only",
            Self::SenderAndSubject => "sender_and_subject",
        }
    }
}

impl TryFrom<&str> for PreviewMode {
    type Error = crate::error::AppError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "count_only" => Ok(Self::CountOnly),
            "sender_only" => Ok(Self::SenderOnly),
            "sender_and_subject" => Ok(Self::SenderAndSubject),
            _ => Err(crate::error::AppError::Validation(
                "不支持的通知预览设置".into(),
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    Initializing,
    Monitoring,
    Reconnecting,
    NeedsReauth,
    NeedsCredentials,
    Paused,
    Error,
}

impl AccountStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initializing => "initializing",
            Self::Monitoring => "monitoring",
            Self::Reconnecting => "reconnecting",
            Self::NeedsReauth => "needs_reauth",
            Self::NeedsCredentials => "needs_credentials",
            Self::Paused => "paused",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Account {
    pub id: Uuid,
    pub provider: Provider,
    pub email: String,
    pub inbox_name: String,
    pub credential_ref: String,
    pub enabled: bool,
    pub preview_mode: PreviewMode,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub id: Uuid,
    pub provider: Provider,
    pub email: String,
    pub enabled: bool,
    pub preview_mode: PreviewMode,
    pub status: AccountStatus,
    pub status_detail: Option<String>,
    pub last_synced_at: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncState {
    pub account_id: Uuid,
    pub uid_validity: u32,
    pub last_seen_uid: u32,
    pub last_synced_at: i64,
    pub connection_mode: ConnectionMode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectionMode {
    Idle,
    Polling,
}

impl ConnectionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Polling => "polling",
        }
    }
}

impl TryFrom<&str> for ConnectionMode {
    type Error = crate::error::AppError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "idle" => Ok(Self::Idle),
            "polling" => Ok(Self::Polling),
            _ => Err(crate::error::AppError::Storage("未知同步模式".into())),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MailboxSnapshot {
    pub uid_validity: u32,
    pub uid_next: u32,
    pub supports_idle: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteMessage {
    pub uid: u32,
    pub sender: Option<String>,
    pub subject: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewMailEvent {
    pub account_id: Uuid,
    pub count: usize,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatusEvent {
    pub account_id: Uuid,
    pub status: AccountStatus,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GmailOAuthFinishedEvent {
    pub flow_id: Uuid,
    pub account: Option<AccountView>,
    pub error: Option<String>,
}

pub fn unix_timestamp() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
