use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use rustls_connector::{RustlsConnector, TlsStream};

use crate::domain::{Account, MailboxSnapshot, Provider, RemoteMessage, Socks5Proxy};
use crate::error::AppError;
use crate::error::AppResult;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(20);

pub enum MailCredential {
    Password(String),
    OAuthAccessToken(String),
}

pub trait MailboxClient: Send + Sync {
    fn fetch_delta(
        &self,
        account: &Account,
        credential: &MailCredential,
        socks5_proxy: Option<&Socks5Proxy>,
        after_uid: Option<u32>,
    ) -> AppResult<RemoteDelta>;

    fn wait_for_change(
        &self,
        account: &Account,
        credential: &MailCredential,
        socks5_proxy: Option<&Socks5Proxy>,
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
        socks5_proxy: Option<&Socks5Proxy>,
        after_uid: Option<u32>,
    ) -> AppResult<RemoteDelta> {
        let mut session = open_session(account, credential, socks5_proxy)?;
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
        socks5_proxy: Option<&Socks5Proxy>,
        timeout: Duration,
    ) -> AppResult<WaitResult> {
        let mut session = open_session(account, credential, socks5_proxy)?;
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

fn open_session(
    account: &Account,
    credential: &MailCredential,
    socks5_proxy: Option<&Socks5Proxy>,
) -> AppResult<ImapSession> {
    let config = imap_config(account.provider);
    let tcp = connect_tcp(&config, socks5_proxy)?;
    let tls = RustlsConnector::new_with_native_certs().map_err(mail_error)?;
    let stream = tls.connect(config.host, tcp).map_err(|error| {
        AppError::Mail(format!(
            "与 {}:{} 的 TLS 握手失败：{error}",
            config.host, config.port
        ))
    })?;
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

fn connect_tcp(config: &ImapConfig, socks5_proxy: Option<&Socks5Proxy>) -> AppResult<TcpStream> {
    match socks5_proxy {
        Some(proxy) => connect_through_socks5(proxy, config),
        None => {
            let stream = connect_with_timeout(config.host, config.port).map_err(|error| {
                AppError::Mail(format!("无法直连 {}:{}：{error}", config.host, config.port))
            })?;
            configure_stream(&stream)?;
            Ok(stream)
        }
    }
}

fn connect_through_socks5(proxy: &Socks5Proxy, config: &ImapConfig) -> AppResult<TcpStream> {
    let mut stream = connect_with_timeout(&proxy.host, proxy.port).map_err(|error| {
        AppError::Mail(format!(
            "无法连接 SOCKS5 代理 {}:{}：{error}",
            proxy.host, proxy.port
        ))
    })?;
    configure_stream(&stream)?;

    stream
        .write_all(&[5, 1, 0])
        .map_err(|error| socks5_error(proxy, "发送握手", error))?;
    let mut greeting = [0_u8; 2];
    stream
        .read_exact(&mut greeting)
        .map_err(|error| socks5_error(proxy, "读取握手", error))?;
    if greeting != [5, 0] {
        return Err(AppError::Mail(format!(
            "SOCKS5 代理 {}:{} 不支持无密码连接",
            proxy.host, proxy.port
        )));
    }

    let host = config.host.as_bytes();
    let host_length =
        u8::try_from(host.len()).map_err(|_| AppError::Mail("IMAP 服务器主机名过长".into()))?;
    let mut request = Vec::with_capacity(host.len() + 7);
    request.extend_from_slice(&[5, 1, 0, 3, host_length]);
    request.extend_from_slice(host);
    request.extend_from_slice(&config.port.to_be_bytes());
    stream
        .write_all(&request)
        .map_err(|error| socks5_error(proxy, "发送连接请求", error))?;

    let mut response = [0_u8; 4];
    stream
        .read_exact(&mut response)
        .map_err(|error| socks5_error(proxy, "读取连接响应", error))?;
    if response[0] != 5 || response[2] != 0 {
        return Err(AppError::Mail(format!(
            "SOCKS5 代理 {}:{} 返回了无效响应",
            proxy.host, proxy.port
        )));
    }
    if response[1] != 0 {
        return Err(AppError::Mail(format!(
            "SOCKS5 代理 {}:{} 无法连接 {}:{}：{}",
            proxy.host,
            proxy.port,
            config.host,
            config.port,
            socks5_status(response[1])
        )));
    }
    discard_socks5_bound_address(&mut stream, response[3])
        .map_err(|error| socks5_error(proxy, "读取绑定地址", error))?;
    Ok(stream)
}

fn connect_with_timeout(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let addresses = (host, port).to_socket_addrs()?;
    let mut last_error = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "未解析到可用地址")))
}

fn configure_stream(stream: &TcpStream) -> AppResult<()> {
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|error| AppError::Mail(format!("无法设置 IMAP 读取超时：{error}")))?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|error| AppError::Mail(format!("无法设置 IMAP 写入超时：{error}")))?;
    Ok(())
}

fn discard_socks5_bound_address(stream: &mut TcpStream, address_type: u8) -> std::io::Result<()> {
    let address_length = match address_type {
        1 => 4,
        3 => {
            let mut length = [0_u8; 1];
            stream.read_exact(&mut length)?;
            usize::from(length[0])
        }
        4 => 16,
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "不支持的 SOCKS5 地址类型",
            ))
        }
    };
    let mut remainder = vec![0_u8; address_length + 2];
    stream.read_exact(&mut remainder)
}

fn socks5_error(proxy: &Socks5Proxy, action: &str, error: std::io::Error) -> AppError {
    AppError::Mail(format!(
        "SOCKS5 代理 {}:{} {action}失败：{error}",
        proxy.host, proxy.port
    ))
}

fn socks5_status(status: u8) -> &'static str {
    match status {
        1 => "代理服务器内部错误",
        2 => "代理规则拒绝连接",
        3 => "网络不可达",
        4 => "主机不可达",
        5 => "目标拒绝连接",
        6 => "连接超时",
        7 => "代理不支持该命令",
        8 => "代理不支持该地址类型",
        _ => "未知错误",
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
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use imap::Authenticator;

    use super::{
        connect_tcp, imap_config, parse_headers, ImapConfig, Provider, Socks5Proxy, XOAuth2,
        IO_TIMEOUT,
    };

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

    #[test]
    fn socks5_connection_forwards_the_gmail_hostname_to_the_proxy() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let proxy = Socks5Proxy {
            host: "127.0.0.1".into(),
            port: proxy_port,
        };
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut greeting = [0_u8; 3];
            stream.read_exact(&mut greeting).unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            stream.write_all(&[5, 0]).unwrap();

            let mut request = [0_u8; 4];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(request, [5, 1, 0, 3]);
            let mut length = [0_u8; 1];
            stream.read_exact(&mut length).unwrap();
            let mut host = vec![0_u8; length[0] as usize];
            stream.read_exact(&mut host).unwrap();
            let mut port = [0_u8; 2];
            stream.read_exact(&mut port).unwrap();
            assert_eq!(host, b"imap.gmail.com");
            assert_eq!(u16::from_be_bytes(port), 993);

            stream.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
        });

        let stream = connect_tcp(
            &ImapConfig {
                host: "imap.gmail.com",
                port: 993,
            },
            Some(&proxy),
        )
        .unwrap();
        assert_eq!(stream.read_timeout().unwrap(), Some(IO_TIMEOUT));
        assert_eq!(stream.write_timeout().unwrap(), Some(IO_TIMEOUT));
        drop(stream);
        server.join().unwrap();
    }

    #[test]
    fn reports_a_socks5_target_refusal_with_proxy_context() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let proxy = Socks5Proxy {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
        };
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut greeting = [0_u8; 3];
            stream.read_exact(&mut greeting).unwrap();
            stream.write_all(&[5, 0]).unwrap();

            let mut request = [0_u8; 4];
            stream.read_exact(&mut request).unwrap();
            let mut length = [0_u8; 1];
            stream.read_exact(&mut length).unwrap();
            let mut remainder = vec![0_u8; usize::from(length[0]) + 2];
            stream.read_exact(&mut remainder).unwrap();
            stream.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
        });

        let error = connect_tcp(
            &ImapConfig {
                host: "imap.gmail.com",
                port: 993,
            },
            Some(&proxy),
        )
        .unwrap_err();

        assert!(error.to_string().contains("SOCKS5 代理 127.0.0.1"));
        assert!(error.to_string().contains("目标拒绝连接"));
        server.join().unwrap();
    }
}
