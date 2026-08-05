# Email Notice

一个本地优先的 macOS / Windows 桌面应用：当 Gmail、QQ 邮箱或 iCloud Mail 的收件箱收到新邮件时，应用以系统通知提醒用户。

## MVP 边界

- 支持绑定多个 Gmail、QQ 邮箱和 iCloud Mail 账户。
- 仅监听 `INBOX`；垃圾箱、垃圾邮件和被规则移走的邮件不在 V1 通知范围内。
- 应用常驻系统托盘；首次启动会尝试注册开机启动，并在自动启动时保持隐藏。电脑睡眠、断网或应用彻底退出期间不承诺即时通知，恢复后补同步。
- 默认只在本机保存账户配置、同步游标与通知去重记录；不保存邮件正文、附件或用户邮箱密码。
- 不实现收发邮件、全文搜索、云端同步、移动端推送或中心化后端。

## 技术决策

- 桌面壳：Tauri 2
- 前端：React + TypeScript
- 后台收信与同步：Rust
- 本地状态：SQLite（仅非敏感状态）；系统凭证库保存令牌和授权码
- 协议：Gmail 使用 OAuth 2.0 / XOAUTH2 IMAP；QQ 和 iCloud 使用 TLS IMAP + 授权凭证

完整设计见 [docs/mvp-design.md](docs/mvp-design.md)。

## 开发与测试

前置条件：Node.js 20+、Rust stable，以及目标桌面平台所需的 Tauri 系统依赖。

```bash
npm ci
npm run test:all
npm run tauri:dev
```

桌面打包使用：

```bash
npm run tauri:build
```

`test:all` 会运行前端交互测试、TypeScript/Vite 构建、Rust 格式与 Clippy 检查，以及 Rust 核心单元测试。Rust 核心测试刻意关闭桌面 feature，因此可以在没有 Linux 图形/系统钥匙串开发包的 CI 环境中验证同步逻辑；macOS 和 Windows 的完整桌面打包由 GitHub Actions 矩阵校验。

首次添加 Gmail 时，界面会要求输入 Google Cloud Console 中创建的 **Desktop OAuth Client ID** 和 **Client Secret**。两者都不是 Google 账户密码；Client Secret 仅随 OAuth token 保存到系统钥匙串，不写入 SQLite，也不应提交到 Git、日志或问题单。

## Gmail 通过本地 SOCKS5 连接

如果本机网络无法直接连接 `imap.gmail.com:993`，但你的代理软件提供本地 SOCKS5 端口，可在应用右上角打开“Gmail 网络设置”，启用代理并填写主机与端口（例如 `127.0.0.1` 和 `7890`）。保存后应用会立刻重连已启用的 Gmail 账户。

- 该设置只影响 Gmail 的 IMAP 监听、OAuth token 刷新和 Gmail 资料读取；QQ 邮箱与 iCloud Mail 保持直连。
- 当前仅支持不需要用户名和密码的 SOCKS5 端点；代理地址和端口保存在本机 SQLite 设置中，不属于 OAuth 凭证。
- 浏览器里的 Google 登录仍由浏览器自己的网络/代理设置决定。

真实账户验收步骤见 [docs/manual-acceptance.md](docs/manual-acceptance.md)。
