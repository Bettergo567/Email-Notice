import { useCallback, useEffect, useMemo, useState } from "react";
import { providerLabel, providerWebmail, tauriApi } from "./lib/api";
import { showNewMailNotification } from "./lib/notification";
import type {
  AccountStatusEvent,
  AccountView,
  EmailNoticeApi,
  GmailOAuthFinishedEvent,
  PreviewMode,
  Provider,
  Socks5Proxy,
} from "./types";

type AppProps = {
  api?: EmailNoticeApi;
  notify?: typeof showNewMailNotification;
};

const previewLabels: Record<PreviewMode, string> = {
  count_only: "仅显示数量",
  sender_only: "显示发件人",
  sender_and_subject: "显示发件人和主题",
};

function statusLabel(account: AccountView): string {
  if (account.status === "monitoring") return "正在监听";
  if (account.status === "reconnecting") return "正在重连";
  if (account.status === "needs_reauth") return "需要重新登录";
  if (account.status === "needs_credentials") return "需要更新授权凭证";
  if (account.status === "paused") return "已暂停";
  if (account.status === "error") return "连接异常";
  return "正在初始化";
}

function mergeStatus(accounts: AccountView[], event: AccountStatusEvent): AccountView[] {
  return accounts.map((account) =>
    account.id === event.accountId
      ? { ...account, status: event.status, statusDetail: event.detail }
      : account,
  );
}

export default function App({ api = tauriApi, notify = showNewMailNotification }: AppProps) {
  const [accounts, setAccounts] = useState<AccountView[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string>();
  const [isAddOpen, setAddOpen] = useState(false);
  const [isNetworkSettingsOpen, setNetworkSettingsOpen] = useState(false);
  const [pausedUntil, setPausedUntil] = useState<number>();
  const [gmailSocks5Proxy, setGmailSocks5Proxy] = useState<Socks5Proxy>();
  const [accountPendingRemoval, setAccountPendingRemoval] = useState<AccountView>();
  const [removing, setRemoving] = useState(false);
  const [removalError, setRemovalError] = useState<string>();

  const refreshAccounts = useCallback(async () => {
    try {
      const [next, pauseUntil, socks5Proxy] = await Promise.all([
        api.listAccounts(),
        api.getPauseUntil(),
        api.getGmailSocks5Proxy(),
      ]);
      setAccounts(next);
      setPausedUntil(pauseUntil);
      setGmailSocks5Proxy(socks5Proxy);
      setError(undefined);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "无法读取账户状态");
    } finally {
      setLoading(false);
    }
  }, [api]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const registerListener = (registration: Promise<() => void>) => {
      void registration
        .then((unlisten) => {
          if (disposed) {
            unlisten();
            return;
          }
          unlisteners.push(unlisten);
        })
        .catch((reason) => {
          if (!disposed) {
            setError(reason instanceof Error ? reason.message : "无法订阅应用事件");
          }
        });
    };

    void refreshAccounts();
    registerListener(api.listenNewMail((event) => {
      void notify(event).catch((reason) => {
        if (!disposed) {
          setError(reason instanceof Error ? reason.message : "无法显示系统通知");
        }
      });
    }));
    registerListener(api.listenAccountStatus((event) => {
      if (!disposed) setAccounts((current) => mergeStatus(current, event));
    }));
    registerListener(api.listenAccountsChanged(() => {
      if (!disposed) void refreshAccounts();
    }));

    return () => {
      disposed = true;
      unlisteners.forEach((unlisten) => unlisten());
    };
  }, [api, notify, refreshAccounts]);

  const activeCount = useMemo(
    () => accounts.filter((account) => account.enabled && account.status === "monitoring").length,
    [accounts],
  );

  async function changeEnabled(account: AccountView, enabled: boolean) {
    try {
      const updated = await api.setEnabled(account.id, enabled);
      setAccounts((current) => current.map((item) => (item.id === updated.id ? updated : item)));
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "无法更新账户状态");
    }
  }

  async function changePreview(account: AccountView, previewMode: PreviewMode) {
    try {
      const updated = await api.updatePreview(account.id, previewMode);
      setAccounts((current) => current.map((item) => (item.id === updated.id ? updated : item)));
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "无法更新通知预览");
    }
  }

  async function reconnectAccount(account: AccountView) {
    setAccounts((current) => current.map((item) =>
      item.id === account.id
        ? { ...item, status: "initializing", statusDetail: undefined }
        : item,
    ));
    try {
      await api.reconnectAccount(account.id);
    } catch (reason) {
      setAccounts((current) => current.map((item) =>
        item.id === account.id ? account : item,
      ));
      setError(reason instanceof Error ? reason.message : "无法重连邮箱");
    }
  }

  function requestRemoveAccount(account: AccountView) {
    setRemovalError(undefined);
    setAccountPendingRemoval(account);
  }

  async function removeAccount() {
    const account = accountPendingRemoval;
    if (!account || removing) return;
    setRemoving(true);
    try {
      await api.removeAccount(account.id);
      setAccounts((current) => current.filter((item) => item.id !== account.id));
      setAccountPendingRemoval(undefined);
    } catch (reason) {
      setRemovalError(reason instanceof Error ? reason.message : "无法移除账户");
    } finally {
      setRemoving(false);
    }
  }

  async function togglePause() {
    try {
      const now = Math.floor(Date.now() / 1_000);
      if (pausedUntil && pausedUntil > now) {
        await api.pauseUntil(undefined);
        setPausedUntil(undefined);
      } else {
        const until = now + 60 * 60;
        await api.pauseUntil(until);
        setPausedUntil(until);
      }
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "无法更新暂停设置");
    }
  }

  return (
    <main className="app-shell">
      <header className="app-header">
        <div>
          <p className="eyebrow">LOCAL-ONLY MAIL ALERTS</p>
          <h1>Email Notice</h1>
          <p className="subtitle">{activeCount} 个账户正在监听；邮件正文和附件不会保存到本机数据库。</p>
        </div>
        <div className="header-actions">
          <button className="secondary" type="button" onClick={() => setNetworkSettingsOpen(true)}>Gmail 网络设置</button>
          <button className="secondary" type="button" onClick={() => void togglePause()}>
            {pausedUntil && pausedUntil > Math.floor(Date.now() / 1_000) ? "恢复提醒" : "暂停 1 小时"}
          </button>
          <button className="primary" type="button" onClick={() => setAddOpen(true)}>添加邮箱</button>
        </div>
      </header>

      {error ? <p className="alert" role="alert">{error}</p> : null}
      {pausedUntil && pausedUntil > Math.floor(Date.now() / 1_000) ? <p className="notice">所有提醒已暂停至 {new Date(pausedUntil * 1_000).toLocaleTimeString()}。</p> : null}

      <section aria-label="已绑定邮箱" className="accounts-section">
        {loading ? <p className="empty-state">正在读取账户…</p> : null}
        {!loading && accounts.length === 0 ? (
          <div className="empty-state large">
            <h2>还没有绑定邮箱</h2>
            <p>添加 Gmail、QQ 邮箱或 iCloud Mail 后，应用会从当前收件箱建立基线，不会通知历史邮件。</p>
            <button className="primary" type="button" onClick={() => setAddOpen(true)}>添加第一个邮箱</button>
          </div>
        ) : null}
        {accounts.map((account) => (
          <article key={account.id} className="account-card">
            <div className="account-main">
              <div className="provider-icon" aria-hidden="true">{providerLabel(account.provider).slice(0, 1)}</div>
              <div>
                <p className="provider-name">{providerLabel(account.provider)}</p>
                <h2>{account.email}</h2>
                <p className={"status status-" + account.status}>{statusLabel(account)}{account.statusDetail ? " · " + account.statusDetail : ""}</p>
              </div>
            </div>
            <div className="account-controls">
              <label>
                通知预览
                <select
                  aria-label={account.email + " 通知预览"}
                  value={account.previewMode}
                  onChange={(event) => void changePreview(account, event.target.value as PreviewMode)}
                >
                  {Object.entries(previewLabels).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
                </select>
              </label>
              <label className="switch-label">
                <input
                  aria-label={account.email + " 启用监听"}
                  type="checkbox"
                  checked={account.enabled}
                  onChange={(event) => void changeEnabled(account, event.target.checked)}
                />
                <span>{account.enabled ? "已启用" : "已停用"}</span>
              </label>
              {account.provider === "gmail" && account.enabled && (account.status === "reconnecting" || account.status === "error") ? (
                <button className="text-button" type="button" onClick={() => void reconnectAccount(account)}>立即重连</button>
              ) : null}
              <button className="text-button" type="button" onClick={() => void api.openExternal(providerWebmail(account.provider))}>打开网页邮箱</button>
              <button className="text-button danger" type="button" onClick={() => requestRemoveAccount(account)}>移除</button>
            </div>
          </article>
        ))}
      </section>

      {isAddOpen ? <AddAccountDialog api={api} onClose={() => setAddOpen(false)} onAdded={refreshAccounts} /> : null}
      {isNetworkSettingsOpen ? (
        <GmailNetworkSettingsDialog
          api={api}
          proxy={gmailSocks5Proxy}
          onClose={() => setNetworkSettingsOpen(false)}
          onSaved={refreshAccounts}
        />
      ) : null}
      {accountPendingRemoval ? (
        <RemoveAccountDialog
          account={accountPendingRemoval}
          busy={removing}
          error={removalError}
          onCancel={() => setAccountPendingRemoval(undefined)}
          onConfirm={() => void removeAccount()}
        />
      ) : null}
    </main>
  );
}

type GmailNetworkSettingsDialogProps = {
  api: EmailNoticeApi;
  proxy?: Socks5Proxy;
  onClose: () => void;
  onSaved: () => Promise<void>;
};

function GmailNetworkSettingsDialog({ api, proxy, onClose, onSaved }: GmailNetworkSettingsDialogProps) {
  const [enabled, setEnabled] = useState(Boolean(proxy));
  const [host, setHost] = useState(proxy?.host ?? "127.0.0.1");
  const [port, setPort] = useState(proxy ? String(proxy.port) : "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();

  async function submit(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    setError(undefined);
    setBusy(true);
    try {
      let nextProxy: Socks5Proxy | undefined;
      if (enabled) {
        const normalizedHost = host.trim();
        const parsedPort = Number(port);
        if (!normalizedHost) throw new Error("请输入 SOCKS5 代理主机。");
        if (!Number.isInteger(parsedPort) || parsedPort < 1 || parsedPort > 65_535) {
          throw new Error("SOCKS5 代理端口必须在 1 到 65535 之间。");
        }
        nextProxy = { host: normalizedHost, port: parsedPort };
      }
      await api.setGmailSocks5Proxy(nextProxy);
      await onSaved();
      onClose();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "无法保存 Gmail 网络设置");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="dialog-backdrop" role="presentation">
      <section className="dialog" role="dialog" aria-modal="true" aria-labelledby="gmail-network-settings-title">
        <div className="dialog-heading">
          <div>
            <p className="eyebrow">GMAIL CONNECTION</p>
            <h2 id="gmail-network-settings-title">Gmail 网络设置</h2>
          </div>
          <button className="icon-button" type="button" aria-label="关闭" onClick={onClose} disabled={busy}>×</button>
        </div>
        <form onSubmit={(event) => void submit(event)}>
          <p className="help-text">启用后，只有 Gmail 的 IMAP 监听、token 刷新和账户资料读取会经过本地 SOCKS5 代理；QQ 邮箱与 iCloud Mail 始终保持直连。系统浏览器中的 Google 登录仍使用浏览器自己的代理设置。</p>
          <label className="switch-label">
            <input
              aria-label="启用 Gmail SOCKS5 代理"
              type="checkbox"
              checked={enabled}
              onChange={(event) => setEnabled(event.target.checked)}
              disabled={busy}
            />
            <span>通过本地 SOCKS5 代理连接 Gmail</span>
          </label>
          <label>
            代理主机
            <input
              aria-label="SOCKS5 代理主机"
              value={host}
              onChange={(event) => setHost(event.target.value)}
              placeholder="127.0.0.1"
              disabled={!enabled || busy}
            />
          </label>
          <label>
            代理端口
            <input
              aria-label="SOCKS5 代理端口"
              type="number"
              inputMode="numeric"
              min="1"
              max="65535"
              value={port}
              onChange={(event) => setPort(event.target.value)}
              placeholder="7890"
              disabled={!enabled || busy}
            />
          </label>
          <p className="help-text">当前仅支持无需用户名和密码的本地 SOCKS5 服务，例如 <code>127.0.0.1:7890</code>。保存后会立即重连已启用的 Gmail 账户。</p>
          {error ? <p className="alert" role="alert">{error}</p> : null}
          <div className="dialog-actions">
            <button className="secondary" type="button" onClick={onClose} disabled={busy}>取消</button>
            <button className="primary" type="submit" disabled={busy}>{busy ? "正在保存…" : "保存并重连 Gmail"}</button>
          </div>
        </form>
      </section>
    </div>
  );
}

type RemoveAccountDialogProps = {
  account: AccountView;
  busy: boolean;
  error?: string;
  onCancel: () => void;
  onConfirm: () => void;
};

function RemoveAccountDialog({ account, busy, error, onCancel, onConfirm }: RemoveAccountDialogProps) {
  return (
    <div className="dialog-backdrop" role="presentation">
      <section className="dialog" role="alertdialog" aria-modal="true" aria-labelledby="remove-account-title">
        <p className="eyebrow">REMOVE ACCOUNT</p>
        <h2 id="remove-account-title">移除邮箱？</h2>
        <p className="help-text">将移除 {account.email}，并删除本机保存的授权凭证和同步状态。此操作不会删除邮箱中的邮件。</p>
        {error ? <p className="alert" role="alert">{error}</p> : null}
        <div className="dialog-actions">
          <button className="secondary" type="button" onClick={onCancel} disabled={busy}>取消</button>
          <button className="danger-button" type="button" onClick={onConfirm} disabled={busy}>{busy ? "正在移除…" : "移除邮箱"}</button>
        </div>
      </section>
    </div>
  );
}

type AddAccountDialogProps = {
  api: EmailNoticeApi;
  onClose: () => void;
  onAdded: () => Promise<void>;
};

function AddAccountDialog({ api, onClose, onAdded }: AddAccountDialogProps) {
  const [provider, setProvider] = useState<Provider>("gmail");
  const [email, setEmail] = useState("");
  const [secret, setSecret] = useState("");
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [previewMode, setPreviewMode] = useState<PreviewMode>("sender_and_subject");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [oauthFlowId, setOauthFlowId] = useState<string>();

  useEffect(() => {
    if (!oauthFlowId) return;
    let unlisten: (() => void) | undefined;
    void api.listenGmailOAuthFinished(async (event: GmailOAuthFinishedEvent) => {
      if (event.flowId !== oauthFlowId) return;
      setBusy(false);
      if (event.error) {
        setError(event.error);
        return;
      }
      await onAdded();
      onClose();
    }).then((value) => { unlisten = value; });
    return () => unlisten?.();
  }, [api, oauthFlowId, onAdded, onClose]);

  async function submit(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(undefined);
    setBusy(true);
    try {
      if (provider === "gmail") {
        if (!clientId.trim() || !clientSecret.trim()) {
          throw new Error("请输入 Google OAuth Desktop Client ID 和 Client Secret。");
        }
        const flow = await api.beginGmailOAuth(clientId.trim(), clientSecret.trim(), previewMode);
        setOauthFlowId(flow.flowId);
        await api.openExternal(flow.authorizationUrl);
        return;
      }
      if (!email.trim() || !secret.trim()) throw new Error("请输入邮箱地址和授权凭证。");
      await api.addPasswordAccount({
        provider,
        email: email.trim(),
        secret: secret.trim(),
        previewMode,
      });
      await onAdded();
      onClose();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "无法添加邮箱");
      setBusy(false);
    }
  }

  return (
    <div className="dialog-backdrop" role="presentation">
      <section className="dialog" role="dialog" aria-modal="true" aria-labelledby="add-account-title">
        <div className="dialog-heading">
          <div>
            <p className="eyebrow">ACCOUNT SETUP</p>
            <h2 id="add-account-title">添加邮箱</h2>
          </div>
          <button className="icon-button" type="button" aria-label="关闭" onClick={onClose}>×</button>
        </div>
        <form onSubmit={(event) => void submit(event)}>
          <label>
            邮箱类型
            <select value={provider} onChange={(event) => setProvider(event.target.value as Provider)} disabled={busy}>
              <option value="gmail">Gmail</option>
              <option value="qq_mail">QQ 邮箱</option>
              <option value="icloud_mail">iCloud Mail</option>
            </select>
          </label>

          {provider === "gmail" ? (
            <>
              <p className="help-text">Gmail 会在系统浏览器中完成 OAuth 授权。请填入 Desktop OAuth Client 的 ID 和 Secret；应用不会接收 Google 账户密码。Client Secret 仅保存在系统钥匙串中，不写入 SQLite。</p>
              <label>
                Google OAuth Client ID
                <input value={clientId} onChange={(event) => setClientId(event.target.value)} placeholder="1234567890-…apps.googleusercontent.com" disabled={busy} />
              </label>
              <label>
                Google OAuth Client Secret
                <input type="password" autoComplete="off" value={clientSecret} onChange={(event) => setClientSecret(event.target.value)} disabled={busy} />
              </label>
            </>
          ) : (
            <>
              <p className="help-text">{provider === "qq_mail" ? "请先在 QQ 邮箱网页设置中开启 IMAP 并生成授权码。" : "请先在 Apple Account 中创建 App 专用密码。"}</p>
              <label>
                邮箱地址
                <input type="email" value={email} onChange={(event) => setEmail(event.target.value)} placeholder={provider === "qq_mail" ? "name@qq.com" : "name@icloud.com"} disabled={busy} />
              </label>
              <label>
                {provider === "qq_mail" ? "QQ 邮箱授权码" : "iCloud App 专用密码"}
                <input type="password" autoComplete="off" value={secret} onChange={(event) => setSecret(event.target.value)} disabled={busy} />
              </label>
            </>
          )}

          <label>
            通知预览
            <select value={previewMode} onChange={(event) => setPreviewMode(event.target.value as PreviewMode)} disabled={busy}>
              {Object.entries(previewLabels).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
            </select>
          </label>

          {error ? <p className="alert" role="alert">{error}</p> : null}
          {oauthFlowId ? <p className="notice">已打开浏览器，请完成授权。可安全地保持此窗口打开。</p> : null}
          <div className="dialog-actions">
            <button className="secondary" type="button" onClick={onClose} disabled={busy}>取消</button>
            <button className="primary" type="submit" disabled={busy}>{oauthFlowId ? "等待授权" : provider === "gmail" ? "在浏览器中继续" : "连接并开始监听"}</button>
          </div>
        </form>
      </section>
    </div>
  );
}
