use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    Emitter, Manager, State, WindowEvent,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

use crate::credentials::KeyringCredentialStore;
use crate::domain::{
    AccountStatusEvent, AccountView, GmailOAuthFinishedEvent, NewMailEvent, PreviewMode, Provider,
    Socks5Proxy,
};
use crate::error::AppResult;
use crate::oauth::{begin_google_oauth, GmailOAuthStart};
use crate::providers::ImapMailboxClient;
use crate::service::{AccountService, EventSink};
use crate::store::SqliteStore;
use crate::worker::MonitorSupervisor;

const TRAY_ICON: tauri::image::Image<'_> = tauri::include_image!("icons/tray.png");

pub struct AppState {
    service: Arc<AccountService>,
    supervisor: Arc<MonitorSupervisor>,
}

#[derive(Clone)]
struct TauriEventSink {
    app: tauri::AppHandle,
}

impl TauriEventSink {
    fn emit<T: serde::Serialize + Clone>(&self, topic: &str, payload: T) {
        let _ = self.app.emit(topic, payload);
    }
}

impl EventSink for TauriEventSink {
    fn account_status_changed(&self, event: AccountStatusEvent) {
        self.emit("account-status-changed", event);
    }

    fn accounts_changed(&self) {
        self.emit("accounts-changed", ());
    }

    fn new_mail_detected(&self, event: NewMailEvent) {
        self.emit("new-mail-detected", event);
    }

    fn gmail_oauth_finished(&self, event: GmailOAuthFinishedEvent) {
        self.emit("gmail-oauth-finished", event);
    }
}

#[tauri::command]
fn accounts_list(state: State<'_, AppState>) -> AppResult<Vec<AccountView>> {
    state.service.list_views()
}

#[tauri::command]
fn accounts_add_password(
    state: State<'_, AppState>,
    provider: Provider,
    email: String,
    secret: String,
    preview_mode: PreviewMode,
) -> AppResult<AccountView> {
    let view = state
        .service
        .add_password_account(provider, email, secret, preview_mode)?;
    state.supervisor.ensure_running(view.id);
    Ok(view)
}

#[tauri::command]
fn accounts_begin_gmail_oauth(
    state: State<'_, AppState>,
    client_id: String,
    client_secret: String,
    preview_mode: PreviewMode,
) -> AppResult<GmailOAuthStart> {
    let socks5_proxy = state.service.gmail_socks5_proxy()?;
    let (start, pending) =
        begin_google_oauth(client_id, client_secret, preview_mode, socks5_proxy)?;
    let service = state.service.clone();
    let supervisor = state.supervisor.clone();
    std::thread::spawn(move || {
        let flow_id = pending.flow_id;
        let preview_mode = pending.preview_mode;
        let result = (|| {
            let tokens = pending.await_tokens(Duration::from_secs(300))?;
            let email = pending.fetch_email(&tokens)?;
            service.add_gmail_account(email, tokens, preview_mode)
        })();
        if let Ok(account) = &result {
            supervisor.ensure_running(account.id);
        }
        service.finish_gmail_oauth(flow_id, result);
    });
    Ok(start)
}

#[tauri::command]
fn accounts_set_enabled(
    state: State<'_, AppState>,
    account_id: uuid::Uuid,
    enabled: bool,
) -> AppResult<AccountView> {
    let view = state.service.set_enabled(account_id, enabled)?;
    if enabled {
        state.supervisor.ensure_running(account_id);
    } else {
        state.supervisor.stop(account_id);
    }
    Ok(view)
}

#[tauri::command]
fn accounts_update_preview(
    state: State<'_, AppState>,
    account_id: uuid::Uuid,
    preview_mode: PreviewMode,
) -> AppResult<AccountView> {
    state.service.update_preview(account_id, preview_mode)
}

#[tauri::command]
fn accounts_remove(state: State<'_, AppState>, account_id: uuid::Uuid) -> AppResult<()> {
    state.supervisor.stop(account_id);
    state.service.remove_account(account_id)
}

#[tauri::command]
fn accounts_reconnect(state: State<'_, AppState>, account_id: uuid::Uuid) -> AppResult<()> {
    let account = state.service.get_account(account_id)?;
    if !account.enabled {
        return Err(crate::error::AppError::Validation(
            "请先启用该邮箱监听".into(),
        ));
    }
    state.supervisor.restart(account_id);
    Ok(())
}

#[tauri::command]
fn settings_set_pause_until(state: State<'_, AppState>, timestamp: Option<i64>) -> AppResult<()> {
    state.service.set_pause_until(timestamp)
}

#[tauri::command]
fn settings_get_pause_until(state: State<'_, AppState>) -> AppResult<Option<i64>> {
    state.service.pause_until()
}

#[tauri::command]
fn settings_set_gmail_socks5_proxy(
    state: State<'_, AppState>,
    proxy: Option<Socks5Proxy>,
) -> AppResult<()> {
    state.service.set_gmail_socks5_proxy(proxy)?;
    state.supervisor.restart_gmail_accounts();
    Ok(())
}

#[tauri::command]
fn settings_get_gmail_socks5_proxy(state: State<'_, AppState>) -> AppResult<Option<Socks5Proxy>> {
    state.service.gmail_socks5_proxy()
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--autostart"]),
        ))
        .setup(setup)
        .invoke_handler(tauri::generate_handler![
            accounts_list,
            accounts_add_password,
            accounts_begin_gmail_oauth,
            accounts_set_enabled,
            accounts_update_preview,
            accounts_remove,
            accounts_reconnect,
            settings_set_pause_until,
            settings_get_pause_until,
            settings_set_gmail_socks5_proxy,
            settings_get_gmail_socks5_proxy,
        ])
        .run(tauri::generate_context!())
        .expect("启动 Email Notice 失败");
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn Error>> {
    let data_dir = app.path().app_data_dir()?;
    std::fs::create_dir_all(&data_dir)?;
    let store = Arc::new(SqliteStore::open(data_dir.join("email-notice.sqlite3"))?);
    let events = Arc::new(TauriEventSink {
        app: app.handle().clone(),
    });
    let service = Arc::new(AccountService::new(
        store,
        Arc::new(KeyringCredentialStore),
        events,
    ));
    let supervisor = Arc::new(MonitorSupervisor::new(
        service.clone(),
        Arc::new(ImapMailboxClient),
    ));
    app.manage(AppState {
        service: service.clone(),
        supervisor: supervisor.clone(),
    });
    if app.autolaunch().is_enabled().ok() == Some(false) {
        let _ = app.autolaunch().enable();
    }
    install_tray(app)?;
    if let Some(window) = app.get_webview_window("main") {
        if std::env::args().any(|argument| argument == "--autostart") {
            let _ = window.hide();
        }
        let window_for_close = window.clone();
        window.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window_for_close.hide();
            }
        });
    }
    supervisor.start_enabled_accounts();
    Ok(())
}

fn install_tray(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "打开 Email Notice", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "暂停提醒 1 小时", true, None::<&str>)?;
    let resume = MenuItem::with_id(app, "resume", "恢复提醒", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &pause, &resume, &quit])?;
    TrayIconBuilder::with_id("email-notice")
        .icon(TRAY_ICON)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .tooltip("Email Notice")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "pause" => {
                let state = app.state::<AppState>();
                let _ = state
                    .service
                    .set_pause_until(Some(crate::domain::unix_timestamp() + 60 * 60));
            }
            "resume" => {
                let _ = app.state::<AppState>().service.set_pause_until(None);
            }
            "quit" => {
                app.state::<AppState>().supervisor.stop_all();
                app.exit(0);
            }
            _ => {}
        })
        .build(app)?;
    Ok(())
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}
