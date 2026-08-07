use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use uuid::Uuid;

use crate::domain::{AccountStatus, Provider};
use crate::error::{AppError, OAuthRefreshErrorKind};
use crate::providers::{MailboxClient, WaitResult};
use crate::service::AccountService;

const POLL_INTERVAL: Duration = Duration::from_secs(60);
const IDLE_WINDOW: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(300);

pub struct MonitorSupervisor {
    service: Arc<AccountService>,
    client: Arc<dyn MailboxClient>,
    workers: Arc<Mutex<HashMap<Uuid, Arc<AtomicBool>>>>,
}

impl MonitorSupervisor {
    pub fn new(service: Arc<AccountService>, client: Arc<dyn MailboxClient>) -> Self {
        Self {
            service,
            client,
            workers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn start_enabled_accounts(&self) {
        if let Ok(accounts) = self.service.list_accounts() {
            for account in accounts.into_iter().filter(|account| account.enabled) {
                self.ensure_running(account.id);
            }
        }
    }

    pub fn ensure_running(&self, account_id: Uuid) {
        let Ok(account) = self.service.get_account(account_id) else {
            return;
        };
        if !account.enabled {
            self.stop(account_id);
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        {
            let Ok(mut workers) = self.workers.lock() else {
                return;
            };
            if workers.contains_key(&account_id) {
                return;
            }
            workers.insert(account_id, stop.clone());
        }
        let service = self.service.clone();
        let client = self.client.clone();
        let workers = self.workers.clone();
        thread::spawn(move || {
            run_worker(account_id, stop.clone(), service, client);
            if let Ok(mut workers) = workers.lock() {
                if workers
                    .get(&account_id)
                    .is_some_and(|registered| Arc::ptr_eq(registered, &stop))
                {
                    workers.remove(&account_id);
                }
            }
        });
    }

    pub fn stop(&self, account_id: Uuid) {
        if let Ok(mut workers) = self.workers.lock() {
            if let Some(stop) = workers.remove(&account_id) {
                stop.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn stop_all(&self) {
        if let Ok(mut workers) = self.workers.lock() {
            for stop in workers.values() {
                stop.store(true, Ordering::SeqCst);
            }
            workers.clear();
        }
    }

    pub fn restart_gmail_accounts(&self) {
        let Ok(accounts) = self.service.list_accounts() else {
            return;
        };
        for account in accounts
            .into_iter()
            .filter(|account| account.enabled && account.provider == Provider::Gmail)
        {
            self.stop(account.id);
            self.ensure_running(account.id);
        }
    }
}

fn run_worker(
    account_id: Uuid,
    stop: Arc<AtomicBool>,
    service: Arc<AccountService>,
    client: Arc<dyn MailboxClient>,
) {
    let mut backoff = Duration::from_secs(2);
    while !stop.load(Ordering::SeqCst) {
        if service.is_paused().unwrap_or(false) {
            service.set_status(account_id, AccountStatus::Paused, None);
            wait_or_stop(&stop, Duration::from_secs(1));
            continue;
        }

        let account = match service.get_account(account_id) {
            Ok(account) if account.enabled => account,
            _ => break,
        };
        service.set_status(account_id, AccountStatus::Reconnecting, None);
        let credential = match service.resolve_credential(&account) {
            Ok(credential) => credential,
            Err(AppError::OAuthRefresh { kind, detail }) if kind.is_retryable() => {
                service.set_status(
                    account_id,
                    AccountStatus::Reconnecting,
                    Some(format!("{detail}，正在重试")),
                );
                wait_or_stop(&stop, backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
            Err(error)
                if account.provider == Provider::Gmail && needs_gmail_reauthorization(&error) =>
            {
                service.set_status(
                    account_id,
                    AccountStatus::NeedsReauth,
                    Some(gmail_reauthorization_detail(&error)),
                );
                wait_or_stop(&stop, Duration::from_secs(30));
                continue;
            }
            Err(error) if account.provider == Provider::Gmail => {
                service.set_status(
                    account_id,
                    AccountStatus::Error,
                    Some(format!("Gmail 本地配置或凭证处理失败：{error}")),
                );
                wait_or_stop(&stop, Duration::from_secs(30));
                continue;
            }
            Err(_) => {
                service.set_status(
                    account_id,
                    AccountStatus::NeedsCredentials,
                    Some("请更新授权凭证".into()),
                );
                wait_or_stop(&stop, Duration::from_secs(30));
                continue;
            }
        };

        match service.synchronize(&account, &credential, client.as_ref()) {
            Ok(_) => {
                service.set_status(account_id, AccountStatus::Monitoring, None);
                backoff = Duration::from_secs(2);
                let mode = service
                    .store()
                    .get_sync_state(account_id)
                    .ok()
                    .flatten()
                    .map(|state| state.connection_mode);
                let result = match mode {
                    Some(crate::domain::ConnectionMode::Idle) => {
                        service.gmail_socks5_proxy_for(&account).and_then(|proxy| {
                            client.wait_for_change(
                                &account,
                                &credential,
                                proxy.as_ref(),
                                IDLE_WINDOW,
                            )
                        })
                    }
                    _ => {
                        wait_or_stop(&stop, POLL_INTERVAL);
                        Ok(WaitResult::PollingRequired)
                    }
                };
                if result.is_err() {
                    service.set_status(
                        account_id,
                        AccountStatus::Reconnecting,
                        Some("连接中断，正在重试".into()),
                    );
                    wait_or_stop(&stop, backoff);
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
            Err(error) => {
                if is_authentication_failure(&error) {
                    let status = if account.provider == Provider::Gmail {
                        AccountStatus::NeedsReauth
                    } else {
                        AccountStatus::NeedsCredentials
                    };
                    service.set_status(account_id, status, Some("邮箱服务拒绝了当前凭证".into()));
                    break;
                }
                service.set_status(
                    account_id,
                    AccountStatus::Reconnecting,
                    Some("连接失败，正在重试".into()),
                );
                wait_or_stop(&stop, backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

fn is_authentication_failure(error: &AppError) -> bool {
    if matches!(error, AppError::Credential(_) | AppError::OAuth(_)) {
        return true;
    }
    let message = error.to_string().to_ascii_lowercase();
    [
        "authenticationfailed",
        "authentication failed",
        "invalid credentials",
        "login failed",
        "auth failed",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn needs_gmail_reauthorization(error: &AppError) -> bool {
    matches!(
        error,
        AppError::Credential(_)
            | AppError::OAuthRefresh {
                kind: OAuthRefreshErrorKind::ReauthorizationRequired,
                ..
            }
    )
}

fn gmail_reauthorization_detail(error: &AppError) -> String {
    match error {
        AppError::OAuthRefresh { detail, .. } => format!("{detail}，请重新登录"),
        _ => "Google 授权凭证不可用，请重新登录".into(),
    }
}

fn wait_or_stop(stop: &AtomicBool, duration: Duration) {
    let slice = Duration::from_millis(200);
    let mut waited = Duration::ZERO;
    while waited < duration && !stop.load(Ordering::SeqCst) {
        let remaining = duration.saturating_sub(waited);
        let current = remaining.min(slice);
        thread::sleep(current);
        waited += current;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use super::{is_authentication_failure, needs_gmail_reauthorization, wait_or_stop};
    use crate::error::{AppError, OAuthRefreshErrorKind};

    #[test]
    fn stopped_worker_does_not_wait_for_full_interval() {
        let stop = AtomicBool::new(true);
        let started = std::time::Instant::now();
        wait_or_stop(&stop, Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn detects_mail_server_authentication_failures() {
        assert!(is_authentication_failure(&AppError::Mail(
            "NO [AUTHENTICATIONFAILED] Invalid credentials".into()
        )));
        assert!(!is_authentication_failure(&AppError::Mail(
            "connection reset by peer".into()
        )));
    }

    #[test]
    fn distinguishes_gmail_token_network_failures_from_reauthorization_failures() {
        assert!(needs_gmail_reauthorization(&AppError::Credential(
            "钥匙串中没有 token".into()
        )));
        assert!(needs_gmail_reauthorization(&AppError::OAuthRefresh {
            kind: OAuthRefreshErrorKind::ReauthorizationRequired,
            detail: "Google 拒绝刷新 token（HTTP 400，invalid_grant）".into(),
        }));
        assert!(!needs_gmail_reauthorization(&AppError::OAuthRefresh {
            kind: OAuthRefreshErrorKind::Network,
            detail: "无法直连 Google token 服务".into(),
        }));
    }
}
