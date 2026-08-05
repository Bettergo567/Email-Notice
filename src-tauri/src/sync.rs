use crate::domain::{
    unix_timestamp, Account, ConnectionMode, MailboxSnapshot, NewMailEvent, PreviewMode,
    RemoteMessage, Socks5Proxy, SyncState,
};
use crate::error::AppResult;
use crate::providers::{MailCredential, MailboxClient};
use crate::store::SqliteStore;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SyncOutcome {
    BaselineEstablished,
    UidValidityReset,
    NoNewMail,
    NewMail(Vec<NewMailEvent>),
}

pub struct SyncProcessor<'a> {
    store: &'a SqliteStore,
}

impl<'a> SyncProcessor<'a> {
    pub fn new(store: &'a SqliteStore) -> Self {
        Self { store }
    }

    pub fn synchronize(
        &self,
        account: &Account,
        credential: &MailCredential,
        client: &dyn MailboxClient,
        socks5_proxy: Option<&Socks5Proxy>,
    ) -> AppResult<SyncOutcome> {
        let previous = self.store.get_sync_state(account.id)?;
        let delta = client.fetch_delta(
            account,
            credential,
            socks5_proxy,
            previous.as_ref().map(|state| state.last_seen_uid),
        )?;
        match previous {
            None => {
                self.store
                    .save_sync_state(&baseline(account.id, &delta.snapshot))?;
                Ok(SyncOutcome::BaselineEstablished)
            }
            Some(previous) if previous.uid_validity != delta.snapshot.uid_validity => {
                self.store
                    .save_sync_state(&baseline(account.id, &delta.snapshot))?;
                Ok(SyncOutcome::UidValidityReset)
            }
            Some(previous) => self.apply_delta(account, previous, delta.snapshot, delta.messages),
        }
    }

    fn apply_delta(
        &self,
        account: &Account,
        previous: SyncState,
        snapshot: MailboxSnapshot,
        mut messages: Vec<RemoteMessage>,
    ) -> AppResult<SyncOutcome> {
        messages.retain(|message| message.uid > previous.last_seen_uid);
        messages.sort_by_key(|message| message.uid);
        let next_uid = messages
            .last()
            .map(|message| message.uid)
            .unwrap_or_else(|| {
                previous
                    .last_seen_uid
                    .max(snapshot.uid_next.saturating_sub(1))
            });
        let state = SyncState {
            account_id: account.id,
            uid_validity: snapshot.uid_validity,
            last_seen_uid: next_uid,
            last_synced_at: unix_timestamp(),
            connection_mode: if snapshot.supports_idle {
                ConnectionMode::Idle
            } else {
                ConnectionMode::Polling
            },
        };
        let reserved = self.store.reserve_notifications_and_save_state(
            &state,
            &messages,
            state.last_synced_at,
        )?;
        if reserved.is_empty() {
            return Ok(SyncOutcome::NoNewMail);
        }
        Ok(SyncOutcome::NewMail(build_events(account, &reserved)))
    }
}

fn baseline(account_id: uuid::Uuid, snapshot: &MailboxSnapshot) -> SyncState {
    SyncState {
        account_id,
        uid_validity: snapshot.uid_validity,
        last_seen_uid: snapshot.uid_next.saturating_sub(1),
        last_synced_at: unix_timestamp(),
        connection_mode: if snapshot.supports_idle {
            ConnectionMode::Idle
        } else {
            ConnectionMode::Polling
        },
    }
}

fn build_events(account: &Account, messages: &[RemoteMessage]) -> Vec<NewMailEvent> {
    if messages.len() == 1 {
        let message = &messages[0];
        return vec![NewMailEvent {
            account_id: account.id,
            count: 1,
            title: format!("{} 有新邮件", provider_label(account.provider)),
            body: notification_body(account.preview_mode, message),
        }];
    }

    vec![NewMailEvent {
        account_id: account.id,
        count: messages.len(),
        title: format!(
            "{} 有 {} 封新邮件",
            provider_label(account.provider),
            messages.len()
        ),
        body: match account.preview_mode {
            PreviewMode::CountOnly => "打开应用查看账户状态".into(),
            PreviewMode::SenderOnly | PreviewMode::SenderAndSubject => {
                "多封邮件已合并为一条提醒".into()
            }
        },
    }]
}

fn notification_body(mode: PreviewMode, message: &RemoteMessage) -> String {
    match mode {
        PreviewMode::CountOnly => "收到 1 封新邮件".into(),
        PreviewMode::SenderOnly => message
            .sender
            .clone()
            .unwrap_or_else(|| "收到 1 封新邮件".into()),
        PreviewMode::SenderAndSubject => match (&message.sender, &message.subject) {
            (Some(sender), Some(subject)) => format!("来自 {}：{}", sender, subject),
            (Some(sender), None) => format!("来自 {}", sender),
            (None, Some(subject)) => subject.clone(),
            (None, None) => "收到 1 封新邮件".into(),
        },
    }
}

fn provider_label(provider: crate::domain::Provider) -> &'static str {
    match provider {
        crate::domain::Provider::Gmail => "Gmail",
        crate::domain::Provider::QqMail => "QQ 邮箱",
        crate::domain::Provider::IcloudMail => "iCloud Mail",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use uuid::Uuid;

    use super::*;
    use crate::domain::{Account, PreviewMode, Provider, Socks5Proxy};
    use crate::providers::{RemoteDelta, WaitResult};
    use crate::store::SqliteStore;

    struct FakeClient {
        responses: Mutex<Vec<RemoteDelta>>,
    }

    impl FakeClient {
        fn new(responses: Vec<RemoteDelta>) -> Self {
            Self {
                responses: Mutex::new(responses),
            }
        }
    }

    impl MailboxClient for FakeClient {
        fn fetch_delta(
            &self,
            _: &Account,
            _: &MailCredential,
            _: Option<&Socks5Proxy>,
            _: Option<u32>,
        ) -> AppResult<RemoteDelta> {
            Ok(self.responses.lock().unwrap().remove(0))
        }

        fn wait_for_change(
            &self,
            _: &Account,
            _: &MailCredential,
            _: Option<&Socks5Proxy>,
            _: Duration,
        ) -> AppResult<WaitResult> {
            Ok(WaitResult::Changed)
        }
    }

    fn account() -> Account {
        Account {
            id: Uuid::new_v4(),
            provider: Provider::QqMail,
            email: "notice@qq.com".into(),
            inbox_name: "INBOX".into(),
            credential_ref: "test".into(),
            enabled: true,
            preview_mode: PreviewMode::SenderAndSubject,
            created_at: 1,
            updated_at: 1,
        }
    }

    fn delta(uid_validity: u32, uid_next: u32, messages: Vec<RemoteMessage>) -> RemoteDelta {
        RemoteDelta {
            snapshot: MailboxSnapshot {
                uid_validity,
                uid_next,
                supports_idle: true,
            },
            messages,
        }
    }

    #[test]
    fn first_sync_establishes_baseline_without_alerting_old_mail() {
        let store = SqliteStore::in_memory().unwrap();
        let account = account();
        store.insert_account(&account).unwrap();
        let client = FakeClient::new(vec![delta(
            7,
            11,
            vec![RemoteMessage {
                uid: 10,
                sender: Some("old".into()),
                subject: None,
            }],
        )]);

        let outcome = SyncProcessor::new(&store)
            .synchronize(
                &account,
                &MailCredential::Password("credential".into()),
                &client,
                None,
            )
            .unwrap();

        assert_eq!(outcome, SyncOutcome::BaselineEstablished);
        assert_eq!(
            store
                .get_sync_state(account.id)
                .unwrap()
                .unwrap()
                .last_seen_uid,
            10
        );
    }

    #[test]
    fn new_mail_is_notified_once_across_repeated_syncs() {
        let store = SqliteStore::in_memory().unwrap();
        let account = account();
        store.insert_account(&account).unwrap();
        let mail = RemoteMessage {
            uid: 11,
            sender: Some("Alice".into()),
            subject: Some("会议提醒".into()),
        };
        let client = FakeClient::new(vec![
            delta(7, 11, vec![]),
            delta(7, 12, vec![mail.clone()]),
            delta(7, 12, vec![mail]),
        ]);
        let processor = SyncProcessor::new(&store);
        let credential = MailCredential::Password("credential".into());

        assert_eq!(
            processor
                .synchronize(&account, &credential, &client, None)
                .unwrap(),
            SyncOutcome::BaselineEstablished
        );
        let second = processor
            .synchronize(&account, &credential, &client, None)
            .unwrap();
        let third = processor
            .synchronize(&account, &credential, &client, None)
            .unwrap();

        match second {
            SyncOutcome::NewMail(events) => {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].body, "来自 Alice：会议提醒");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert_eq!(third, SyncOutcome::NoNewMail);
    }

    #[test]
    fn uidvalidity_reset_rebaselines_without_duplicate_alerts() {
        let store = SqliteStore::in_memory().unwrap();
        let account = account();
        store.insert_account(&account).unwrap();
        let client = FakeClient::new(vec![
            delta(7, 11, vec![]),
            delta(
                8,
                23,
                vec![RemoteMessage {
                    uid: 22,
                    sender: None,
                    subject: None,
                }],
            ),
        ]);
        let processor = SyncProcessor::new(&store);
        let credential = MailCredential::Password("credential".into());

        processor
            .synchronize(&account, &credential, &client, None)
            .unwrap();
        let result = processor
            .synchronize(&account, &credential, &client, None)
            .unwrap();

        assert_eq!(result, SyncOutcome::UidValidityReset);
        let state = store.get_sync_state(account.id).unwrap().unwrap();
        assert_eq!((state.uid_validity, state.last_seen_uid), (8, 22));
    }
}
