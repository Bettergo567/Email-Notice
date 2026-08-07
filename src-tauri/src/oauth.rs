use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::form_urlencoded;
use uuid::Uuid;

use crate::domain::{unix_timestamp, PreviewMode, Socks5Proxy};
use crate::error::{AppError, AppResult, OAuthRefreshErrorKind};

const GOOGLE_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GMAIL_PROFILE_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/profile";

#[derive(Clone, Deserialize, Serialize)]
pub struct GoogleTokens {
    pub client_id: String,
    pub client_secret: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
}

impl GoogleTokens {
    pub fn access_token_is_valid(&self) -> bool {
        self.expires_at > unix_timestamp() + 60
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GmailOAuthStart {
    pub flow_id: Uuid,
    pub authorization_url: String,
}

pub struct PendingGoogleOAuth {
    pub flow_id: Uuid,
    pub preview_mode: PreviewMode,
    listener: TcpListener,
    client_id: String,
    client_secret: String,
    state: String,
    code_verifier: String,
    redirect_uri: String,
    socks5_proxy: Option<Socks5Proxy>,
}

pub fn begin_google_oauth(
    client_id: String,
    client_secret: String,
    preview_mode: PreviewMode,
    socks5_proxy: Option<Socks5Proxy>,
) -> AppResult<(GmailOAuthStart, PendingGoogleOAuth)> {
    let client_id = client_id.trim().to_string();
    if client_id.is_empty() || !client_id.ends_with(".apps.googleusercontent.com") {
        return Err(AppError::Validation(
            "请输入有效的 Google OAuth Desktop Client ID".into(),
        ));
    }
    let client_secret = client_secret.trim().to_string();
    if client_secret.is_empty() {
        return Err(AppError::Validation(
            "请输入 Google OAuth Client Secret".into(),
        ));
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| AppError::OAuth(format!("无法创建本地 OAuth 回调端口：{error}")))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| AppError::OAuth(format!("无法配置 OAuth 回调端口：{error}")))?;
    let port = listener
        .local_addr()
        .map_err(|error| AppError::OAuth(error.to_string()))?
        .port();
    // Keep a dedicated callback path. The same URI is supplied to both Google
    // authorization endpoints, and the local handler accepts only this flow.
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth/callback");
    let state = random_token();
    // `random_token` is 96 characters. PKCE permits 43..=128 characters, so
    // concatenating two of them would produce an invalid 192-character verifier.
    let code_verifier = random_token();
    let mut digest = Sha256::new();
    digest.update(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(digest.finalize());
    let authorization_url = form_urlencoded::Serializer::new(format!("{GOOGLE_AUTHORIZE_URL}?"))
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "https://mail.google.com/ openid email")
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", &code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        .finish();
    let flow_id = Uuid::new_v4();
    let start = GmailOAuthStart {
        flow_id,
        authorization_url,
    };
    let pending = PendingGoogleOAuth {
        flow_id,
        preview_mode,
        listener,
        client_id,
        client_secret,
        state,
        code_verifier,
        redirect_uri,
        socks5_proxy,
    };
    Ok((start, pending))
}

impl PendingGoogleOAuth {
    pub fn await_tokens(&self, timeout: Duration) -> AppResult<GoogleTokens> {
        let code = wait_for_callback(&self.listener, &self.state, timeout)?;
        exchange_code(
            &self.client_id,
            &self.client_secret,
            &self.redirect_uri,
            &self.code_verifier,
            &code,
            self.socks5_proxy.as_ref(),
        )
    }

    pub fn fetch_email(&self, tokens: &GoogleTokens) -> AppResult<String> {
        fetch_gmail_email(&tokens.access_token, self.socks5_proxy.as_ref())
    }
}

pub fn refresh_access_token(
    tokens: &GoogleTokens,
    socks5_proxy: Option<&Socks5Proxy>,
) -> AppResult<GoogleTokens> {
    refresh_access_token_at(tokens, socks5_proxy, GOOGLE_TOKEN_URL)
}

fn refresh_access_token_at(
    tokens: &GoogleTokens,
    socks5_proxy: Option<&Socks5Proxy>,
    token_url: &str,
) -> AppResult<GoogleTokens> {
    let client = http_client(socks5_proxy).map_err(|error| AppError::OAuthRefresh {
        kind: OAuthRefreshErrorKind::Network,
        detail: format!("无法创建 Google token 网络客户端：{error}"),
    })?;
    let response = client
        .post(token_url)
        .form(&[
            ("client_id", tokens.client_id.as_str()),
            ("client_secret", tokens.client_secret.as_str()),
            ("refresh_token", tokens.refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .map_err(|error| refresh_network_error(error, socks5_proxy))?;
    let response: TokenResponse =
        ensure_google_refresh_success(response)?
            .json()
            .map_err(|error| AppError::OAuthRefresh {
                kind: OAuthRefreshErrorKind::InvalidResponse,
                detail: format!("Google token 服务返回了无法识别的响应：{error}"),
            })?;
    Ok(GoogleTokens {
        client_id: tokens.client_id.clone(),
        client_secret: tokens.client_secret.clone(),
        access_token: response.access_token,
        refresh_token: response
            .refresh_token
            .unwrap_or_else(|| tokens.refresh_token.clone()),
        expires_at: expiry(response.expires_in),
    })
}

fn refresh_network_error(error: reqwest::Error, socks5_proxy: Option<&Socks5Proxy>) -> AppError {
    let reason = if error.is_timeout() {
        "请求超时".to_string()
    } else if let Some(proxy) = socks5_proxy {
        format!(
            "无法通过 SOCKS5 代理 {}:{} 连接 Google token 服务",
            proxy.host, proxy.port
        )
    } else if error.is_connect() {
        "无法直连 Google token 服务".to_string()
    } else {
        "Google token 网络请求失败".to_string()
    };
    AppError::OAuthRefresh {
        kind: OAuthRefreshErrorKind::Network,
        detail: format!("{reason}：{}", error.without_url()),
    }
}

fn exchange_code(
    client_id: &str,
    client_secret: &str,
    redirect_uri: &str,
    code_verifier: &str,
    code: &str,
    socks5_proxy: Option<&Socks5Proxy>,
) -> AppResult<GoogleTokens> {
    let client = http_client(socks5_proxy)?;
    let response = client
        .post(GOOGLE_TOKEN_URL)
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code),
            ("code_verifier", code_verifier),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .map_err(|error| AppError::OAuth(format!("交换 Google 授权码失败：{error}")))?;
    let response: TokenResponse = ensure_google_success(response, "Google 拒绝授权")?
        .json()
        .map_err(|error| AppError::OAuth(format!("无法读取 Google token 响应：{error}")))?;
    let refresh_token = response.refresh_token.ok_or_else(|| {
        AppError::OAuth("Google 未返回 refresh token；请在账户授权页面重新授予访问权限".into())
    })?;
    Ok(GoogleTokens {
        client_id: client_id.to_string(),
        client_secret: client_secret.to_string(),
        access_token: response.access_token,
        refresh_token,
        expires_at: expiry(response.expires_in),
    })
}

fn fetch_gmail_email(access_token: &str, socks5_proxy: Option<&Socks5Proxy>) -> AppResult<String> {
    let client = http_client(socks5_proxy)?;
    let response = client
        .get(GMAIL_PROFILE_URL)
        .bearer_auth(access_token)
        .send()
        .map_err(|error| AppError::OAuth(format!("无法读取 Gmail 账户资料：{error}")))?;
    let profile: GmailProfile = ensure_google_success(response, "Google 拒绝读取 Gmail 账户资料")?
        .json()
        .map_err(|error| AppError::OAuth(format!("无法读取 Gmail 账户资料：{error}")))?;
    validate_email(&profile.email_address)
}

fn wait_for_callback(
    listener: &TcpListener,
    expected_state: &str,
    timeout: Duration,
) -> AppResult<String> {
    let started = Instant::now();
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => return process_callback_stream(&mut stream, expected_state),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if started.elapsed() >= timeout {
                    return Err(AppError::OAuth("等待浏览器授权超时，请重新开始".into()));
                }
                thread::sleep(Duration::from_millis(150));
            }
            Err(error) => return Err(AppError::OAuth(format!("接收 OAuth 回调失败：{error}"))),
        }
    }
}

fn process_callback_stream(stream: &mut TcpStream, expected_state: &str) -> AppResult<String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|error| AppError::OAuth(error.to_string()))?;
    let mut buffer = [0_u8; 8192];
    let count = stream
        .read(&mut buffer)
        .map_err(|error| AppError::OAuth(format!("读取 OAuth 回调失败：{error}")))?;
    let request = String::from_utf8_lossy(&buffer[..count]);
    let target = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| AppError::OAuth("OAuth 回调格式无效".into()))?;
    let result = parse_callback_target(target, expected_state);
    let response = if result.is_ok() {
        "授权已完成。你可以关闭此页面并返回 Email Notice。"
    } else {
        "授权未完成。请返回 Email Notice 查看错误并重试。"
    };
    let body = format!("<html><meta charset=\"utf-8\"><body><p>{response}</p></body></html>");
    let http = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(http.as_bytes());
    result
}

fn parse_callback_target(target: &str, expected_state: &str) -> AppResult<String> {
    let query = target
        .split_once('?')
        .map(|(_, query)| query)
        .unwrap_or_default();
    let values =
        form_urlencoded::parse(query.as_bytes()).collect::<std::collections::HashMap<_, _>>();
    if let Some(error) = values.get("error") {
        return Err(AppError::OAuth(format!("Google 授权被拒绝：{error}")));
    }
    let state = values
        .get("state")
        .ok_or_else(|| AppError::OAuth("OAuth 回调缺少 state".into()))?;
    if state != expected_state {
        return Err(AppError::OAuth("OAuth state 校验失败".into()));
    }
    values
        .get("code")
        .map(|code| code.to_string())
        .ok_or_else(|| AppError::OAuth("OAuth 回调缺少授权码".into()))
}

fn random_token() -> String {
    let mut value = String::new();
    for _ in 0..3 {
        value.push_str(&Uuid::new_v4().simple().to_string());
    }
    value
}

fn validate_email(value: &str) -> AppResult<String> {
    let email = value.trim();
    if email.is_empty() || !email.contains('@') || email.len() > 320 {
        return Err(AppError::Validation("请输入有效的邮箱地址".into()));
    }
    Ok(email.to_string())
}

fn expiry(expires_in: Option<i64>) -> i64 {
    unix_timestamp() + expires_in.unwrap_or(3600).max(60)
}

fn http_client(socks5_proxy: Option<&Socks5Proxy>) -> AppResult<reqwest::blocking::Client> {
    let mut builder = reqwest::blocking::Client::builder().timeout(Duration::from_secs(20));
    if let Some(socks5_proxy) = socks5_proxy {
        let proxy = reqwest::Proxy::all(socks5_proxy.socks5h_url())
            .map_err(|error| AppError::OAuth(format!("无法配置 SOCKS5 代理：{error}")))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|error| AppError::OAuth(format!("无法创建网络客户端：{error}")))
}

fn ensure_google_success(
    response: reqwest::blocking::Response,
    action: &str,
) -> AppResult<reqwest::blocking::Response> {
    if response.status().is_success() {
        return Ok(response);
    }

    let status = response.status();
    let body = response.text().unwrap_or_default();
    let detail = serde_json::from_str::<GoogleErrorResponse>(&body)
        .ok()
        .and_then(|error| match (error.error, error.error_description) {
            (Some(code), Some(description)) => Some(format!("{code}: {description}")),
            (Some(code), None) => Some(code),
            (None, Some(description)) => Some(description),
            (None, None) => None,
        })
        .unwrap_or_else(|| body.chars().take(500).collect());
    let detail = if detail.trim().is_empty() {
        "Google 未返回错误详情".to_string()
    } else {
        detail
    };
    Err(AppError::OAuth(format!(
        "{action}（HTTP {status}）：{detail}"
    )))
}

fn ensure_google_refresh_success(
    response: reqwest::blocking::Response,
) -> AppResult<reqwest::blocking::Response> {
    if response.status().is_success() {
        return Ok(response);
    }

    let status = response.status();
    let body = response.text().unwrap_or_default();
    let google_error = serde_json::from_str::<GoogleErrorResponse>(&body).ok();
    let code = google_error
        .as_ref()
        .and_then(|error| error.error.as_deref());
    let suffix = code.map(|code| format!("，{code}")).unwrap_or_default();
    let temporarily_unavailable = status.is_server_error()
        || status.as_u16() == 408
        || status.as_u16() == 429
        || matches!(code, Some("temporarily_unavailable" | "server_error"));
    let kind = if temporarily_unavailable {
        OAuthRefreshErrorKind::TemporarilyUnavailable
    } else {
        OAuthRefreshErrorKind::ReauthorizationRequired
    };
    let summary = if temporarily_unavailable {
        "Google token 服务暂时不可用"
    } else {
        "Google 拒绝刷新 token"
    };

    Err(AppError::OAuthRefresh {
        kind,
        detail: format!("{summary}（HTTP {}{suffix}）", status.as_u16()),
    })
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
}

#[derive(Deserialize)]
struct GoogleErrorResponse {
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GmailProfile {
    email_address: String,
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn expired_tokens() -> GoogleTokens {
        GoogleTokens {
            client_id: "desktop-client.apps.googleusercontent.com".into(),
            client_secret: "desktop-client-secret".into(),
            access_token: "expired-access-token".into(),
            refresh_token: "durable-refresh-token".into(),
            expires_at: unix_timestamp() - 1,
        }
    }

    fn expect_refresh_error(result: AppResult<GoogleTokens>) -> AppError {
        match result {
            Ok(_) => panic!("expected Google token refresh to fail"),
            Err(error) => error,
        }
    }

    fn token_server(response: String) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let count = stream.read(&mut buffer).unwrap();
                assert!(
                    count > 0,
                    "token request ended before its body was complete"
                );
                request.extend_from_slice(&buffer[..count]);
                let text = String::from_utf8_lossy(&request);
                let Some((headers, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or_default();
                if body.len() >= content_length {
                    break;
                }
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        (url, server)
    }

    #[test]
    fn oauth_url_uses_pkce_loopback_and_does_not_expose_client_secret() {
        let client_secret = "desktop-client-secret";
        let (start, pending) = begin_google_oauth(
            "desktop-client.apps.googleusercontent.com".into(),
            client_secret.into(),
            PreviewMode::CountOnly,
            None,
        )
        .unwrap();
        assert!(start.authorization_url.starts_with(GOOGLE_AUTHORIZE_URL));
        assert!(start
            .authorization_url
            .contains("code_challenge_method=S256"));
        assert!(start
            .authorization_url
            .contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A"));
        assert!(start.authorization_url.contains("oauth%2Fcallback"));
        assert!((43..=128).contains(&pending.code_verifier.len()));
        assert!(!start.authorization_url.contains(client_secret));
        assert_eq!(pending.client_secret, client_secret);
    }

    #[test]
    fn oauth_client_accepts_a_socks5h_proxy() {
        let proxy = Socks5Proxy {
            host: "127.0.0.1".into(),
            port: 7890,
        };

        assert_eq!(proxy.socks5h_url(), "socks5h://127.0.0.1:7890");
        http_client(Some(&proxy)).unwrap();
    }

    #[test]
    fn oauth_http_client_routes_requests_through_socks5h() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let proxy = Socks5Proxy {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
        };
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut greeting = [0_u8; 2];
            stream.read_exact(&mut greeting).unwrap();
            assert_eq!(greeting[0], 5);
            let mut methods = vec![0_u8; greeting[1] as usize];
            stream.read_exact(&mut methods).unwrap();
            assert!(methods.contains(&0));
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
            assert_eq!(host, b"gmail-proxy-test.invalid");
            assert_eq!(u16::from_be_bytes(port), 80);
            stream.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();

            let mut http_request = [0_u8; 4096];
            let count = stream.read(&mut http_request).unwrap();
            assert!(String::from_utf8_lossy(&http_request[..count]).starts_with("GET /health "));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
        });

        let response = http_client(Some(&proxy))
            .unwrap()
            .get("http://gmail-proxy-test.invalid/health")
            .send()
            .unwrap();
        assert_eq!(response.text().unwrap(), "ok");
        server.join().unwrap();
    }

    #[test]
    fn refreshes_an_expired_access_token_and_keeps_the_refresh_token() {
        let body = r#"{"access_token":"new-access-token","expires_in":3600,"token_type":"Bearer"}"#;
        let (url, server) = token_server(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));

        let refreshed = refresh_access_token_at(&expired_tokens(), None, &url).unwrap();
        let request = server.join().unwrap();

        assert_eq!(refreshed.access_token, "new-access-token");
        assert_eq!(refreshed.refresh_token, "durable-refresh-token");
        assert!(refreshed.expires_at > unix_timestamp() + 3500);
        assert!(request.starts_with("POST /token HTTP/1.1"));
        assert!(request.contains("grant_type=refresh_token"));
        assert!(request.contains("refresh_token=durable-refresh-token"));
    }

    #[test]
    fn classifies_invalid_grant_as_reauthorization_required() {
        let body = r#"{"error":"invalid_grant","error_description":"Token has expired"}"#;
        let response = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (url, server) = token_server(response);

        let error = expect_refresh_error(refresh_access_token_at(&expired_tokens(), None, &url));
        server.join().unwrap();

        assert!(matches!(
            error,
            AppError::OAuthRefresh {
                kind: OAuthRefreshErrorKind::ReauthorizationRequired,
                ref detail,
            } if detail.contains("HTTP 400") && detail.contains("invalid_grant")
        ));
    }

    #[test]
    fn classifies_google_server_errors_as_retryable() {
        let body = r#"{"error":"temporarily_unavailable"}"#;
        let response = format!(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (url, server) = token_server(response);

        let error = expect_refresh_error(refresh_access_token_at(&expired_tokens(), None, &url));
        server.join().unwrap();

        assert!(matches!(
            error,
            AppError::OAuthRefresh {
                kind: OAuthRefreshErrorKind::TemporarilyUnavailable,
                ref detail,
            } if detail.contains("HTTP 503")
        ));
    }

    #[test]
    fn classifies_an_unreachable_token_endpoint_as_a_network_error() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        drop(listener);

        let error = expect_refresh_error(refresh_access_token_at(&expired_tokens(), None, &url));

        assert!(matches!(
            error,
            AppError::OAuthRefresh {
                kind: OAuthRefreshErrorKind::Network,
                ref detail,
            } if detail.contains("无法直连 Google token 服务")
        ));
    }

    #[test]
    fn classifies_a_malformed_success_response_as_retryable() {
        let body = "not-json";
        let (url, server) = token_server(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));

        let error = expect_refresh_error(refresh_access_token_at(&expired_tokens(), None, &url));
        server.join().unwrap();

        assert!(matches!(
            error,
            AppError::OAuthRefresh {
                kind: OAuthRefreshErrorKind::InvalidResponse,
                ref detail,
            } if detail.contains("无法识别的响应")
        ));
        assert!(OAuthRefreshErrorKind::InvalidResponse.is_retryable());
    }

    #[test]
    fn callback_rejects_invalid_state() {
        let error =
            parse_callback_target("/oauth/callback?code=abc&state=wrong", "expected").unwrap_err();
        assert!(error.to_string().contains("state"));
    }

    #[test]
    fn callback_decodes_authorization_code() {
        let code =
            parse_callback_target("/oauth/callback?code=a%2Bb&state=expected", "expected").unwrap();
        assert_eq!(code, "a+b");
    }
}
