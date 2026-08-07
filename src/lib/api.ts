import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import type {
  AccountStatusEvent,
  AccountView,
  EmailNoticeApi,
  GmailOAuthFinishedEvent,
  GmailOAuthStart,
  NewMailEvent,
  PreviewMode,
  Provider,
  Socks5Proxy,
} from "../types";

function mapAccount(value: AccountView): AccountView {
  return value;
}

export const tauriApi: EmailNoticeApi = {
  async listAccounts() {
    const accounts = await invoke<AccountView[]>("accounts_list");
    return accounts.map(mapAccount);
  },
  async addPasswordAccount(input) {
    return invoke<AccountView>("accounts_add_password", {
      provider: input.provider,
      email: input.email,
      secret: input.secret,
      previewMode: input.previewMode,
    });
  },
  async beginGmailOAuth(clientId: string, clientSecret: string, previewMode: PreviewMode) {
    return invoke<GmailOAuthStart>("accounts_begin_gmail_oauth", {
      clientId,
      clientSecret,
      previewMode,
    });
  },
  async setEnabled(accountId: string, enabled: boolean) {
    return invoke<AccountView>("accounts_set_enabled", { accountId, enabled });
  },
  async updatePreview(accountId: string, previewMode: PreviewMode) {
    return invoke<AccountView>("accounts_update_preview", { accountId, previewMode });
  },
  async removeAccount(accountId: string) {
    await invoke("accounts_remove", { accountId });
  },
  async reconnectAccount(accountId: string) {
    await invoke("accounts_reconnect", { accountId });
  },
  async getPauseUntil() {
    const timestamp = await invoke<number | null>("settings_get_pause_until");
    return timestamp ?? undefined;
  },
  async pauseUntil(timestamp?: number) {
    await invoke("settings_set_pause_until", { timestamp: timestamp ?? null });
  },
  async getGmailSocks5Proxy() {
    const proxy = await invoke<Socks5Proxy | null>("settings_get_gmail_socks5_proxy");
    return proxy ?? undefined;
  },
  async setGmailSocks5Proxy(proxy?: Socks5Proxy) {
    await invoke("settings_set_gmail_socks5_proxy", { proxy: proxy ?? null });
  },
  async listenNewMail(handler) {
    const unlisten = await listen<NewMailEvent>("new-mail-detected", (event) => handler(event.payload));
    return unlisten;
  },
  async listenAccountStatus(handler) {
    const unlisten = await listen<AccountStatusEvent>("account-status-changed", (event) => handler(event.payload));
    return unlisten;
  },
  async listenAccountsChanged(handler) {
    const unlisten = await listen("accounts-changed", handler);
    return unlisten;
  },
  async listenGmailOAuthFinished(handler) {
    const unlisten = await listen<GmailOAuthFinishedEvent>("gmail-oauth-finished", (event) => handler(event.payload));
    return unlisten;
  },
  async openExternal(url: string) {
    await openUrl(url);
  },
};

export function providerLabel(provider: Provider): string {
  if (provider === "gmail") return "Gmail";
  if (provider === "qq_mail") return "QQ 邮箱";
  return "iCloud Mail";
}

export function providerWebmail(provider: Provider): string {
  if (provider === "gmail") return "https://mail.google.com/";
  if (provider === "qq_mail") return "https://mail.qq.com/";
  return "https://www.icloud.com/mail";
}
