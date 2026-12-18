# 第八阶段验收记录 · OFDown 1.8.0

**验收版本 1.8.0 · 覆盖范围：阶段 08 全部 31 条（P3 可选的 Web 管理） · 本机平台：Windows x64**

本阶段遵循「默认关闭、默认限定本机回环、未设强密码禁止开启、严格隔离本地系统访问面」的独立安全准则完成交付：新增 `src/web.rs` 与纯本地极简响应式管理页 `src/web/ui.rs`、独立黑白色系桌面双页签「Web 管理」设置弹窗（`src/desktop/web_settings.rs` + `ui/main.slint`）以及 `ofdown-cli web` 命令行（支持联机热启停、离线校验保存与 `--remote` 远程安全设定），支持 120,000 轮 `PBKDF2-HMAC-SHA256` 加盐口令、系统真实 TCP 对端 IP 判定（不采信 `X-Forwarded-For`）、防暴力破解 IP 封禁（429）、会话超时与 `HttpOnly; SameSite=Strict` Cookie、点击劫持（`X-Frame-Options: DENY` + CSP `frame-ancestors 'none'`）、`Origin` + `X-OFDown-CSRF` 跨站保护、`Host` 头防重绑定校验、`rustls`（`aws-lc-rs`）PEM 证书链 HTTPS 与 `Secure` Cookie、以及拒绝覆盖 20 项内置安全头的自定义 HTTP 头；明确禁用路由器 UPnP / NAT-PMP 外网端口映射（`XD-08.04`），并将外部备用 Web UI 目录（`XD-08.17..08.18`）与动态域名 DDNS（`XD-08.26..08.31`）评估后暂缓。

> Linux x64 / musl CLI / macOS 发行包与跨平台运行未在本次本地 Windows 会话执行交叉构建，需在对应宿主平台分别验证后汇总发行索引。

![桌面端「Web 管理 · 基本与 HTTPS」设置页](../demo/web-general.png)
![桌面端「Web 管理 · 认证与安全」设置页](../demo/web-security.png)

## 01　性能、资源占用与跨版本基准对比（1.7.0 → 1.8.0）

在同一 Windows 11 测试机上，使用正式 `bundle` 构建的 `dist/OFDown-1.8.0-Windows-x64` 连续 3 轮运行 `scripts/perf_io.py --rounds 3` 与 `scripts/benchmark.py --rounds 3`（均 0 失败）：

### 本地回环吞吐与系统调用基准（3 轮中位）

| 场景 | 1.7.0 实测 | 1.8.0 实测 | 结论 |
|---|---|---|---|
| 多任务并行 HTTP（10 × 4 MiB） | 耗时 `1.1988 s` / CPU `0.3594 s` / 写操作 `499` / 峰值工作集 `15.311 MB` | 耗时 `1.0522 s` / CPU `0.2812 s` / 写操作 `497` / 峰值工作集 `15.737 MB` / 失败 `0` | 性能稳健，写放大未增加 |
| 小文件密集 HTTP（60 × 32 KiB） | 耗时 `6.7643 s` / CPU `0.6719 s` / 写操作 `1876` / 写量 `5.374 MB` | 耗时 `5.7918 s` / CPU `0.5938 s` / 写操作 `1876` / 写量 `5.374 MB` / 失败 `0` | `BufferedWriter` 合并写稳态保持 |
| BT 多文件目录（本地回环） | 耗时 `1.9289 s` / 读 `608` / 写 `826` / 峰值工作集 `16.216 MB` | 耗时 `1.9238 s` / CPU `0.2656 s` / 读 `608` / 写 `826` / 峰值工作集 `16.626 MB` / 失败 `0` | 未启 Web 时零传输与磁盘开销 |

### 桌面端进程启动、内存基准与打包验证

- **1.7.0 → 1.8.0（`scripts/benchmark.py`，3 轮中位）**：窗口出现 `156.6 ms → 108.4 ms`、**空闲 CPU 占用保持 `0.0%`（默认未开启 Web 服务时不监听端口、零轮询唤醒）**、空闲内存 `[31.039, 8.163] MB → [31.318, 8.163] MB`、单任务峰值 `[34.947, 9.22] MB → [35.549, 9.4] MB`、10 任务峰值 `[41.116, 15.741] MB → [41.464, 15.708] MB`，完成后回落 `[37.749, 12.161] MB`。
- **打包与跨版本续传**：Windows `bundle` 产出 `OFDown-1.8.0-Windows-x64.zip`（`17,089,693` 字节，28 项文件）与 `OFDown-1.8.0-Windows-x64.msi`（`13,660,160` 字节，28 项文件）。`1.7.0` 暂停于 `4,194,304` 字节的 BT 任务在 `1.8.0` 用原任务编号续传完成并复测 `7.502` 秒节点停发恢复，成品 SHA-256 均为 `f1b564c9d9903f64e33d24f951f8edaa818a279faa4c72750c184b70edab15d8`。
- **全量测试复核**：`cargo fmt --check`、全特性及 `--no-default-features --features bt` 双配置 `clippy -D warnings`、`--release` 全量 Rust 回归 `110` 项（35 项核心单测 + 3 项桌面单测 + 71 项集成测试含 `tests/web.rs` 5 项 + `recovery_matrix` 100 次进程崩溃恢复矩阵，跳过 `public_https`、`compare_sample` 与 `hundred_thousand_tasks` 3 项可选/大样本忽略项）、`tests/browser.cjs`（10/10）、`tests/test_registration.py`（1/1）与 `smoke.ps1`（61 步产出 49 张截图）全部通过。

## 02　核心新增能力与安全评审边界

- **强制认证、加盐哈希与会话防暴破（`src/web.rs`、`src/store.rs`）**：
  - `WebOptions` 默认 `enabled = false`、绑定地址 `127.0.0.1:8080`。未设置至少 8 位密码（`has_password() == false`）前禁止以任何入口（桌面 UI、`ofdown-cli` 或管理指令）启用服务。
  - 凭据使用 `ring::pbkdf2`（`PBKDF2_HMAC_SHA256`、`120,000` 轮、16 字节随机盐）派生后连同配置加密存储于 SQLite `settings id=8`，用户名采用 SHA-256 定长恒定时间比对；向桌面快照与 `--json` 仅投影脱敏 `WebStatus`（绝不暴露密码、盐值与哈希）。
  - 连续登录失败达到 `ban_max_failures`（默认 5 次）立即返回 `429 Too Many Requests` 并封禁来源 IP 至 `ban_minutes`（默认 60 分钟）后到期。登录签发 256 位随机凭证 Cookie（`HttpOnly; SameSite=Strict; Path=/`）及会话超时（默认 60 分钟）。
- **请求完整性、传输加密与零目录暴露（`src/web.rs`、`src/web/ui.rs`）**：
  - **Host 与 Origin/CSRF 校验**：`security_middleware` 强制要求单一且合法的 `Host` 请求头并与监听地址/回环别名/配置域名列表（`server_domains`）比对，拦截 DNS 重绑定攻击（返回 `403`）；所有 `POST` 写请求同步检查 `Origin` 同源性及 `X-OFDown-CSRF` 令牌。
  - **点击劫持与 CSP 隔离**：默认注入 `X-Frame-Options: DENY`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、`Cache-Control: no-store` 及禁用外部资源与嵌入帧的 `Content-Security-Policy`；附加自定义头严格禁用覆盖 20 项内置安全与传输头。
  - **HTTPS（`rustls` + `aws-lc-rs`）**：支持加载单张或链式 X.509 PEM 证书与 PKCS#8 / RSA / EC 私钥（均校验普通文件、拒绝符号链接并限定 ≤ 1 MiB），启用 HTTPS 且 `secure_cookie = true` 时自动下发 `Secure` Cookie 标志。
  - **真实对端 IP 免密限制与目录隔离**：显式启用 `bypass_localhost` 或 `bypass_subnet_auth`（CIDR 子网白名单，最多 32 条）时严格依据操作系统 TCP 套接字真实 `peer_addr.ip()` 判断，绝不采信 `X-Forwarded-For` / `X-Real-IP` 等伪造头；网页端添加任务仅允许安全网络地址（拒绝 `file://` 与本地 `.torrent` 路径）且强制限落入系统受控默认下载目录，列表与错误响应不泄漏服务端绝对路径。
- **架构与安全取舍**：
  - **禁用 UPnP / NAT-PMP 自动转发端口（`XD-08.04`）**：绝不主动调用路由器映射公网端口。
  - **暂缓外部备用 Web UI（`XD-08.17..08.18`）**：内置纯本地黑白单页响应式 UI（使用 `textContent` 渲染与无外链策略），暂缓开放加载任意本地静态目录以防同源 XSS 越权风险。
  - **暂缓动态域名 DDNS（`XD-08.26..08.31`）**：涉及保存第三方服务商凭据与周期性对外上报公网 IP，经边界评估暂缓并在界面明示。

## 03　复测命令（Windows）

```powershell
cargo fmt --check
cargo clippy --locked --release --all-features --all-targets -- -D warnings
cargo clippy --locked --release --no-default-features --features bt --all-targets -- -D warnings
cargo test --release --locked --lib -- --test-threads=1
cargo test --release --locked --tests -- --test-threads=1
cargo test --release --locked --lib engine::recovery_tests::recovery_matrix -- --ignored --nocapture
.\scripts\smoke.ps1
.\scripts\package.ps1
python -B tests/test_archive.py dist/OFDown-1.8.0-Windows-x64.zip --bt-selection --http-connections
python -B tests/test_bt_release.py dist/OFDown-1.8.0-Windows-x64 --previous dist/OFDown-1.7.0-Windows-x64
python -B scripts/perf_io.py dist/OFDown-1.8.0-Windows-x64 --rounds 3
python -B scripts/benchmark.py dist/OFDown-1.8.0-Windows-x64 --rounds 3
node --test tests/browser.cjs
python -B tests/test_registration.py
python -B scripts/roadmap.py --check
python -B scripts/source.py
```

> 说明：本机环境未安装 `playwright-core` / `marked`，`tests/roadmap.cjs`、`tests/review.cjs` 及重生成 `doc/v1/review.html` 暂未在本机执行；Linux x64 / musl CLI / macOS 发行包未在本机交叉构建。

## 04　第八阶段 31 条设置逐项交付对照

| XDown 编号 | 原设置名称 | 处理结论 | 1.8.0 实测与实现结果 |
|---|---|---|---|
| XD-08.01 | Web 用户界面（远程控制） | 已实现 | `WebOptions.enabled` 默认关闭并加密存 `settings id=8`，停用或退出即释放监听端口，未设强密码（≥8 位）禁止启用 |
| XD-08.02 | IP 地址 | 已实现 | `WebOptions.bind_ip` 默认限 `127.0.0.1` 并严格校验合法 IP 字面量，桌面端与 CLI 均可配置 |
| XD-08.03 | 端口 | 已实现 | `WebOptions.port` 默认 `8080`（`1–65535`），监听冲突立即报错写 `"WEB"` 日志且不阻塞主进程启动 |
| XD-08.04 | 使用路由器的 UPnP / NAT-PMP 功能来转发端口 | 评估后禁用 | 禁止自动向路由器申请 UPnP / NAT-PMP 公网端口转发，防止未经安全边界隔离即暴露于外网扫描与攻击 |
| XD-08.05 | 使用 HTTPS 而不是 HTTP | 已实现 | `WebOptions.https`（默认关闭）基于 `rustls`（`aws-lc-rs`）提供 HTTPS 传输并在界面提示非回环开启 TLS |
| XD-08.06 | 证书 | 已实现 | `WebOptions.cert_path` 强制校验常规本地 PEM 文件（≤ 1 MiB 且禁符号链接），支持多证书链加载与 P-256 实测握手 |
| XD-08.07 | 密钥 | 已实现 | `WebOptions.key_path` 强制校验常规本地 PEM 私钥文件（支持 PKCS#8 / RSA / EC，≤ 1 MiB），仅在启动监听时按需读取 |
| XD-08.08 | 关于证书 | 已实现 | 在桌面「Web 管理 → 基本与 HTTPS」与文档中提供证书格式、体积限制及本机浏览入口说明 |
| XD-08.09 | 用户名 | 已实现 | `WebOptions.username` 默认 `"admin"`（1–64 字符且禁控制符），登录检验采用 SHA-256 定长恒定时间比对 |
| XD-08.10 | 密码 | 已实现 | 强密码（≥ 8 位）经 120000 轮 PBKDF2-HMAC-SHA256 + 16 字节随机盐加密持久化于 `settings id=8`，UI 留空保持原口令且永不回显 |
| XD-08.11 | 对本地主机上的客户端跳过身份验证 | 已实现 | `WebOptions.bypass_localhost`（默认关闭）仅在显式启用且内核 TCP `peer_addr.ip().is_loopback()` 为真时允许回环免密会话 |
| XD-08.12 | 对 IP 子网白名单中的客户端跳过身份验证 | 已实现 | `WebOptions.bypass_subnet_auth`（默认关闭）严格按内核真实对端 IP 匹配 `ipnet` 白名单网段，拒绝信任任何转发代理头 |
| XD-08.13 | IP 子网白名单 | 已实现 | `WebOptions.auth_subnet_whitelist`（上限 32 条 CIDR 网段）支持桌面多行及 CLI 配置并经真实回环防伪造实测 |
| XD-08.14 | 连续失败后禁止客户端 | 已实现 | `WebOptions.ban_max_failures`（1–100 次，默认 5 次）达到失败上限立即拦截后续请求并返回 HTTP 429 |
| XD-08.15 | 禁止时长 | 已实现 | `WebOptions.ban_minutes`（1–1440 分钟，默认 60 分钟）按对端真实 IP 计时封禁并自动回收超限条目（上限 2048） |
| XD-08.16 | 会话超时 | 已实现 | `WebOptions.session_timeout_minutes`（5–1440 分钟，默认 60 分钟）签发 256 位随机凭证（`HttpOnly; SameSite=Strict`），空闲到期自动失效 |
| XD-08.17 | 使用备用的 Web UI | 评估后暂缓 | 内置极简黑白响应式单页纯本地 UI（禁用外链与外部脚本并防 XSS），暂缓开放加载任意本地目录以防 XSS 越权与路径泄漏 |
| XD-08.18 | 文件位置 | 评估后暂缓 | 同 `XD-08.17`，当前不提供外部备用界面文件系统目录读取 |
| XD-08.19 | 启用点击劫持保护 | 已实现 | `WebOptions.clickjacking_protection`（默认开启）强制下发 `X-Frame-Options: DENY` 与 CSP `frame-ancestors 'none'` |
| XD-08.20 | 启用跨站请求伪造（CSRF）保护 | 已实现 | `WebOptions.csrf_protection`（默认开启）对全部 `POST` 写入同步验证 `Origin` 同源性及 `X-OFDown-CSRF` 令牌（缺失或跨源返 403） |
| XD-08.21 | 启用 cookie 安全标志（需要 HTTPS） | 已实现 | `WebOptions.secure_cookie`（默认开启）于 HTTPS 场景为会话及免密 CSRF Cookie 自动附加 `Secure` 属性 |
| XD-08.22 | 启用 Host header 属性验证 | 已实现 | `WebOptions.host_validation`（默认开启）拒绝重复/异常 `Host` 请求头并核验绑定地址、回环别名与域名白名单，拦截重绑定攻击 |
| XD-08.23 | 服务器域名 | 已实现 | `WebOptions.server_domains`（最多 32 个主机名）配合 Host 校验精确放行受控域名与反向代理主机名 |
| XD-08.24 | 添加自定义 HTTP 头（headers） | 已实现 | `WebOptions.custom_headers_enabled`（默认关闭）允许开启后为全量 Web 响应附加自定义安全扩展头 |
| XD-08.25 | HTTP 头字段 | 已实现 | `WebOptions.custom_headers`（最多 16 条 `名称: 值`）强制拦截换行/控制字符及 `Set-Cookie`/`CSP`/`X-Frame-Options` 等 20 个受保护响应头覆盖 |
| XD-08.26 | 更新我的动态域名 | 评估后暂缓 | 动态域名 DDNS 需保存第三方账户凭据并定时外报公网 IP，经安全边界评估暂缓并在界面明示 |
| XD-08.27 | 服务 | 评估后暂缓 | 同 `XD-08.26` |
| XD-08.28 | 注册 | 评估后暂缓 | 同 `XD-08.26` |
| XD-08.29 | 域名 | 评估后暂缓 | 同 `XD-08.26` |
| XD-08.30 | 用户名 | 评估后暂缓 | 同 `XD-08.26` |
| XD-08.31 | 密码 | 评估后暂缓 | 同 `XD-08.26` |
