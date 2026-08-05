# Email Notice MVP 设计

## 1. 目标与验收标准

### 目标

在一台 macOS 或 Windows 电脑上，用户绑定任意数量的 Gmail、QQ 邮箱、iCloud Mail 后，只要应用在系统托盘中运行，任一账户的 `INBOX` 收到新邮件，就获得一次原生系统通知。

### MVP 验收标准

1. 用户可独立添加、启用、停用和移除三种邮箱账户。
2. Gmail 使用浏览器 OAuth 授权；应用不要求或保存 Google 账户密码。
3. QQ 邮箱和 iCloud Mail 使用用户在服务商处生成的授权码 / App 专用密码，而不是网页登录密码。
4. 同一封邮件最多通知一次；初次绑定不会通知历史邮件。
5. 网络切换、睡眠唤醒、认证失效和服务端主动断连后，应用会展示状态并自动恢复同步。
6. macOS 与 Windows 均使用系统通知；通知不会自动标记邮件已读。
7. 默认不保存正文和附件；用户可以关闭通知中的发件人、主题预览。

### 非目标

- 发送、回复、删除、移动邮件。
- 监听非收件箱文件夹、垃圾邮件或已归档邮件。
- 邮件内容索引、全文搜索、AI 摘要。
- 用户账号、服务端中转、跨设备配置同步。
- 电脑关机、休眠或应用完全退出时的云端推送。

## 2. 关键架构决策

| 决策 | 选择 | 原因 |
| --- | --- | --- |
| 部署模式 | 本地优先、无后端 | 邮箱凭证和邮件元数据不离开用户电脑；MVP 运维成本最低。 |
| 跨平台框架 | Tauri 2 + React + Rust | 适合系统托盘、开机自启、原生通知与长连接后台任务，安装包和资源占用较轻。 |
| 收信通路 | 统一 IMAP 监听层 | QQ/iCloud 原生适配 IMAP；Gmail 通过 OAuth2 `XOAUTH2` 接入 IMAP，V1 只维护一套增量同步逻辑。 |
| 实时策略 | IMAP `IDLE` 优先、轮询兜底 | 低延迟且不依赖自建服务；未声明 `IDLE` 的服务商使用周期性同步。 |
| 数据最小化 | 只持久化游标与去重键 | 完成功能所需数据最少，默认不留下主题、发件人、正文或附件。 |
| Gmail 范围 | MVP 使用 OAuth + IMAP | 实现最统一；公开分发前需完成 Google OAuth 合规与验证评估。 |

## 3. 总体架构

```text
┌──────────────────────────────────────────────────────────┐
│                 Tauri 桌面应用（macOS / Windows）          │
│                                                          │
│  React UI                                                │
│  ├─ 账户向导 / 账户状态 / 通知偏好                         │
│  └─ 只通过受控 Tauri command 调用后台                     │
│                                                          │
│  Rust Core                                               │
│  ├─ AccountService：账户生命周期                          │
│  ├─ CredentialStore：Keychain / Credential Manager       │
│  ├─ ProviderAdapter                                      │
│  │   ├─ GmailImapAdapter（OAuth2 + XOAUTH2）              │
│  │   ├─ QqImapAdapter（IMAP + 授权码）                    │
│  │   └─ IcloudImapAdapter（IMAP + App 专用密码）          │
│  ├─ SyncCoordinator：worker、IDLE、重连、增量同步          │
│  ├─ NotificationService：限流、合并、系统通知              │
│  └─ LocalStateRepository：SQLite 状态库                   │
│                                                          │
│  OS integration                                          │
│  ├─ 系统通知 / 权限检测                                   │
│  ├─ 系统托盘 / 开机启动                                   │
│  └─ 深链接打开应用或网页邮箱                               │
└──────────────────────────────────────────────────────────┘
              │                 │                 │
       OAuth2 / IMAP TLS   IMAP TLS / 授权码  IMAP TLS / 专用密码
              │                 │                 │
            Gmail             QQ Mail          iCloud Mail
```

前端不得直接建立 IMAP 连接、读取凭证或访问 SQLite。所有网络和密钥操作都留在 Rust 后台，以缩小攻击面。

## 4. 账户接入设计

### 4.1 统一账户模型

```rust
enum Provider {
    Gmail,
    QqMail,
    IcloudMail,
}

enum AuthKind {
    OAuth2,
    AppPassword,
}

struct Account {
    id: Uuid,
    provider: Provider,
    email: String,
    inbox_name: String,       // V1 固定为服务商识别到的 Inbox
    credential_ref: String,   // 系统凭证库中的引用，不是秘密本身
    enabled: bool,
    notification_preview: PreviewMode,
}
```

账户添加都经过以下步骤：输入或授权 → 将秘密写入系统凭证库 → 启动后台 worker → 连接测试、发现服务端能力并创建初始同步基线。系统通知权限在首次实际提醒时由操作系统请求。

### 4.2 Gmail

1. 点击“使用 Google 登录”后，应用在**默认系统浏览器**打开 OAuth Authorization Code + PKCE 流程。
2. 应用校验 `state`，使用本地回调接收授权码，并把刷新令牌写入系统凭证库。
3. Rust 后台刷新 access token 后，通过 IMAP `AUTHENTICATE XOAUTH2` 登录 Gmail。
4. 不使用 Google 用户名密码，也不让用户复制粘贴 access token。

Gmail 的 IMAP OAuth2 流程所需 scope 为 `https://mail.google.com/`。这个 scope 权限较宽，公开发布前必须提前完成 OAuth 同意屏幕、隐私政策与验证评估；仅作为个人开发/测试工具时也应限制测试用户。未来若要降低“读取正文”的设计风险，可单独实现 Gmail API 的 `gmail.metadata` 适配器，但这不属于 V1。

### 4.3 QQ 邮箱

账户向导显示明确指引：用户在 QQ 邮箱网页设置中开启 IMAP/SMTP 服务，生成授权码后粘贴到应用。应用将该授权码视为秘密，仅写入系统凭证库；SQLite 不保存它。

### 4.4 iCloud Mail

账户向导要求用户生成 Apple App 专用密码。应用通过 TLS 连接 iCloud 的 IMAP 服务器（Apple 文档当前给出的服务器为 `imap.mail.me.com`、端口 `993`），并把 App 专用密码保存到系统凭证库。

### 4.5 服务商配置表

服务器地址、端口、认证方式和邮箱映射不是散落在 UI 中的常量，而是 Rust 后台维护的只读 provider registry。每次连接前仍须使用 `CAPABILITY` 与 `LIST` 验证服务端实际能力；配置异常时显示可操作的错误，而不是静默失败。

## 5. 新邮件检测与同步算法

### 5.1 每账户一个受监管 worker

每个启用账户拥有一个 `AccountWorker`。`SyncCoordinator` 负责启动、停止、监督和取消这些 worker，确保每账户最多一条监听连接，避免服务商连接数限制。

```text
启动 worker
  → 获取凭证 / 刷新 token
  → TLS 连接、校验证书、认证
  → SELECT INBOX，读取 UIDVALIDITY 与 UIDNEXT
  → 初次绑定：写入基线，绝不发历史通知
  → 已有状态：执行一次增量补同步
  → 若服务器声明 IDLE：进入 IDLE
  → 收到 EXISTS、连接恢复或定时续期：执行增量同步
  → 处理新邮件、提交游标、发送通知
```

`IDLE` 只是“邮箱发生变化”的信号，不等价于“收到一封新邮件”。收到信号后必须重新对比远端 UID 与本地游标，才能正确处理移动、删除、跨设备已读等变化。若服务端没有 `IDLE`，或 IDLE 多次失败，则退化为 60 秒轮询；恢复能力后自动切回 IDLE。

IDLE 连接以一分钟窗口运行并重新建立，既避免服务端空闲超时，也让暂停/停止操作能及时生效；网络变化、系统唤醒或 socket 失败后立即发起补同步。

### 5.2 增量同步伪代码

```text
sync_delta(account):
  selected = SELECT INBOX

  if selected.uid_validity != state.uid_validity:
      # 邮箱 UID 命名空间被重置；重新建立基线，避免历史邮件重复提醒
      state = baseline_at_current_uidnext(selected)
      persist(state)
      return

  candidates = UID SEARCH UID (state.last_seen_uid + 1):*
  for uid in candidates (ascending):
      header = UID FETCH uid
          (UID FLAGS INTERNALDATE ENVELOPE
           BODY.PEEK[HEADER.FIELDS (MESSAGE-ID FROM SUBJECT DATE)])

      key = account_id + uid_validity + uid
      if not notification_log.contains(key):
          enqueue_notification(header, key)

      state.last_seen_uid = max(state.last_seen_uid, uid)

  transactionally_persist(state, notification_log)
  flush_notification_queue()
```

`transactionally_persist` 必须先把新的游标和去重键提交到 SQLite，再调用系统通知 API。MVP 选择**至多一次**提醒语义：进程恰好在提交后、系统通知调用前崩溃时，极少数邮件可能没有弹窗，但绝不会因重连而重复弹窗。操作系统没有提供可持久化查询的“用户已看到此通知”回执，因此不能诚实地承诺严格的 exactly-once 投递。

规则说明：

- 只监控 `INBOX`，避免 Gmail 的标签/All Mail 造成重复提醒。
- 通过 `BODY.PEEK` 读取有限头部，不能因同步而把邮件标为已读。
- 默认不以 `UNSEEN` 判断新邮件：其他设备可能已迅速把邮件标记为已读，仍应只要是新到 Inbox 就提醒一次。
- 首次绑定或 `UIDVALIDITY` 改变时建立基线，不对旧邮件补发通知。
- 一次同步发现多封邮件时合并为一条数量通知，避免恢复网络后出现通知风暴。

### 5.3 错误恢复

| 场景 | 行为 |
| --- | --- |
| 临时网络错误 | 指数退避重连（2 秒至 5 分钟），UI 显示“正在重连”。 |
| 睡眠唤醒 / 网络切换 | 取消旧 socket，立即新建连接并补同步。 |
| OAuth token 刷新失败 | 停止该账户 worker，显示“需重新登录”；其他账户不受影响。 |
| QQ/iCloud 授权码失效 | 显示“需更新授权码”，不重复尝试错误密码。 |
| 通知权限被拒 | 继续收信，应用内显示恢复系统通知权限的提示。 |
| 服务端不支持 IDLE | 退化为轮询，不把账户标记为失败。 |

## 6. 数据与隐私设计

### 6.1 SQLite 表

```sql
CREATE TABLE accounts (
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

CREATE TABLE sync_states (
  account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  uid_validity TEXT NOT NULL,
  last_seen_uid INTEGER NOT NULL,
  last_synced_at INTEGER NOT NULL,
  connection_mode TEXT NOT NULL
);

CREATE TABLE notification_log (
  account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  uid_validity TEXT NOT NULL,
  uid INTEGER NOT NULL,
  notified_at INTEGER NOT NULL,
  PRIMARY KEY (account_id, uid_validity, uid)
);
```

`notification_log` 只保存去重所需身份和时间，不保存发件人、主题、正文或附件。保留 30 天后自动清理；去重键在此之前即可应对重连和重复 IDLE 事件。

### 6.2 秘密存储

| 平台 | 存储内容 | 机制 |
| --- | --- | --- |
| macOS | Google refresh token、QQ 授权码、iCloud App 专用密码 | Keychain |
| Windows | 同上 | Credential Manager / DPAPI |

禁止事项：明文 JSON 配置、日志记录 token/授权码、向分析服务发送邮箱地址或邮件头、关闭 TLS 证书校验。

### 6.3 通知隐私

通知级别分为：

- `count_only`：`Gmail 有 1 封新邮件`。
- `sender_only`：显示发件人。
- `sender_and_subject`：显示发件人与主题，默认值。

用户可按账户配置，且首次设置时提示锁屏可能显示通知内容。通知点击不会自动同步 `\Seen` 标记。

## 7. 前端交互设计

### 7.1 主界面

- 顶部显示“正在监听 N 个账户 / M 个账户需要处理”。
- 每个账户卡片显示服务商图标、邮箱地址、状态（监听中、重连中、需重新登录、通知受限）和启用开关。
- 不展示邮件列表，避免范围膨胀为完整邮件客户端。
- 托盘菜单包括：打开、暂停所有提醒 1 小时、恢复提醒、退出。

### 7.2 添加账户向导

1. 选择 Gmail、QQ 邮箱或 iCloud Mail。
2. Gmail：点击“在浏览器中继续”，完成 OAuth；QQ/iCloud：展示服务商侧生成授权凭证的步骤和输入框。
3. 后台运行连接测试，显示细分错误（网络、授权、未开启 IMAP、通知权限）。
4. 选择通知预览级别。
5. 建立同步基线并显示“已开始监听；现有邮件不会通知”。

### 7.3 通知点击

- 默认打开应用并定位账户状态页。
- 可选“在网页邮箱打开”：只根据 provider 和账户地址打开对应 Webmail 首页；V1 不构造特定邮件的网页链接，以免依赖非标准 URL 格式。

## 8. Tauri 边界与内部接口

前端只可调用白名单 command，示例如下：

```text
account_list() -> AccountView[]
account_begin_google_oauth() -> OAuthLaunchResult
account_add_password(provider, email, secret) -> AccountView
account_set_enabled(account_id, enabled) -> AccountView
account_remove(account_id) -> void
account_update_preview(account_id, preview_mode) -> AccountView
notification_get_permission() -> PermissionState
notification_request_permission() -> PermissionState
settings_set_pause_until(timestamp?) -> void
```

后台向前端发送只读事件：

```text
account-status-changed { accountId, status, detail? }
new-mail-detected { accountId, count }
notification-permission-changed { state }
```

所有 command 输入均须在 Rust 侧重新校验。前端不得收到、缓存或打印任何 secret。

## 9. 推荐目录结构

```text
src/                         # React UI
  features/accounts/
  features/settings/
  components/
  lib/tauri.ts
src-tauri/
  src/
    main.rs
    app_state.rs
    commands/
      accounts.rs
      notifications.rs
      settings.rs
    domain/
      account.rs
      sync_state.rs
      notification.rs
    providers/
      mod.rs
      gmail.rs
      qq.rs
      icloud.rs
      imap.rs
    services/
      account_service.rs
      credential_store.rs
      sync_coordinator.rs
      notification_service.rs
    repositories/
      sqlite.rs
  capabilities/
docs/
  mvp-design.md
```

## 10. 实施顺序

### 阶段 1：应用骨架与本地能力

1. 初始化 Tauri 2 + React + TypeScript 项目。
2. 建立 SQLite migration、账户模型和系统凭证库封装。
3. 实现托盘、开机启动、通知权限检测和测试通知。
4. 先使用模拟 `ProviderAdapter` 贯通 UI、事件、去重和通知链路。

### 阶段 2：通用 IMAP 同步核心

1. 实现 TLS 连接、能力发现、`SELECT INBOX`、UID 游标与有限头部抓取。
2. 实现首次基线、增量同步、`UIDVALIDITY` 重置、去重事务。
3. 实现 IDLE、25 分钟续期、轮询兜底和指数退避。
4. 为协议状态机编写可重复的模拟服务器测试。

### 阶段 3：三家邮箱适配

1. QQ 授权码和 iCloud App 专用密码接入，使用真实测试账户完成手工验收。
2. 实现 Google OAuth PKCE、token 刷新与 XOAUTH2 IMAP。
3. 为各服务商的认证失败和账户移除流程补齐错误信息。

### 阶段 4：发布质量

1. 完成 macOS 和 Windows 的托盘、自启动、通知、睡眠唤醒测试。
2. 增加通知合并、暂停提醒、隐私预览设置。
3. 处理应用签名、macOS notarization、Windows 代码签名和自动更新策略。
4. 在公开分发 Gmail 支持前，完成 Google OAuth 合规、隐私政策与验证流程。

## 11. 测试矩阵

| 场景 | 预期结果 |
| --- | --- |
| 初次添加账户且 Inbox 有旧邮件 | 建立基线，零通知。 |
| 收到单封新邮件 | 一次系统通知，无已读副作用。 |
| 短时间收到 20 封邮件 | 通知合并，全部被记录为已处理。 |
| 同一邮件触发重复 IDLE / 重连 | 只通知一次。 |
| 进程恰好在写入去重键后崩溃 | 重启后不重复通知；接受极少数漏掉一次弹窗的至多一次语义。 |
| 另一设备立刻标记已读 | 本机仍只因新到达通知一次。 |
| 网络断开再恢复 | 状态变为重连中，恢复后补到缺失邮件。 |
| 电脑休眠再唤醒 | 重建连接并补同步。 |
| Google token 被撤销 | 仅 Gmail 卡片提示重新登录。 |
| QQ/iCloud 授权凭证失效 | 明确提示更新授权凭证。 |
| 用户拒绝系统通知 | 收信不中断，UI 给出可恢复提示。 |

## 12. 已知边界与后续演进

- 本地模式不能在电脑离线时真正实时推送；这是明确的产品边界，不应通过轮询伪装成保证。
- 若未来要求“电脑关机仍能推送”，需要新建后端：Gmail 可用 Gmail API + Pub/Sub，QQ/iCloud 则由后端维持 IMAP worker；届时必须重新评估凭证托管、加密、审计、删除机制和服务商合规。
- 若公开发布，优先评估 Gmail API 元数据适配器，以便把 Gmail 的权限边界和同步机制独立演进；不能因为 V1 的统一性而忽略 OAuth 审核成本。

## 13. 外部技术约束（实施前复核）

- Gmail 通过 OAuth2/XOAUTH2 认证 IMAP：<https://developers.google.com/workspace/gmail/imap/xoauth2-protocol>
- Google 桌面应用 OAuth + PKCE：<https://developers.google.com/identity/protocols/oauth2/native-app>
- Gmail OAuth scopes 与验证要求：<https://developers.google.com/workspace/gmail/api/auth/scopes>
- QQ 邮箱 IMAP 与授权码接入说明：<https://cloud.tencent.com/document/product/1270/55456>
- iCloud Mail IMAP 与 App 专用密码：<https://support.apple.com/en-ae/102525>
- IMAP IDLE 标准：<https://www.rfc-editor.org/info/rfc2177/>
- Gmail API 服务端推送：<https://developers.google.com/workspace/gmail/api/guides/push>
