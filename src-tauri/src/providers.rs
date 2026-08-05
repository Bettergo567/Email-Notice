use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use rustls_connector::{RustlsConnector, TlsStream};

use crate::domain::{Account, MailboxSnapshot, Provider, RemoteMessage};
use crate::error::AppError;
use crate::error::AppResult;

pub enum MailCredential {
    Password(String),
    OAuthAccessToken(String),
}

pub trait MailboxClient: Send + Sync {
    fn fetch_delta(
        &self,
        account: &Account,
        credential: &MailCredential,
        after_uid: Option<u32>,
    ) -> AppResult<RemoteDelta>;

    fn wait_for_change(
        &self,
        account: &Account,
        credential: &MailCredential,
        timeout: Duration,
    ) -> AppResult<WaitResult>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteDelta {
    pub snapshot: MailboxSnapshot,
    pub messages: Vec<RemoteMessage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitResult {
    Changed,
    TimedOut,
    PollingRequired,
}

#[derive(Default)]
pub struct ImapMailboxClient;

type ImapSession = imap::Session<TimeoutTlsStream>;

impl MailboxClient for ImapMailboxClient {
    fn fetch_delta(
        &self,
        account: &Account,
        credential: &MailCredential,
        after_uid: Option<u32>,
    ) -> AppResult<RemoteDelta> {
        let mut session = open_session(account, credential)?;
        let mailbox = session.select(&account.inbox_name).map_err(mail_error)?;
        let snapshot = mailbox_snapshot(
            &mailbox,
            session.capabilities().map_err(mail_error)?.has_str("IDLE"),
        )?;

        let Some(after_uid) = after_uid else {
            let _ = session.logout();
            return Ok(RemoteDelta {
                snapshot,
                messages: Vec::new(),
            });
        };

        let start = after_uid.saturating_add(1);
        let range = format!("{}:*", start);
        let fetches = session
            .uid_fetch(range, "(UID BODY.PEEK[HEADER.FIELDS (FROM SUBJECT)])")
            .map_err(mail_error)?;
        let mut messages = fetches
            .iter()
            .filter_map(|fetch| {
                let uid = fetch.uid?;
                let (sender, subject) = parse_headers(fetch.header().unwrap_or_default());
                Some(RemoteMessage {
                    uid,
                    sender,
                    subject,
                })
            })
            .collect::<Vec<_>>();
        messages.sort_by_key(|message| message.uid);
        let _ = session.logout();

        Ok(RemoteDelta { snapshot, messages })
    }

    fn wait_for_change(
        &self,
        account: &Account,
        credential: &MailCredential,
        timeout: Duration,
    ) -> AppResult<WaitResult> {
        let mut session = open_session(account, credential)?;
        session.select(&account.inbox_name).map_err(mail_error)?;
        if !session.capabilities().map_err(mail_error)?.has_str("IDLE") {
            let _ = session.logout();
            return Ok(WaitResult::PollingRequired);
        }

        let result = session
            .idle()
            .map_err(mail_error)?
            .wait_with_timeout(timeout)
            .map_err(mail_error)?;
        let _ = session.logout();
        match result {
            imap::extensions::idle::WaitOutcome::MailboxChanged => Ok(WaitResult::Changed),
            imap::extensions::idle::WaitOutcome::TimedOut => Ok(WaitResult::TimedOut),
        }
    }
}

pub fn default_inbox(_: Provider) -> &'static str {
    "INBOX"
}

fn open_session(account: &Account, credential: &MailCredential) -> AppResult<ImapSession> {
    let config = imap_config(account.provider);
    let tcp = TcpStream::connect((config.host, config.port)).map_err(mail_error)?;
    let tls = RustlsConnector::new_with_native_certs().map_err(mail_error)?;
    let stream = tls.connect(config.host, tcp).map_err(mail_error)?;
    let mut client = imap::Client::new(TimeoutTlsStream(stream));
    client.read_greeting().map_err(mail_error)?;
    match credential {
        MailCredential::Password(secret) => client
            .login(&account.email, secret)
            .map_err(|(error, _)| mail_error(error)),
        MailCredential::OAuthAccessToken(access_token) => {
            let authenticator = XOAuth2 {
                email: account.email.clone(),
                access_token: access_token.clone(),
            };
            client
                .authenticate("XOAUTH2", &authenticator)
                .map_err(|(error, _)| mail_error(error))
        }
    }
}

struct ImapConfig {
    host: &'static str,
    port: u16,
}

fn imap_config(provider: Provider) -> ImapConfig {
    match provider {
        Provider::Gmail => ImapConfig {
            host: "imap.gmail.com",
            port: 993,
        },
        Provider::QqMail => ImapConfig {
            host: "imap.qq.com",
            port: 993,
        },
        Provider::IcloudMail => ImapConfig {
            host: "imap.mail.me.com",
            port: 993,
        },
    }
}

struct XOAuth2 {
    email: String,
    access_token: String,
}

impl imap::Authenticator for XOAuth2 {
    type Response = String;

    fn process(&self, _: &[u8]) -> Self::Response {
        format!(
            "user={}\x01auth=Bearer {}\x01\x01",
            self.email, self.access_token
        )
    }
}

fn mailbox_snapshot(
    mailbox: &imap::types::Mailbox,
    supports_idle: bool,
) -> AppResult<MailboxSnapshot> {
    let uid_validity = mailbox
        .uid_validity
        .ok_or_else(|| AppError::Mail("服务端未提供 UIDVALIDITY，无法安全同步".into()))?;
    let uid_next = mailbox
        .uid_next
        .ok_or_else(|| AppError::Mail("服务端未提供 UIDNEXT，无法建立同步基线".into()))?;
    Ok(MailboxSnapshot {
        uid_validity,
        uid_next,
        supports_idle,
    })
}

fn parse_headers(bytes: &[u8]) -> (Option<String>, Option<String>) {
    let text = String::from_utf8_lossy(bytes);
    let mut headers: Vec<(String, String)> = Vec::new();
    for raw_line in text.lines() {
        if raw_line.starts_with(' ') || raw_line.starts_with('\t') {
            if let Some((_, value)) = headers.last_mut() {
                value.push(' ');
                value.push_str(raw_line.trim());
            }
            continue;
        }
        let Some((name, value)) = raw_line.split_once(':') else {
            continue;
        };
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    let find = |name: &str| {
        headers
            .iter()
            .find(|(header, _)| header == name)
            .map(|(_, value)| value.clone())
            .filter(|value| !value.is_empty())
    };
    (find("from"), find("subject"))
}

fn mail_error(error: impl std::fmt::Display) -> AppError {
    AppError::Mail(error.to_string())
}

struct TimeoutTlsStream(TlsStream<TcpStream>);

impl Read for TimeoutTlsStream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buffer)
    }
}

impl Write for TimeoutTlsStream {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0.write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl imap::extensions::idle::SetReadTimeout for TimeoutTlsStream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> imap::Result<()> {
        TcpStream::set_read_timeout(self.0.get_mut(), timeout).map_err(imap::Error::Io)
    }
}

#[cfg(test)]
mod tests {
    use imap::Authenticator;

    use super::{imap_config, parse_headers, Provider, XOAuth2};

    #[test]
    fn parses_folded_from_and_subject_without_body() {
        let (from, subject) = parse_headers(
            b"From: Alice <alice@example.test>\r\nSubject: Meeting\r\n tomorrow\r\n\r\n",
        );
        assert_eq!(from.as_deref(), Some("Alice <alice@example.test>"));
        assert_eq!(subject.as_deref(), Some("Meeting tomorrow"));
    }

    #[test]
    fn uses_the_official_imap_endpoints_for_each_provider() {
        let gmail = imap_config(Provider::Gmail);
        let qq = imap_config(Provider::QqMail);
        let icloud = imap_config(Provider::IcloudMail);

        assert_eq!((gmail.host, gmail.port), ("imap.gmail.com", 993));
        assert_eq!((qq.host, qq.port), ("imap.qq.com", 993));
        assert_eq!((icloud.host, icloud.port), ("imap.mail.me.com", 993));
    }

    #[test]
    fn gmail_xoauth2_payload_uses_sasl_control_characters() {
        let auth = XOAuth2 {
            email: "notice@gmail.com".into(),
            access_token: "access-token".into(),
        };

        assert_eq!(
            auth.process(&[]),
            "user=notice@gmail.com\x01auth=Bearer access-token\x01\x01"
        );
    }
}
