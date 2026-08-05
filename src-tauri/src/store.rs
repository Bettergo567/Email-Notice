use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use uuid::Uuid;

use crate::domain::{
    Account, ConnectionMode, PreviewMode, Provider, RemoteMessage, Socks5Proxy, SyncState,
};
use crate::error::{AppError, AppResult};

const GMAIL_SOCKS5_PROXY_SETTING: &str = "gmail_socks5_proxy";

pub struct SqliteStore {
    connection: Mutex<Connection>,
}

impl SqliteStore {
    pub fn open(path: impl AsRef<Path>) -> AppResult<Self> {
        let connection = Connection::open(path)?;
        let store = Self {
            connection: Mutex::new(connection),
        };
        store.migrate()?;
        Ok(store)
    }

    #[cfg(test)]
    pub fn in_memory() -> AppResult<Self> {
        let connection = Connection::open_in_memory()?;
        let store = Self {
            connection: Mutex::new(connection),
        };
        store.migrate()?;
        Ok(store)
    }

    fn with_connection<T>(
        &self,
        operation: impl FnOnce(&Connection) -> AppResult<T>,
    ) -> AppResult<T> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| AppError::Storage("状态库锁定失败".into()))?;
        operation(&connection)
    }

    fn migrate(&self) -> AppResult<()> {
        self.with_connection(|connection| {
            connection.execute_batch(
                "
                PRAGMA foreign_keys = ON;
                CREATE TABLE IF NOT EXISTS accounts (
                  id TEXT PRIMARY KEY,
                  provider TEXT NOT NULL,
                  email TEXT NOT NULL,
                  inbox_name TEXT NOT NULL,
                  credential_ref TEXT NOT NULL,
                  enabled INTEGER NOT NULL DEFAULT 1,
                  preview_mode TEXT NOT NULL DEFAULT 'sender_and_subject',
                  created_at INTEGER NOT NULL,
                  updated_at INTEGER NOT NULL
                );
                CREATE UNIQUE INDEX IF NOT EXISTS accounts_provider_email_unique
                  ON accounts(provider, email);
                CREATE TABLE IF NOT EXISTS sync_states (
                  account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
                  uid_validity INTEGER NOT NULL,
                  last_seen_uid INTEGER NOT NULL,
                  last_synced_at INTEGER NOT NULL,
                  connection_mode TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS notification_log (
                  account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                  uid_validity INTEGER NOT NULL,
                  uid INTEGER NOT NULL,
                  notified_at INTEGER NOT NULL,
                  PRIMARY KEY (account_id, uid_validity, uid)
                );
                CREATE TABLE IF NOT EXISTS settings (
                  key TEXT PRIMARY KEY,
                  value TEXT NOT NULL
                );
                ",
            )?;
            Ok(())
        })
    }

    pub fn insert_account(&self, account: &Account) -> AppResult<()> {
        self.with_connection(|connection| {
            connection.execute(
                "INSERT INTO accounts (id, provider, email, inbox_name, credential_ref, enabled, preview_mode, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    account.id.to_string(),
                    account.provider.as_str(),
                    account.email,
                    account.inbox_name,
                    account.credential_ref,
                    if account.enabled { 1_i64 } else { 0_i64 },
                    account.preview_mode.as_str(),
                    account.created_at,
                    account.updated_at,
                ],
            )?;
            Ok(())
        })
    }

    pub fn list_accounts(&self) -> AppResult<Vec<Account>> {
        self.with_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT id, provider, email, inbox_name, credential_ref, enabled, preview_mode, created_at, updated_at
                 FROM accounts ORDER BY created_at ASC",
            )?;
            let accounts = statement
                .query_map([], account_from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(accounts)
        })
    }

    pub fn get_account(&self, id: Uuid) -> AppResult<Account> {
        self.with_connection(|connection| {
            connection
                .query_row(
                    "SELECT id, provider, email, inbox_name, credential_ref, enabled, preview_mode, created_at, updated_at
                     FROM accounts WHERE id = ?1",
                    [id.to_string()],
                    account_from_row,
                )
                .optional()?
                .ok_or(AppError::AccountNotFound)
        })
    }

    pub fn set_enabled(&self, id: Uuid, enabled: bool, updated_at: i64) -> AppResult<Account> {
        self.with_connection(|connection| {
            let changed = connection.execute(
                "UPDATE accounts SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
                params![
                    id.to_string(),
                    if enabled { 1_i64 } else { 0_i64 },
                    updated_at
                ],
            )?;
            if changed == 0 {
                return Err(AppError::AccountNotFound);
            }
            self.get_account_from_connection(connection, id)
        })
    }

    pub fn set_preview_mode(
        &self,
        id: Uuid,
        preview_mode: PreviewMode,
        updated_at: i64,
    ) -> AppResult<Account> {
        self.with_connection(|connection| {
            let changed = connection.execute(
                "UPDATE accounts SET preview_mode = ?2, updated_at = ?3 WHERE id = ?1",
                params![id.to_string(), preview_mode.as_str(), updated_at],
            )?;
            if changed == 0 {
                return Err(AppError::AccountNotFound);
            }
            self.get_account_from_connection(connection, id)
        })
    }

    pub fn delete_account(&self, id: Uuid) -> AppResult<()> {
        self.with_connection(|connection| {
            let changed =
                connection.execute("DELETE FROM accounts WHERE id = ?1", [id.to_string()])?;
            if changed == 0 {
                return Err(AppError::AccountNotFound);
            }
            Ok(())
        })
    }

    pub fn get_sync_state(&self, account_id: Uuid) -> AppResult<Option<SyncState>> {
        self.with_connection(|connection| {
            connection
                .query_row(
                    "SELECT account_id, uid_validity, last_seen_uid, last_synced_at, connection_mode
                     FROM sync_states WHERE account_id = ?1",
                    [account_id.to_string()],
                    sync_state_from_row,
                )
                .optional()
                .map_err(Into::into)
        })
    }

    pub fn save_sync_state(&self, state: &SyncState) -> AppResult<()> {
        self.with_connection(|connection| save_sync_state(connection, state))
    }

    pub fn reserve_notifications_and_save_state(
        &self,
        state: &SyncState,
        messages: &[RemoteMessage],
        notified_at: i64,
    ) -> AppResult<Vec<RemoteMessage>> {
        self.with_connection(|connection| {
            let transaction = connection.unchecked_transaction()?;
            let reserved = reserve_notifications(&transaction, state, messages, notified_at)?;
            transaction.commit()?;
            Ok(reserved)
        })
    }

    pub fn get_pause_until(&self) -> AppResult<Option<i64>> {
        self.with_connection(|connection| {
            let value = connection
                .query_row(
                    "SELECT value FROM settings WHERE key = 'pause_until'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            value
                .map(|raw| {
                    raw.parse::<i64>()
                        .map_err(|_| AppError::Storage("暂停设置损坏".into()))
                })
                .transpose()
        })
    }

    pub fn set_pause_until(&self, timestamp: Option<i64>) -> AppResult<()> {
        self.with_connection(|connection| {
            match timestamp {
                Some(value) => {
                    connection.execute(
                        "INSERT INTO settings (key, value) VALUES ('pause_until', ?1)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        [value.to_string()],
                    )?;
                }
                None => {
                    connection.execute("DELETE FROM settings WHERE key = 'pause_until'", [])?;
                }
            }
            Ok(())
        })
    }

    pub fn get_gmail_socks5_proxy(&self) -> AppResult<Option<Socks5Proxy>> {
        self.with_connection(|connection| {
            let value = connection
                .query_row(
                    "SELECT value FROM settings WHERE key = ?1",
                    [GMAIL_SOCKS5_PROXY_SETTING],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            value
                .map(|raw| {
                    serde_json::from_str::<Socks5Proxy>(&raw)
                        .map_err(|_| AppError::Storage("Gmail SOCKS5 代理设置损坏".into()))?
                        .normalized()
                        .map_err(|_| AppError::Storage("Gmail SOCKS5 代理设置损坏".into()))
                })
                .transpose()
        })
    }

    pub fn set_gmail_socks5_proxy(&self, proxy: Option<Socks5Proxy>) -> AppResult<()> {
        let serialized = proxy
            .map(Socks5Proxy::normalized)
            .transpose()?
            .map(|proxy| {
                serde_json::to_string(&proxy).map_err(|error| {
                    AppError::Storage(format!("无法保存 Gmail SOCKS5 代理设置：{error}"))
                })
            })
            .transpose()?;
        self.with_connection(|connection| {
            match serialized.as_deref() {
                Some(value) => {
                    connection.execute(
                        "INSERT INTO settings (key, value) VALUES (?1, ?2)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![GMAIL_SOCKS5_PROXY_SETTING, value],
                    )?;
                }
                None => {
                    connection.execute(
                        "DELETE FROM settings WHERE key = ?1",
                        [GMAIL_SOCKS5_PROXY_SETTING],
                    )?;
                }
            }
            Ok(())
        })
    }

    pub fn prune_notification_log(&self, older_than: i64) -> AppResult<usize> {
        self.with_connection(|connection| {
            connection
                .execute(
                    "DELETE FROM notification_log WHERE notified_at < ?1",
                    [older_than],
                )
                .map_err(Into::into)
        })
    }

    fn get_account_from_connection(&self, connection: &Connection, id: Uuid) -> AppResult<Account> {
        connection
            .query_row(
                "SELECT id, provider, email, inbox_name, credential_ref, enabled, preview_mode, created_at, updated_at
                 FROM accounts WHERE id = ?1",
                [id.to_string()],
                account_from_row,
            )
            .optional()?
            .ok_or(AppError::AccountNotFound)
    }
}

fn account_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Account> {
    let id: String = row.get(0)?;
    let provider: String = row.get(1)?;
    let preview_mode: String = row.get(6)?;
    Ok(Account {
        id: Uuid::parse_str(&id).map_err(|_| rusqlite::Error::InvalidQuery)?,
        provider: Provider::try_from(provider.as_str())
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        email: row.get(2)?,
        inbox_name: row.get(3)?,
        credential_ref: row.get(4)?,
        enabled: row.get::<_, i64>(5)? != 0,
        preview_mode: PreviewMode::try_from(preview_mode.as_str())
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn sync_state_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SyncState> {
    let account_id: String = row.get(0)?;
    let connection_mode: String = row.get(4)?;
    Ok(SyncState {
        account_id: Uuid::parse_str(&account_id).map_err(|_| rusqlite::Error::InvalidQuery)?,
        uid_validity: row.get(1)?,
        last_seen_uid: row.get(2)?,
        last_synced_at: row.get(3)?,
        connection_mode: ConnectionMode::try_from(connection_mode.as_str())
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
    })
}

fn save_sync_state(connection: &Connection, state: &SyncState) -> AppResult<()> {
    connection.execute(
        "INSERT INTO sync_states (account_id, uid_validity, last_seen_uid, last_synced_at, connection_mode)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(account_id) DO UPDATE SET
           uid_validity = excluded.uid_validity,
           last_seen_uid = excluded.last_seen_uid,
           last_synced_at = excluded.last_synced_at,
           connection_mode = excluded.connection_mode",
        params![
            state.account_id.to_string(),
            state.uid_validity,
            state.last_seen_uid,
            state.last_synced_at,
            state.connection_mode.as_str(),
        ],
    )?;
    Ok(())
}

fn reserve_notifications(
    transaction: &Transaction<'_>,
    state: &SyncState,
    messages: &[RemoteMessage],
    notified_at: i64,
) -> AppResult<Vec<RemoteMessage>> {
    let mut reserved = Vec::new();
    for message in messages {
        let changed = transaction.execute(
            "INSERT OR IGNORE INTO notification_log (account_id, uid_validity, uid, notified_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                state.account_id.to_string(),
                state.uid_validity,
                message.uid,
                notified_at
            ],
        )?;
        if changed > 0 {
            reserved.push(message.clone());
        }
    }
    save_sync_state(transaction, state)?;
    Ok(reserved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        unix_timestamp, Account, ConnectionMode, PreviewMode, Provider, Socks5Proxy,
    };

    fn account() -> Account {
        Account {
            id: Uuid::new_v4(),
            provider: Provider::QqMail,
            email: "notice@qq.com".into(),
            inbox_name: "INBOX".into(),
            credential_ref: "credential/test".into(),
            enabled: true,
            preview_mode: PreviewMode::SenderAndSubject,
            created_at: unix_timestamp(),
            updated_at: unix_timestamp(),
        }
    }

    #[test]
    fn notification_reservation_is_idempotent_and_advances_cursor() {
        let store = SqliteStore::in_memory().unwrap();
        let account = account();
        store.insert_account(&account).unwrap();
        let state = SyncState {
            account_id: account.id,
            uid_validity: 101,
            last_seen_uid: 12,
            last_synced_at: 99,
            connection_mode: ConnectionMode::Idle,
        };
        let messages = vec![
            RemoteMessage {
                uid: 11,
                sender: Some("old".into()),
                subject: None,
            },
            RemoteMessage {
                uid: 12,
                sender: Some("new".into()),
                subject: Some("subject".into()),
            },
        ];

        let first = store
            .reserve_notifications_and_save_state(&state, &messages, 100)
            .unwrap();
        let second = store
            .reserve_notifications_and_save_state(&state, &messages, 101)
            .unwrap();

        assert_eq!(first.len(), 2);
        assert!(second.is_empty());
        assert_eq!(store.get_sync_state(account.id).unwrap(), Some(state));
    }

    #[test]
    fn notification_log_prunes_expired_deduplication_keys() {
        let store = SqliteStore::in_memory().unwrap();
        let account = account();
        store.insert_account(&account).unwrap();
        let state = SyncState {
            account_id: account.id,
            uid_validity: 101,
            last_seen_uid: 13,
            last_synced_at: 10,
            connection_mode: ConnectionMode::Idle,
        };
        let messages = vec![RemoteMessage {
            uid: 13,
            sender: None,
            subject: None,
        }];

        store
            .reserve_notifications_and_save_state(&state, &messages, 10)
            .unwrap();

        assert_eq!(store.prune_notification_log(11).unwrap(), 1);
    }

    #[test]
    fn gmail_socks5_proxy_is_persisted_and_can_be_cleared() {
        let store = SqliteStore::in_memory().unwrap();
        let proxy = Socks5Proxy {
            host: "127.0.0.1".into(),
            port: 7890,
        };

        store.set_gmail_socks5_proxy(Some(proxy.clone())).unwrap();
        assert_eq!(store.get_gmail_socks5_proxy().unwrap(), Some(proxy));

        store.set_gmail_socks5_proxy(None).unwrap();
        assert_eq!(store.get_gmail_socks5_proxy().unwrap(), None);
    }
}
