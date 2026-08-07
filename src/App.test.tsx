import { StrictMode } from "react";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import App from "./App";
import type {
  AccountStatusEvent,
  AccountView,
  EmailNoticeApi,
  GmailOAuthFinishedEvent,
  NewMailEvent,
} from "./types";

const account: AccountView = {
  id: "account-1",
  provider: "qq_mail",
  email: "notice@qq.com",
  enabled: true,
  previewMode: "sender_and_subject",
  status: "monitoring",
};

type ListenerBag = {
  newMail?: (event: NewMailEvent) => void;
  status?: (event: AccountStatusEvent) => void;
  accountsChanged?: () => void;
  oauthFinished?: (event: GmailOAuthFinishedEvent) => void;
};

function makeApi(initialAccounts: AccountView[] = [account]) {
  const listeners: ListenerBag = {};
  const api: EmailNoticeApi = {
    listAccounts: vi.fn().mockResolvedValue(initialAccounts),
    addPasswordAccount: vi.fn().mockImplementation(async (input) => ({
      ...account,
      id: "new-account",
      provider: input.provider,
      email: input.email,
      previewMode: input.previewMode,
    })),
    beginGmailOAuth: vi.fn().mockResolvedValue({ flowId: "flow-1", authorizationUrl: "https://accounts.example.test/authorize" }),
    setEnabled: vi.fn().mockImplementation(async (id, enabled) => ({ ...account, id, enabled })),
    updatePreview: vi.fn().mockImplementation(async (id, previewMode) => ({ ...account, id, previewMode })),
    removeAccount: vi.fn().mockResolvedValue(undefined),
    reconnectAccount: vi.fn().mockResolvedValue(undefined),
    getPauseUntil: vi.fn().mockResolvedValue(undefined),
    pauseUntil: vi.fn().mockResolvedValue(undefined),
    getGmailSocks5Proxy: vi.fn().mockResolvedValue(undefined),
    setGmailSocks5Proxy: vi.fn().mockResolvedValue(undefined),
    listenNewMail: vi.fn().mockImplementation(async (handler) => {
      listeners.newMail = handler;
      return () => { listeners.newMail = undefined; };
    }),
    listenAccountStatus: vi.fn().mockImplementation(async (handler) => {
      listeners.status = handler;
      return () => { listeners.status = undefined; };
    }),
    listenAccountsChanged: vi.fn().mockImplementation(async (handler) => {
      listeners.accountsChanged = handler;
      return () => { listeners.accountsChanged = undefined; };
    }),
    listenGmailOAuthFinished: vi.fn().mockImplementation(async (handler) => {
      listeners.oauthFinished = handler;
      return () => { listeners.oauthFinished = undefined; };
    }),
    openExternal: vi.fn().mockResolvedValue(undefined),
  };
  return { api, listeners };
}

function makeApiWithDeferredNewMailListener() {
  const { api } = makeApi();
  const handlers = new Set<(event: NewMailEvent) => void>();
  const resolveSubscriptions: Array<() => void> = [];
  const unlisten = vi.fn();

  api.listenNewMail = vi.fn((handler) => {
    handlers.add(handler);
    return new Promise<() => void>((resolve) => {
      resolveSubscriptions.push(() => resolve(() => {
        handlers.delete(handler);
        unlisten();
      }));
    });
  });

  return {
    api,
    activeNewMailListeners: () => handlers.size,
    emitNewMail: (event: NewMailEvent) => handlers.forEach((handler) => handler(event)),
    resolveSubscriptions: () => resolveSubscriptions.splice(0).forEach((resolve) => resolve()),
    unlisten,
  };
}

describe("App", () => {
  it("loads an account and persists enable changes", async () => {
    const user = userEvent.setup();
    const { api } = makeApi();

    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    expect(await screen.findByText("notice@qq.com")).toBeInTheDocument();
    await user.click(screen.getByRole("checkbox", { name: "notice@qq.com 启用监听" }));

    await waitFor(() => expect(api.setEnabled).toHaveBeenCalledWith("account-1", false));
    expect(screen.getByText("已停用")).toBeInTheDocument();
  });

  it("persists a one-hour pause deadline in Unix seconds", async () => {
    vi.spyOn(Date, "now").mockReturnValue(1_700_000_000_000);
    const user = userEvent.setup();
    const { api } = makeApi();
    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    await screen.findByText("notice@qq.com");
    await user.click(screen.getByRole("button", { name: "暂停 1 小时" }));

    await waitFor(() => expect(api.pauseUntil).toHaveBeenCalledWith(1_700_003_600));
    expect(screen.getByRole("button", { name: "恢复提醒" })).toBeInTheDocument();
  });

  it("saves a Gmail-only local SOCKS5 proxy and restarts Gmail monitoring", async () => {
    const user = userEvent.setup();
    const { api } = makeApi();
    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    await screen.findByText("notice@qq.com");
    await user.click(screen.getByRole("button", { name: "Gmail 网络设置" }));

    expect(screen.getByRole("dialog", { name: "Gmail 网络设置" })).toHaveTextContent("QQ 邮箱与 iCloud Mail 始终保持直连");
    await user.click(screen.getByRole("checkbox", { name: "启用 Gmail SOCKS5 代理" }));
    await user.clear(screen.getByLabelText("SOCKS5 代理主机"));
    await user.type(screen.getByLabelText("SOCKS5 代理主机"), "127.0.0.1");
    await user.type(screen.getByLabelText("SOCKS5 代理端口"), "7890");
    await user.click(screen.getByRole("button", { name: "保存并重连 Gmail" }));

    await waitFor(() => expect(api.setGmailSocks5Proxy).toHaveBeenCalledWith({
      host: "127.0.0.1",
      port: 7890,
    }));
    expect(screen.queryByRole("dialog", { name: "Gmail 网络设置" })).not.toBeInTheDocument();
  });

  it("can disable the Gmail SOCKS5 proxy", async () => {
    const user = userEvent.setup();
    const { api } = makeApi();
    vi.mocked(api.getGmailSocks5Proxy).mockResolvedValue({ host: "127.0.0.1", port: 7890 });
    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    await screen.findByText("notice@qq.com");
    await user.click(screen.getByRole("button", { name: "Gmail 网络设置" }));
    expect(screen.getByRole("checkbox", { name: "启用 Gmail SOCKS5 代理" })).toBeChecked();
    await user.click(screen.getByRole("checkbox", { name: "启用 Gmail SOCKS5 代理" }));
    await user.click(screen.getByRole("button", { name: "保存并重连 Gmail" }));

    await waitFor(() => expect(api.setGmailSocks5Proxy).toHaveBeenCalledWith(undefined));
  });

  it("restarts a reconnecting Gmail account without resaving network settings", async () => {
    const gmail: AccountView = {
      ...account,
      id: "gmail-account",
      provider: "gmail",
      email: "notice@gmail.com",
      status: "reconnecting",
      statusDetail: "无法连接 SOCKS5 代理；将在 30 秒后重试",
    };
    const user = userEvent.setup();
    const { api } = makeApi([gmail]);
    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    await user.click(await screen.findByRole("button", { name: "立即重连" }));

    await waitFor(() => expect(api.reconnectAccount).toHaveBeenCalledWith("gmail-account"));
    expect(screen.getByText("正在初始化")).toBeInTheDocument();
  });

  it("uses an in-app confirmation dialog before removing an account", async () => {
    const user = userEvent.setup();
    const { api } = makeApi();
    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    await screen.findByText("notice@qq.com");
    await user.click(screen.getByRole("button", { name: "移除" }));

    expect(screen.getByRole("alertdialog", { name: "移除邮箱？" })).toHaveTextContent("notice@qq.com");
    expect(api.removeAccount).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "移除邮箱" }));

    await waitFor(() => expect(api.removeAccount).toHaveBeenCalledWith("account-1"));
    expect(screen.queryByText("notice@qq.com")).not.toBeInTheDocument();
  });

  it("keeps the account and shows the deletion error when removal fails", async () => {
    const user = userEvent.setup();
    const { api } = makeApi();
    vi.mocked(api.removeAccount).mockRejectedValue(new Error("凭证不可用：钥匙串拒绝删除"));
    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    await screen.findByText("notice@qq.com");
    await user.click(screen.getByRole("button", { name: "移除" }));
    await user.click(screen.getByRole("button", { name: "移除邮箱" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("钥匙串拒绝删除");
    expect(screen.getByText("notice@qq.com")).toBeInTheDocument();
  });

  it("adds a QQ account using an authorization code without exposing it in the UI", async () => {
    const user = userEvent.setup();
    const { api } = makeApi([]);
    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    await user.click(await screen.findByRole("button", { name: "添加第一个邮箱" }));
    await user.selectOptions(screen.getByLabelText("邮箱类型"), "qq_mail");
    await user.type(screen.getByLabelText("邮箱地址"), "second@qq.com");
    await user.type(screen.getByLabelText("QQ 邮箱授权码"), "secret-not-shown");
    await user.click(screen.getByRole("button", { name: "连接并开始监听" }));

    await waitFor(() => expect(api.addPasswordAccount).toHaveBeenCalledWith({
      provider: "qq_mail",
      email: "second@qq.com",
      secret: "secret-not-shown",
      previewMode: "sender_and_subject",
    }));
    expect(screen.queryByDisplayValue("secret-not-shown")).not.toBeInTheDocument();
  });

  it("launches the Google OAuth flow in the system browser", async () => {
    const user = userEvent.setup();
    const { api } = makeApi([]);
    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    await user.click(await screen.findByRole("button", { name: "添加第一个邮箱" }));
    await user.type(screen.getByLabelText("Google OAuth Client ID"), "desktop-client.apps.googleusercontent.com");
    await user.type(screen.getByLabelText("Google OAuth Client Secret"), "desktop-client-secret");
    await user.click(screen.getByRole("button", { name: "在浏览器中继续" }));

    await waitFor(() => expect(api.beginGmailOAuth).toHaveBeenCalledWith(
      "desktop-client.apps.googleusercontent.com",
      "desktop-client-secret",
      "sender_and_subject",
    ));
    expect(api.openExternal).toHaveBeenCalledWith("https://accounts.example.test/authorize");
    expect(screen.getByText("已打开浏览器，请完成授权。可安全地保持此窗口打开。")).toBeInTheDocument();
  });

  it("finishes Gmail setup when the backend emits the matching OAuth result", async () => {
    const user = userEvent.setup();
    const { api, listeners } = makeApi([]);
    render(<App api={api} notify={vi.fn().mockResolvedValue(undefined)} />);

    await user.click(await screen.findByRole("button", { name: "添加第一个邮箱" }));
    await user.type(screen.getByLabelText("Google OAuth Client ID"), "desktop-client.apps.googleusercontent.com");
    await user.type(screen.getByLabelText("Google OAuth Client Secret"), "desktop-client-secret");
    await user.click(screen.getByRole("button", { name: "在浏览器中继续" }));
    await waitFor(() => expect(listeners.oauthFinished).toBeTypeOf("function"));

    listeners.oauthFinished?.({
      flowId: "flow-1",
      account: { ...account, provider: "gmail", email: "notice@gmail.com" },
    });

    await waitFor(() => expect(api.listAccounts).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("turns a backend new-mail event into a notification", async () => {
    const { api, listeners } = makeApi();
    const notify = vi.fn().mockResolvedValue(undefined);
    render(<App api={api} notify={notify} />);

    await screen.findByText("notice@qq.com");
    await waitFor(() => expect(listeners.newMail).toBeTypeOf("function"));
    listeners.newMail?.({
      accountId: "account-1",
      count: 1,
      title: "QQ 邮箱有新邮件",
      body: "来自 Alice：会议提醒",
    });

    await waitFor(() => expect(notify).toHaveBeenCalledWith(expect.objectContaining({ accountId: "account-1" })));
  });

  it("does not retain a stale asynchronous mail listener after a StrictMode remount", async () => {
    const { api, activeNewMailListeners, emitNewMail, resolveSubscriptions, unlisten } = makeApiWithDeferredNewMailListener();
    const notify = vi.fn().mockResolvedValue(undefined);

    render(
      <StrictMode>
        <App api={api} notify={notify} />
      </StrictMode>,
    );

    await waitFor(() => expect(api.listenNewMail).toHaveBeenCalledTimes(2));
    await act(async () => resolveSubscriptions());

    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(activeNewMailListeners()).toBe(1);

    emitNewMail({
      accountId: "account-1",
      count: 1,
      title: "QQ 邮箱有新邮件",
      body: "来自 Alice：会议提醒",
    });

    await waitFor(() => expect(notify).toHaveBeenCalledTimes(1));
  });

  it("shows a useful error when the operating system denies notification permission", async () => {
    const { api, listeners } = makeApi();
    const notify = vi.fn().mockRejectedValue(new Error("系统通知权限未开启"));
    render(<App api={api} notify={notify} />);

    await screen.findByText("notice@qq.com");
    await waitFor(() => expect(listeners.newMail).toBeTypeOf("function"));
    listeners.newMail?.({
      accountId: "account-1",
      count: 1,
      title: "QQ 邮箱有新邮件",
      body: "来自 Alice：会议提醒",
    });

    expect(await screen.findByRole("alert")).toHaveTextContent("系统通知权限未开启");
  });
});
