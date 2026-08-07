export type Provider = "gmail" | "qq_mail" | "icloud_mail";

export type PreviewMode = "count_only" | "sender_only" | "sender_and_subject";

export type AccountStatus =
  | "initializing"
  | "monitoring"
  | "reconnecting"
  | "needs_reauth"
  | "needs_credentials"
  | "paused"
  | "error";

export interface AccountView {
  id: string;
  provider: Provider;
  email: string;
  enabled: boolean;
  previewMode: PreviewMode;
  status: AccountStatus;
  statusDetail?: string;
  lastSyncedAt?: number;
}

export interface NewMailEvent {
  accountId: string;
  count: number;
  title: string;
  body: string;
}

export interface AccountStatusEvent {
  accountId: string;
  status: AccountStatus;
  detail?: string;
}

export interface GmailOAuthStart {
  flowId: string;
  authorizationUrl: string;
}

export interface GmailOAuthFinishedEvent {
  flowId: string;
  account?: AccountView;
  error?: string;
}

export interface Socks5Proxy {
  host: string;
  port: number;
}

export interface EmailNoticeApi {
  listAccounts(): Promise<AccountView[]>;
  addPasswordAccount(input: {
    provider: Exclude<Provider, "gmail">;
    email: string;
    secret: string;
    previewMode: PreviewMode;
  }): Promise<AccountView>;
  beginGmailOAuth(clientId: string, clientSecret: string, previewMode: PreviewMode): Promise<GmailOAuthStart>;
  setEnabled(accountId: string, enabled: boolean): Promise<AccountView>;
  updatePreview(accountId: string, previewMode: PreviewMode): Promise<AccountView>;
  removeAccount(accountId: string): Promise<void>;
  reconnectAccount(accountId: string): Promise<void>;
  getPauseUntil(): Promise<number | undefined>;
  pauseUntil(timestamp?: number): Promise<void>;
  getGmailSocks5Proxy(): Promise<Socks5Proxy | undefined>;
  setGmailSocks5Proxy(proxy?: Socks5Proxy): Promise<void>;
  listenNewMail(handler: (event: NewMailEvent) => void): Promise<() => void>;
  listenAccountStatus(handler: (event: AccountStatusEvent) => void): Promise<() => void>;
  listenAccountsChanged(handler: () => void): Promise<() => void>;
  listenGmailOAuthFinished(handler: (event: GmailOAuthFinishedEvent) => void): Promise<() => void>;
  openExternal(url: string): Promise<void>;
}
