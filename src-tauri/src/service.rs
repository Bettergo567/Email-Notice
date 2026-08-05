use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use uuid::Uuid;

use crate::credentials::CredentialStore;
use crate::domain::{
    unix_timestamp, Account, AccountStatus, AccountStatusEvent, AccountView,
    GmailOAuthFinishedEvent, NewMailEvent, PreviewMode, Provider, Socks5Proxy,
};
use crate::error::{AppError, AppResult};
use crate::oauth::{refresh_access_token, GoogleTokens};
use crate::providers::{MailCredential, MailboxClient};
use crate::store::SqliteStore;
use crate::sync::{SyncOutcome, SyncProcessor};

pub trait EventSink: Send + Sync {
    fn account_status_changed(&self, event: AccountStatusEvent);
    fn accounts_changed(&self);
    fn new_mail_detected(&self, event: NewMailEvent);
    fn gmail_oauth_finished(&self, event: GmailOAuthFinishedEvent);
}

#[derive(Default)]
pub struct NoopEventSink;

impl EventSink for NoopEventSink {
    fn account_status_changed(&self, _: AccountStatusEvent) {}
    fn accounts_changed(&self) {}
    fn new_mail_detected(&self, _: NewMailEvent) {}
    fn gmail_oauth_finished(&self, _: GmailOAuthFinishedEvent) {}
}

#[derive(Clone)]
struct RuntimeStatus {
    status: AccountStatus,
    detail: Option<String>,
}

pub struct AccountService {
    store: Arc<SqliteStore>,
    credentials: Arc<dyn CredentialStore>,
    events: Arc<dyn EventSink>,
    statuses: Mutex<HashMap<Uuid, RuntimeStatus>>,
}

impl AccountService {
    pub fn new(
        store: Arc<SqliteStore>,
        credentials: Arc<dyn CredentialStore>,
        events: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            store,
            credentials,
            events,
            statuses: Mutex::new(HashMap::new()),
        }
    }

    pub fn store(&self) -> &Arc<SqliteStore> {
        &self.store
    }

    pub fn list_accounts(&self) -> AppResult<Vec<Account>> {
        self.store.list_accounts()
    }

    pub fn list_views(&self) -> AppResult<Vec<AccountView>> {
        self.store
            .list_accounts()?
            .iter()
            .map(|account| self.to_view(account))
            .collect()
    }

    pub fn get_account(&self, id: Uuid) -> AppResult<Account> {
        self.store.get_account(id)
    }

    pub fn add_password_account(
        &self,
        provider: Provider,
        email: String,
        secret: String,
        preview_mode: PreviewMode,
    ) -> AppResult<AccountView> {
        if provider.requires_oauth() {
            return Err(AppError::Validation("Gmail 必须通过 OAuth 授权添加".into()));
        }
        if secret.trim().is_empty() {
            return Err(AppError::Validation("授权凭证不能为空".into()));
        }
        self.add_account(provider, email, secret, preview_mode)
    }

    pub fn add_gmail_account(
        &self,
        email: String,
        tokens: GoogleTokens,
        preview_mode: PreviewMode,
    ) -> AppResult<AccountView> {
        let serialized = serde_json::to_string(&tokens)
            .map_err(|error| AppError::Credential(format!("无法保存 OAuth token：{error}")))?;
        self.add_account(Provider::Gmail, email, serialized, preview_mode)
    }

    pub fn set_enabled(&self, id: Uuid, enabled: bool) -> AppResult<AccountView> {
        let account = self.store.set_enabled(id, enabled, unix_timestamp())?;
        let status = if enabled {
            AccountStatus::Initializing
        } else {
            AccountStatus::Paused
        };
        self.set_status(id, status, None);
        self.events.accounts_changed();
        self.to_view(&account)
    }

    pub fn update_preview(&self, id: Uuid, preview_mode: PreviewMode) -> AppResult<AccountView> {
        let account = self
            .store
            .set_preview_mode(id, preview_mode, unix_timestamp())?;
        self.events.accounts_changed();
        self.to_view(&account)
    }

    pub fn remove_account(&self, id: Uuid) -> AppResult<()> {
        let account = self.store.get_account(id)?;
        self.credentials.delete(&account.credential_ref)?;
        self.store.delete_account(id)?;
        self.statuses
            .lock()
            .map_err(|_| AppError::System("账户状态锁定失败".into()))?
            .remove(&id);
        self.events.accounts_changed();
        Ok(())
    }

    pub fn set_pause_until(&self, timestamp: Option<i64>) -> AppResult<()> {
        let paused = timestamp.is_some_and(|until| until > unix_timestamp());
        self.store
            .set_pause_until(if paused { timestamp } else { None })?;
        for account in self
            .store
            .list_accounts()?
            .into_iter()
            .filter(|account| account.enabled)
        {
            self.set_status(
                account.id,
                if paused {
                    AccountStatus::Paused
                } else {
                    AccountStatus::Initializing
                },
                None,
            );
        }
        self.events.accounts_changed();
        Ok(())
    }

    pub fn pause_until(&self) -> AppResult<Option<i64>> {
        let timestamp = self.store.get_pause_until()?;
        if timestamp.is_some_and(|until| until <= unix_timestamp()) {
            self.store.set_pause_until(None)?;
            return Ok(None);
        }
        Ok(timestamp)
    }

    pub fn is_paused(&self) -> AppResult<bool> {
        Ok(self.pause_until()?.is_some())
    }

    pub fn gmail_socks5_proxy(&self) -> AppResult<Option<Socks5Proxy>> {
        self.store.get_gmail_socks5_proxy()
    }

    pub fn set_gmail_socks5_proxy(&self, proxy: Option<Socks5Proxy>) -> AppResult<()> {
        self.store.set_gmail_socks5_proxy(proxy)?;
        self.events.accounts_changed();
        Ok(())
    }

    pub fn gmail_socks5_proxy_for(&self, account: &Account) -> AppResult<Option<Socks5Proxy>> {
        if account.provider == Provider::Gmail {
            self.gmail_socks5_proxy()
        } else {
            Ok(None)
        }
    }

    pub fn resolve_credential(&self, account: &Account) -> AppResult<MailCredential> {
        let secret = self.credentials.get(&account.credential_ref)?;
        if account.provider != Provider::Gmail {
            return Ok(MailCredential::Password(secret));
        }
        let tokens: GoogleTokens = serde_json::from_str(&secret)
            .map_err(|_| AppError::Credential("保存的 Google token 无效，请重新登录".into()))?;
        let tokens = if tokens.access_token_is_valid() {
            tokens
        } else {
            let socks5_proxy = self.gmail_socks5_proxy_for(account)?;
            let refreshed = refresh_access_token(&tokens, socks5_proxy.as_ref())?;
            let serialized = serde_json::to_string(&refreshed).map_err(|error| {
                AppError::Credential(format!("无法保存刷新后的 Google token：{error}"))
            })?;
            self.credentials.put(&account.credential_ref, &serialized)?;
            refreshed
        };
        Ok(MailCredential::OAuthAccessToken(tokens.access_token))
    }

    pub fn synchronize(
        &self,
        account: &Account,
        credential: &MailCredential,
        client: &dyn MailboxClient,
    ) -> AppResult<SyncOutcome> {
        let socks5_proxy = self.gmail_socks5_proxy_for(account)?;
        let outcome = SyncProcessor::new(&self.store).synchronize(
            account,
            credential,
            client,
            socks5_proxy.as_ref(),
        )?;
        let _ = self
            .store
            .prune_notification_log(unix_timestamp() - 30 * 24 * 60 * 60);
        if let SyncOutcome::NewMail(events) = &outcome {
            for event in events {
                self.events.new_mail_detected(event.clone());
            }
        }
        Ok(outcome)
    }

    pub fn set_status(&self, account_id: Uuid, status: AccountStatus, detail: Option<String>) {
        if let Ok(mut statuses) = self.statuses.lock() {
            statuses.insert(
                account_id,
                RuntimeStatus {
                    status,
                    detail: detail.clone(),
                },
            );
        }
        self.events.account_status_changed(AccountStatusEvent {
            account_id,
            status,
            detail,
        });
    }

    pub fn finish_gmail_oauth(&self, flow_id: Uuid, result: AppResult<AccountView>) {
        match result {
            Ok(account) => self.events.gmail_oauth_finished(GmailOAuthFinishedEvent {
                flow_id,
                account: Some(account),
                error: None,
            }),
            Err(error) => self.events.gmail_oauth_finished(GmailOAuthFinishedEvent {
                flow_id,
                account: None,
                error: Some(error.to_string()),
            }),
        }
    }

    fn add_account(
        &self,
        provider: Provider,
        email: String,
        secret: String,
        preview_mode: PreviewMode,
    ) -> AppResult<AccountView> {
        let email = validate_email(&email)?;
        let now = unix_timestamp();
        let id = Uuid::new_v4();
        let account = Account {
            id,
            provider,
            email,
            inbox_name: crate::providers::default_inbox(provider).into(),
            credential_ref: format!("account/{id}"),
            enabled: true,
            preview_mode,
            created_at: now,
            updated_at: now,
        };
        self.credentials.put(&account.credential_ref, &secret)?;
        if let Err(error) = self.store.insert_account(&account) {
            let _ = self.credentials.delete(&account.credential_ref);
            return Err(error);
        }
        self.set_status(id, AccountStatus::Initializing, None);
        self.events.accounts_changed();
        self.to_view(&account)
    }

    fn to_view(&self, account: &Account) -> AppResult<AccountView> {
        let runtime = self
            .statuses
            .lock()
            .map_err(|_| AppError::System("账户状态锁定失败".into()))?
            .get(&account.id)
            .cloned();
        let status = if !account.enabled {
            AccountStatus::Paused
        } else {
            runtime
                .as_ref()
                .map(|status| status.status)
                .unwrap_or(AccountStatus::Initializing)
        };
        let state = self.store.get_sync_state(account.id)?;
        Ok(AccountView {
            id: account.id,
            provider: account.provider,
            email: account.email.clone(),
            enabled: account.enabled,
            preview_mode: account.preview_mode,
            status,
            status_detail: runtime.and_then(|value| value.detail),
            last_synced_at: state.map(|value| value.last_synced_at),
        })
    }
}

fn validate_email(value: &str) -> AppResult<String> {
    let email = value.trim();
    if email.is_empty() || !email.contains('@') || email.len() > 320 {
        return Err(AppError::Validation("请输入有效的邮箱地址".into()));
    }
    Ok(email.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{CredentialStore, MemoryCredentialStore};
    use crate::store::SqliteStore;

    #[test]
    fn password_account_uses_credential_store_and_not_sqlite_secret_columns() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let credentials = Arc::new(MemoryCredentialStore::default());
        let service =
            AccountService::new(store.clone(), credentials.clone(), Arc::new(NoopEventSink));

        let view = service
            .add_password_account(
                Provider::QqMail,
                "notice@qq.com".into(),
                "authorization-code".into(),
                PreviewMode::SenderOnly,
            )
            .unwrap();

        let account = store.get_account(view.id).unwrap();
        assert_eq!(
            credentials.get(&account.credential_ref).unwrap(),
            "authorization-code"
        );
        assert_eq!(view.preview_mode, PreviewMode::SenderOnly);
        assert!(!account.credential_ref.contains("authorization-code"));
    }

    #[test]
    fn gmail_rejects_password_flow() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let service = AccountService::new(
            store,
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(NoopEventSink),
        );

        let error = service
            .add_password_account(
                Provider::Gmail,
                "notice@gmail.com".into(),
                "password".into(),
                PreviewMode::CountOnly,
            )
            .unwrap_err();

        assert!(error.to_string().contains("OAuth"));
    }

    #[test]
    fn remove_account_deletes_its_credential_and_local_state() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let credentials = Arc::new(MemoryCredentialStore::default());
        let service =
            AccountService::new(store.clone(), credentials.clone(), Arc::new(NoopEventSink));
        let view = service
            .add_password_account(
                Provider::QqMail,
                "remove-me@qq.com".into(),
                "authorization-code".into(),
                PreviewMode::CountOnly,
            )
            .unwrap();
        let account = store.get_account(view.id).unwrap();

        service.remove_account(view.id).unwrap();

        assert!(matches!(
            store.get_account(view.id),
            Err(AppError::AccountNotFound)
        ));
        assert!(credentials.get(&account.credential_ref).is_err());
    }

    #[test]
    fn pause_state_is_persisted_and_can_be_resumed() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let service = AccountService::new(
            store,
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(NoopEventSink),
        );
        let account = service
            .add_password_account(
                Provider::IcloudMail,
                "notice@icloud.com".into(),
                "app-specific-password".into(),
                PreviewMode::CountOnly,
            )
            .unwrap();

        let until = unix_timestamp() + 60;
        service.set_pause_until(Some(until)).unwrap();

        assert_eq!(service.pause_until().unwrap(), Some(until));
        assert_eq!(
            service.list_views().unwrap()[0].status,
            AccountStatus::Paused
        );

        service.set_pause_until(None).unwrap();

        assert_eq!(service.pause_until().unwrap(), None);
        assert_eq!(
            service.list_views().unwrap()[0].status,
            AccountStatus::Initializing
        );
        assert_eq!(service.list_views().unwrap()[0].id, account.id);
    }

    #[test]
    fn gmail_socks5_proxy_is_never_returned_for_other_providers() {
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let service = AccountService::new(
            store,
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(NoopEventSink),
        );
        service
            .set_gmail_socks5_proxy(Some(Socks5Proxy {
                host: "127.0.0.1".into(),
                port: 7890,
            }))
            .unwrap();

        let gmail = Account {
            id: Uuid::new_v4(),
            provider: Provider::Gmail,
            email: "notice@gmail.com".into(),
            inbox_name: "INBOX".into(),
            credential_ref: "test/gmail".into(),
            enabled: true,
            preview_mode: PreviewMode::CountOnly,
            created_at: 1,
            updated_at: 1,
        };
        let qq = Account {
            provider: Provider::QqMail,
            email: "notice@qq.com".into(),
            credential_ref: "test/qq".into(),
            ..gmail.clone()
        };

        assert!(service.gmail_socks5_proxy_for(&gmail).unwrap().is_some());
        assert_eq!(service.gmail_socks5_proxy_for(&qq).unwrap(), None);
    }
}
