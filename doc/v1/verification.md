# OFDown 验证报告

## 00　1.11.1：浏览器接管消除保存弹窗与确认窗口置前激活

在 `1.11.0` 基线之上，修复浏览器全局自动接管与 Windows 桌面确认窗口激活两项核心交互问题：

- **消除浏览器接管后仍弹出「下载保存文件框」**：修改 `browser/extension/worker.js`，在全局自动接管「确认模式」（`autoStart: false`）下，当 OFDown 桌面端成功打开下载确认窗口并返回 `opened`（或无附加元数据时的 `accepted`）后，立即取消并清理浏览器原下载，不再调用 `suggest()`，彻底阻止 Chrome/Edge 弹出「另存为」保存对话框；同时将 `erase` 单独异常保护，并继续保留离线、繁忙、拒绝、迟到回执（> 2.5s）、已完成文件及自动模式缺 `taskId` 时的安全交还浏览器机制。
- **Windows 弹出下载确认页面强制显示在屏幕最前方**：在 `src/bin/ofdown-host.rs`（非探活、非静默直下场景）与 `src/desktop.rs`（单实例唤醒）中调用 `AllowSetForegroundWindow(ASFW_ANY)` 移交前台激活权；重构 `src/desktop.rs` 窗口置前流程，先填充确认表单再恢复并置前，避免对未最小化的最大化窗口误调用 `set_minimized(false)`，结合 `AttachThreadInput`、短暂 `HWND_TOPMOST` 抬升、`BringWindowToTop`、`SetForegroundWindow`、`SetActiveWindow`、恢复 `HWND_NOTOPMOST` 及 `SwitchToThisWindow` 保底，并增加 80 ms 后的轻量条件复检，确保从后台/最小化/托盘弹出时稳定显示在浏览器正前方且不永久遮挡其他软件。
- **回归与产物校验**：
  - `cargo fmt --check`、全特性与仅 BT CLI 双配置 `cargo clippy --locked --release --all-targets -- -D warnings` 均零警告通过。
  - `node --test tests/browser.cjs`（15/15，新增确认模式取消且不调 `suggest`、繁忙放行与 Firefox 确认模式覆盖）、`python -B tests/test_registration.py`（1/1）、`python -B scripts/roadmap.py --check`（258 条）全部通过。
  - 全量 `--release` 测试：`lib` 43/43、`main` 4/4、`automation` 4/4、`bridge` 3/3、`cli` 3/3、`download` 21/21、`management` 8/8、`parallel` 10/10、`protocols` 6/6、`seeding` 5/5、`torrent` 16/16、`web` 6/6 共 125 项全部通过。
  - 发行包 `dist/OFDown-1.11.1-Windows-x64.zip`（18,215,900 字节，29 项含 `LICENSE`，SHA-256 `2250c98d1cb07bbcf7c717b20d7963f11562a4707a00f7fc50d2cf57e21132f0`）与 `dist/OFDown-1.11.1-Windows-x64.msi`（14,204,928 字节，29 项，SHA-256 `d31a6447914da580b25bb34cafd1bd354f880f73f1b9c39f0eba8c62ac7594bb`）已生成。
  - `tests/test_archive.py dist/OFDown-1.11.1-Windows-x64.zip --http-connections` 通过（29 项）；`tests/test_bt_release.py dist/OFDown-1.11.1-Windows-x64 --previous dist/OFDown-1.11.0-Windows-x64` 通过（停发 7.507s 后恢复，跨版本自 `4,194,304` 字节续传完成，SHA-256 均为 `f1b564c9d9903f64e33d24f951f8edaa818a279faa4c72750c184b70edab15d8`）。源码包散列见发行目录 `OFDown-1.11.1-SHA256SUMS.txt`。
- **当前平台说明**：本版仅构建并验证 Windows x64 便携包、按用户 MSI 与源码包（未做代码签名与扩展商店发布）；Linux / macOS 实机验收与打包待后续在对应环境完成。

## 00　1.11.0：托盘常驻、显式配置文件与 BT 节点发现升级

在 `1.10.1` 基线及 `Cargo.lock` 安全依赖升级（提交 `6f6abca`）之上，完成三项核心体验与引擎升级：

- **默认关闭窗口缩入系统托盘后台运行**：`WindowClose` 默认改为 `AlwaysTray`，`DesktopOptions` 默认更新为 `tray_always: true`、`tray_hint: false`（兼容保留旧库显式配置）；最小化保留任务栏图标，关闭隐藏主窗口并驻留系统托盘，单击/双击托盘图标及二次启动自动还原并置顶前台（`SetForegroundWindow`），右键「保存进度并退出」无活动任务时直接静默退出；新增 `TrayState` 动态同步图标显隐。
- **统一显式配置文件 `config.json` 与默认值展示**：新增 `src/config.rs`，在用户数据目录（支持 `OFDOWN_HOME`）原子维护格式化 `config.json`，完整显式输出全部 12 个分组的默认值（含系统下载目录、`<数据目录>\logs`、`bt_proxy_host: "127.0.0.1"`、可读限速时段等）；代理密码、Web 密码哈希及含查询令牌的订阅/Tracker 地址仍仅加密存库；启动时自动校验并合并手动修改，损坏文件不覆写并安全回退；「设置 → 通用与外观」新增配置文件路径卡片与「打开位置」「复制路径」入口，默认保存目录与日志目录在设置界面显式回显。
- **BT 节点发现与引擎穿透升级（第一档 + 第二档）**：默认 DHT 策略升至 `Dht::Public`（公开任务始终启用，私有种子与 BT 代理下仍强制禁用）、LPD 默认开启，单任务/全局连接预算默认放宽至 `120` / `500`；在线公共列表自动跳过 `ws://` / `wss://` 条目并支持跟随系统代理，预置 `https://cf.trackerslist.com/best.txt`（桌面端无自定义源时自动引导启用，「设置 → BT 与磁力」新增「推荐列表」按钮）；修复公开磁链重建会话时可能丢失额外 Tracker 的问题；启用全局做种与「允许边下边传」后新加 BT/磁力任务自动参与互助上传；内置 5 个全球公共 DHT 引导节点，通过 `DhtCacheGuard` 安全持久化共享 `dht.json` 实现热启动；非代理模式下统一开启 **TCP + μTP** 双协议穿透（代理模式下继续强制禁 UDP/DHT/LPD 防泄漏）。
- **回归与产物校验**：
  - `cargo fmt --check`、全特性与仅 BT CLI 双配置 `cargo clippy --locked --release --all-targets -- -D warnings` 均零警告通过。
  - `node --test tests/browser.cjs`（15/15）、`python -B tests/test_registration.py`（1/1）、`python -B scripts/roadmap.py --check`（258 条）全部通过。
  - 功能代码阶段全量 `--release` 测试：`lib` 43/43、`main` 4/4、`automation` 4/4、`bridge` 3/3、`cli` 3/3、`download` 21/21、`management` 8/8（含新增 `config_json_persists_explicit_defaults_syncs_saves_and_reloads_manual_edits`）、`parallel` 10/10、`protocols` 6/6、`seeding` 5/5、`torrent` 16/16、`web` 6/6 全部通过（`protocols` 在首轮并行负载中曾偶发一次超时，重跑 6/6 通过）。
  - 发行包 `dist/OFDown-1.11.0-Windows-x64.zip`（18,218,779 字节，29 项含 `LICENSE`，SHA-256 `df988d7eafdddd873b2c6575bc0c91aaa19c41fa29d20c5dea4f972b8ce40184`）与 `dist/OFDown-1.11.0-Windows-x64.msi`（14,209,024 字节，29 项，SHA-256 `66317fac20e801c13d53e0c1eef99802683dc4e5337f4edc05be39461060f5e6`）已生成。
  - `tests/test_archive.py dist/OFDown-1.11.0-Windows-x64.zip --http-connections` 通过（29 项）；`tests/test_bt_release.py dist/OFDown-1.11.0-Windows-x64 --previous dist/OFDown-1.10.1-Windows-x64` 通过（停发 7.501s 后恢复，跨版本自 `4,194,304` 字节续传完成，SHA-256 均为 `f1b564c9d9903f64e33d24f951f8edaa818a279faa4c72750c184b70edab15d8`；离线回环夹具显式写入关闭辅助发现的 `config.json`）。源码包散列见发行目录 `OFDown-1.11.0-SHA256SUMS.txt`。
- **当前平台说明**：本版仅构建并验证 Windows x64 便携包、按用户 MSI 与源码包（未做代码签名与扩展商店发布）；Linux / macOS 实机验收与打包待后续在对应环境完成。

## 00　1.10.1 补丁版：1.10.0 评审修复与发行包复验

针对 `doc/project-review-1.10.0.md` 列出的 16 项代码与交付问题完成修复，并同步补齐 `GPL-3.0-only` 许可证（`LICENSE`、`Cargo.toml`、`README.md` 及打包清单）、依赖安全升级与 Web 管理页内联 SVG favicon：

- **P0 核心修复复验**：
  - BT 上传授权撤销（问题 01）：新增实时 `upload_allowed` watch 通道与 `Db::save_progress`（`TransactionBehavior::Immediate` 事务保留库内最新 `allow_upload`）。使用新打包 `dist/OFDown-1.10.0-Windows-x64/ofdown-cli.exe` 复跑原复现脚本 `bt_ctrl2.py task global while`，三组撤权后会话均切为 `upload_enabled = false`，回环节点主动请求 16 KiB 分块收到 **0 字节**，单任务撤权后数据库 `allow_upload` 始终保持 `false` 且成品 SHA-256 校验通过；`bt_ctrl3.py interrupted` 复测撤权并强制终止进程重启后恢复为 `Paused`，`allow_upload = false`、`db = false`。
  - HLS 续传版本校验（问题 02）：按分片记录强 ETag、长度与 SHA-256，续传时通过 `HEAD`（解析 `Content-Length` 响应头）/ 条件 `GET` 核对强 ETag；缺失可靠验证器或版本变更时停止并保留现场。原复现脚本 `hls_resume.py` 两组（无/有预期 SHA-256）均在重验第 1 片时拦截，未请求第 2 片，未发布混合成品。
  - 浏览器回执与建任务脱节（问题 03）：自动接管仅在 SQLite 写入并返回 `taskId` 后回报 `accepted`，确认模式回报 `opened` 保留原下载，扩展端通过共享 `lease.released` 防止迟到回执取消已放行下载并增加重复投递去重。`node --test tests/browser.cjs` 15/15 通过（含确认模式、缺 `taskId`、重复投递与延迟 2.7 秒迟到回执）。
- **Web、自动化、隐私与桌面体验**：
  - Web 页面 CSRF 请求头修复、SQLite 有界分页历史（105 条跨页搜索与删除）、统一 `can_pause` / `pause_disabled_reason`、轮询不覆盖错误提示及内联 SVG favicon：`tests/web.rs` 6/6 通过；使用新发行包在真实无头 Microsoft Edge 中完整跑通登录 + 加入队列（HTTP 200）、无 CSRF 拒绝（HTTP 403）、暂停、继续、取消移除、退出登录，零 404 错误、零 JS 异常。
  - 浏览器登录页 HTML 拦截与 `Referer` 加密最小化（问题 06、07）：`tests/download.rs` 21/21 通过（默认仅发送 Origin，完成后清除 `referrer_sealed`，`login.zip` 返回 `text/html` 时拒绝发布）。
  - 自动化目录失效报错不改盘、监控目录字典序游标分批扫描、RSS 公平缓存与预编译正则、同事务原子入队、`.torrent` 标签修正为「种子附件」、规则导出 v2 脱敏及导入需重新关联（问题 10、11、12、16）：`tests/automation.rs` 4/4 通过。
  - 桌面表头更正为「活跃节点」「已连节点」「完成比例」，动态列排序变化触发重排，已完成页非默认排序提示页内排序（问题 13）。
- **依赖升级与安全审计（问题 08）**：
  - 已升级并锁定：`rustls 0.23.49`、`rustls-webpki 0.103.17`、`serde_json 1.0.157`、`quinn-proto 0.11.19`、`rusqlite 0.44.0`（`libsqlite3-sys 0.41.0`）。离线 `cargo audit --no-fetch` 仅剩上游最新 `librqbit 9.1.0` 间接引入的 `ringbuf 0.4.8`（`RUSTSEC-2026-0293`），待上游发布兼容升级后跟进。
- **回归、冒烟与发行包（问题 09）**：
  - Rust 全量测试：`lib` 39/39、`main` 4/4、`automation` 4/4、`bridge` 3/3、`cli` 3/3、`download` 21/21、`management` 7/7、`parallel` 10/10、`protocols` 6/6、`seeding` 5/5、`torrent` 16/16、`web` 6/6 全部通过；`cargo fmt --check` 与 `cargo clippy --locked --all-features --all-targets -- -D warnings` 均零警告通过。
  - 桌面冒烟 `scripts/smoke.ps1`：通过（对齐 17 项核心新截图清单，第 27 步恢复样例下载并等待 `OFDown-Sample.bin` 完成发布，SHA-256 校验一致）。
  - 路线图 `tests/roadmap.cjs`（Edge）：1440–320 px 全部 6 个视口通过（修复 RFC 4180 CSV 解析对比与 `backlog.csv` 两处裸双引号转义）。
  - 发行包 `dist/OFDown-1.10.1-Windows-x64.zip`（18,074,192 字节，29 项含 `LICENSE`，SHA-256 `9ffa8e6c0113243ad1075590e37c3f25f95d256f48cdb8d39d107505ae7d40c9`）与 `dist/OFDown-1.10.1-Windows-x64.msi`（14,077,952 字节，29 项，SHA-256 `195625246b6b6b015d0a446ecc64226992520665a4a9e4dc74865f51c35915cb`）已重建；`tests/test_archive.py --http-connections`、`tests/test_bt_release.py`（停发 7.509s 后恢复，SHA-256 `f1b564c9d9903f64e33d24f951f8edaa818a279faa4c72750c184b70edab15d8`）、`node --test tests/browser.cjs`（15/15）与 `tests/test_registration.py`（1/1）均通过。源码包散列见发行目录 `OFDown-1.10.1-SHA256SUMS.txt`。
- **待后续独立验收项**：Windows 代码签名、干净环境 MSI 安装/升级/卸载、Chrome/Edge/Firefox 真实全局接管联调与商店发布、Linux/macOS 同版本实机验收及四平台 `SHA256SUMS.txt` 汇总。

## 00　1.9.0 可选的做种与上传

在本地隔离环境中分别验证：全局做种开关及单任务上传权限默认严格关闭，默认模式下载与完成后始终 `disable_upload = true` 且未开启入站监听端口（请求独立做种显式拒绝）；在同时开启全局 `SeedingOptions` 与单任务授权的回环双实例对传测试中，实例 A 完成后自动以 `ReadOnlyFactory` / `ReadOnlyPieces` 只读句柄映射成品并在随机受控端口做种，在移除原始初始种源后由保持默认禁传策略的实例 B 仅通过实例 A 监听端口拉取全量分块并校验 SHA-256 一致，实例 A 精确触发 `1.00x`（千分比 `1000`）分享率上限自动优雅停种回到 `Phase::Done`、释放监听端口且盘上只读成品字节分毫不改；同步验证了常规/备用上传限速时段切换、启用 BT 代理强制禁用入站端口防本机真实 IP 泄漏、部分选文件任务不产生 `.seed` 缓存且禁止独立做种、磁盘成品被外部篡改长度后拒绝启动做种且不删文件、`ReadOnlyPieces::pwrite_all` 显式报错拒写、做种中断崩溃重启后安全恢复 `Phase::Done`、删除完成记录仅清理 `seeds/<id>.seed` 而保留成品，以及 `ofdown-cli seeding-config` / `download --seed` / `seed` / `stop-seed` / `allow-upload` 全链路通过；确认路由器 UPnP 映射已禁止，内置 Tracker 服务端（`XD-09.15..09.16`）与引擎底层槽位/发送缓冲/淘汰算法（`XD-04.10..04.13`、`XD-09.25..09.29`、`XD-09.36..09.37`）沿用默认并在界面明示。

Windows 在 `1.9.0` 最终定稿代码上已完成：`cargo fmt --check`、全特性与仅 BT 双配置 `cargo clippy -D warnings`、`--release` 全量 Rust 回归 `119` 项通过（38 项核心单测 + 4 项桌面单测 + 76 项集成测试含 `tests/seeding.rs` 5 项 + `recovery_matrix` 100 次异常退出矩阵 `[14, 12, 14, 10, 9, 16, 13, 12]`；跳过 `public_https`、`compare_sample` 与 `hundred_thousand_tasks` 3 项可选/大样本忽略项）、浏览器扩展（10/10）与系统注册脚本（1/1）；`smoke.ps1` 跑通 63 步交互并产出 50 张截图（`seeding-settings.png` 与 `bt-settings.png` 均经视觉复核无文字截断或按钮重叠）。`OFDown-1.9.0-Windows-x64.zip`（`17,262,370` 字节）与 `OFDown-1.9.0-Windows-x64.msi`（`13,774,848` 字节）均核对 28 项载荷文件，`test_archive.py`、`test_bt_release.py --previous dist/OFDown-1.8.0-Windows-x64`（自 `1.8.0` 暂停于 4,194,304 字节的任务在 `1.9.0` 原编号续传完成并复现 7.514 秒停发恢复，SHA-256 均为 `f1b564c9...ab15d8`）与 `roadmap.py --check` / `source.py` 全部通过。本机未安装 `playwright-core` / `marked` 且未做 Linux / macOS 交叉构建，故未执行 `tests/roadmap.cjs`、`tests/review.cjs`、`doc/v1/review.html` 离线重建及外部平台包构建。

同环境连续 3 轮性能与资源中位对照（`dist/OFDown-1.8.0-Windows-x64` → `dist/OFDown-1.9.0-Windows-x64`）：

| 测试项 | 1.8.0 实测 | 1.9.0 实测 | 关键说明 |
|---|---:|---:|---|
| `multi-http`（10 × 4 MiB） | 1.0522 s / CPU 0.2812 s / 497 writes | 1.2195 s / CPU 0.2656 s / 495 writes | 峰值工作集 15.802 MB，失败 0 |
| `small-http`（60 × 32 KiB） | 5.7918 s / CPU 0.5938 s / 1876 writes / 5.374 MB | 6.7132 s / CPU 0.5469 s / 1876 writes / 5.374 MB | 峰值工作集 14.647 MB，失败 0 |
| `mixed-bt`（多文件 BT） | 1.9238 s / CPU 0.2656 s / 608 reads / 826 writes | 1.932 s / CPU 0.3438 s / 608 reads / 827 writes | 峰值工作集 16.79 MB，失败 0 |
| 桌面 `benchmark.py`（3 轮中位） | 启动 108.4 ms；空闲 [31.318, 8.163] MB；10 任务峰值 [41.464, 15.708] MB | 启动 94.9 ms；空闲 [31.216, 8.167] MB；10 任务峰值 [41.497, 15.593] MB | **空闲 CPU 0.0%**，完成后回落 [37.794, 12.292] MB |

```powershell
cargo fmt --check
cargo clippy --locked --release --all-features --all-targets -- -D warnings
cargo clippy --locked --release --no-default-features --features bt --all-targets -- -D warnings
cargo test --release --locked --lib -- --test-threads=1
cargo test --release --locked --tests -- --test-threads=1
cargo test --release --locked --lib engine::recovery_tests::recovery_matrix -- --ignored --nocapture
.\scripts\smoke.ps1
.\scripts\package.ps1
python -B tests/test_archive.py dist/OFDown-1.9.0-Windows-x64.zip --bt-selection --http-connections
python -B tests/test_bt_release.py dist/OFDown-1.9.0-Windows-x64 --previous dist/OFDown-1.8.0-Windows-x64
python -B scripts/perf_io.py dist/OFDown-1.9.0-Windows-x64 --rounds 3
python -B scripts/benchmark.py dist/OFDown-1.9.0-Windows-x64 --rounds 3
node --test tests/browser.cjs
python -B tests/test_registration.py
python -B scripts/roadmap.py --check
python -B scripts/source.py
```

![桌面端「做种设置」与单任务上传权限控制](../demo/seeding-settings.png)
![桌面端「BT 与磁力」新增做种设置入口](../demo/bt-settings.png)

## 00　1.8.0 可选的 Web 管理

在本地隔离环境中分别验证：Web 管理默认关闭且仅限 `127.0.0.1:8080`，未设置 8 位以上强密码禁止通过任何入口启用，密码使用 120,000 轮 `PBKDF2-HMAC-SHA256` 加盐派生后与设置同存于 SQLite 加密表 `settings id=8`，停用配置或主服务退出即刻关闭套接字并可立即重绑定端口；实测 HTTP 响应注入 `X-Frame-Options: DENY`、CSP `frame-ancestors 'none'`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、`Cache-Control: no-store` 及合法自定义头（拒绝覆盖 20 项受保护响应头），拦截非白名单 `Host` 头（HTTP 403）、缺 `X-OFDown-CSRF` 或跨源 `Origin`（HTTP 403）及连续错误登录触发 IP 封禁（HTTP 429）；验证了 `bypass_localhost`/`bypass_subnet_auth` 严格基于内核 TCP 真实对端 IP（伪造 `X-Forwarded-For` / `X-Real-IP` 无效返回 401）、受控默认目录加入任务（拒绝 `file://` 并隐藏服务端完整目录）、离线生成 P-256 X.509 v3 PEM 证书链的 `rustls` HTTPS 握手及 `Secure; HttpOnly; SameSite=Strict` Cookie，以及 `ofdown-cli web status|enable|disable|set-password -|config` 命令行闭环；确认 UPnP 外网映射已禁用，外部 Web UI 目录与 DDNS 评估暂缓并在界面明示。

Windows 在 `1.8.0` 最终定稿代码上已完成：`cargo fmt --check`、全特性与仅 BT 双配置 `cargo clippy -D warnings`、`--release` 全量 Rust 回归 `110` 项（35 项核心单测 + 3 项桌面单测 + 71 项集成测试含 `tests/web.rs` 5 项 + `recovery_matrix` 100 次异常退出矩阵 `[14, 12, 14, 10, 9, 16, 13, 12]`；跳过 `public_https`、`compare_sample` 与 `hundred_thousand_tasks` 3 项可选/大样本忽略项）、浏览器扩展（10/10）与系统注册脚本（1/1）；`smoke.ps1` 跑通 61 步交互并产出 49 张截图（含 `web-general.png` 与 `web-security.png`）。`OFDown-1.8.0-Windows-x64.zip`（`17,089,693` 字节）与 `OFDown-1.8.0-Windows-x64.msi`（`13,660,160` 字节）均核对 28 项载荷文件，`test_archive.py`、`test_bt_release.py --previous dist/OFDown-1.7.0-Windows-x64`（自 `1.7.0` 暂停于 4,194,304 字节的任务在 `1.8.0` 原编号续传完成并复现 7.502 秒停发恢复，SHA-256 均为 `f1b564c9...ab15d8`）与 `roadmap.py --check` / `source.py` 全部通过。本机未安装 `playwright-core` / `marked` 且未做 Linux / macOS 交叉构建，故未执行 `tests/roadmap.cjs`、`tests/review.cjs`、`doc/v1/review.html` 离线重建及外部平台包构建。

同环境连续 3 轮性能与资源中位对照（`dist/OFDown-1.7.0-Windows-x64` → `dist/OFDown-1.8.0-Windows-x64`）：

| 测试项 | 1.7.0 实测 | 1.8.0 实测 | 关键说明 |
|---|---:|---:|---|
| `multi-http`（10 × 4 MiB） | 1.1988 s / CPU 0.3594 s / 499 writes | 1.0522 s / CPU 0.2812 s / 497 writes | 峰值工作集 15.737 MB，失败 0 |
| `small-http`（60 × 32 KiB） | 6.7643 s / CPU 0.6719 s / 1876 writes / 5.374 MB | 5.7918 s / CPU 0.5938 s / 1876 writes / 5.374 MB | 峰值工作集 14.66 MB，失败 0 |
| `mixed-bt`（多文件 BT） | 1.9289 s / CPU 0.2969 s / 608 reads / 826 writes | 1.9238 s / CPU 0.2656 s / 608 reads / 826 writes | 峰值工作集 16.626 MB，失败 0 |
| 桌面 `benchmark.py`（3 轮中位） | 启动 156.6 ms；空闲 [31.039, 8.163] MB；10 任务峰值 [41.116, 15.741] MB | 启动 108.4 ms；空闲 [31.318, 8.163] MB；10 任务峰值 [41.464, 15.708] MB | **空闲 CPU 0.0%**，完成后回落 [37.749, 12.161] MB |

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

![桌面端「Web 管理 · 基本与 HTTPS」设置页](../demo/web-general.png)
![桌面端「Web 管理 · 认证与安全」设置页](../demo/web-security.png)

## 00　1.7.0 RSS 与自动化

在本地隔离环境中分别验证：RSS/Atom 经禁止 DTD/XXE 的 `roxmltree` 与仅 HTTPS（回环 HTTP 测试）校验解析，拒绝对条目中的 `file://` 本地协议及参数伪造进行任何命令执行，订阅地址（含私密 passkey）与状态缓存均加密存于 SQLite `settings id=6` 和 `id=7` 且从 `AutomationReport` / `--json` / 日志剥离查询令牌；通过本地带 Basic 认证的模拟 HTTP 代理验证 RSS 抓取直接复用第六阶段全球代理与加密凭据，按通配/线性正则、剧集范围（`1x01-1x04;`）、`REPACK` 修正版升级、指定分类（`视频`）与 `AlwaysPaused` 入队且二次刷新零重复；验证本地 `.torrent` 监控文件夹 `watch scan` 只读预览与 `watch scan --import` 去重导入、`version: 1` 规则 JSON 导出导入与非法路径拦截，以及 `TorrentContentLayout::Subfolder` 将单文件种子包装进子目录发布；实测确认 SMTP 邮件与运行外部程序因安全性暂缓并在界面明示。

Windows 在 `1.7.0` 版本打包后已完成全套代码格式化、全特性与仅 BT 双配置 `cargo clippy -D warnings`、`--release` 全量 Rust 回归（103 项常规测试 + `recovery_matrix` 100 次异常退出矩阵 `[14, 12, 14, 10, 9, 16, 13, 12]`）、浏览器扩展（10/10）与系统注册脚本（1/1）复测；`smoke.ps1` 在 57 步交互中产出 47 张截图（含 `rss-feeds.png`、`rss-rules.png`、`watch-folders.png`）。`OFDown-1.7.0-Windows-x64.zip`（15.60 MB）与 `OFDown-1.7.0-Windows-x64.msi`（12.52 MB）均核对 28 项载荷文件，`test_archive.py`、`test_bt_release.py --previous dist/OFDown-1.6.0-Windows-x64`（自 `1.6.0` 暂停于 4,194,304 字节的任务在 `1.7.0` 原编号续传完成并复现 7.511 秒停发恢复，SHA-256 均为 `f1b564c9...ab15d8`）与 `roadmap.py --check` / `source.py` 全部通过。本机未安装 `playwright-core` / `marked` 且未做 Linux / macOS 交叉构建，故未执行 `tests/roadmap.cjs`、`tests/review.cjs` 及外部平台包构建。

同环境连续 3 轮性能与资源中位对照（`dist/OFDown-1.6.0-Windows-x64` → `dist/OFDown-1.7.0-Windows-x64`）：

| 测试项 | 1.6.0 实测 | 1.7.0 实测 | 关键说明 |
|---|---:|---:|---|
| `multi-http`（10 × 4 MiB） | 1.2014 s / CPU 0.3125 s / 498 writes | 1.1988 s / CPU 0.3594 s / 499 writes | 峰值工作集 15.311 MB，失败 0 |
| `small-http`（60 × 32 KiB） | 6.6630 s / CPU 0.6094 s / 1876 writes / 5.374 MB | 6.7643 s / CPU 0.6719 s / 1876 writes / 5.374 MB | 峰值工作集 14.205 MB，失败 0 |
| `mixed-bt`（多文件 BT） | 1.9322 s / CPU 0.2969 s / 608 reads / 826 writes | 1.9289 s / CPU 0.2969 s / 608 reads / 826 writes | 峰值工作集 16.216 MB，失败 0 |
| 桌面 `benchmark.py`（3 轮中位） | 启动 114.1 ms；空闲 [30.822, 8.139] MB；10 任务峰值 [40.935, 15.888] MB | 启动 156.6 ms；空闲 [31.039, 8.163] MB；10 任务峰值 [41.116, 15.741] MB | **空闲 CPU 0.0%**，完成后回落 [37.573, 12.1] MB |

```powershell
cargo fmt --check
cargo clippy --locked --release --all-features --all-targets -- -D warnings
cargo test --release --locked --lib -- --test-threads=1
cargo test --release --locked --tests -- --test-threads=1
cargo test --release --locked --lib engine::recovery_tests::recovery_matrix -- --ignored --nocapture
.\scripts\smoke.ps1
.\scripts\package.ps1
python -B tests/test_archive.py dist/OFDown-1.7.0-Windows-x64.zip --bt-selection --http-connections
python -B tests/test_bt_release.py dist/OFDown-1.7.0-Windows-x64 --previous dist/OFDown-1.6.0-Windows-x64
python -B scripts/perf_io.py dist/OFDown-1.7.0-Windows-x64 --rounds 3
python -B scripts/benchmark.py dist/OFDown-1.7.0-Windows-x64 --rounds 3
node --test tests/browser.cjs
python -B tests/test_registration.py
python -B scripts/roadmap.py --check
python -B scripts/source.py
```

![RSS 订阅与文章预览](../demo/rss-feeds.png)
![下载规则配置与实时预览](../demo/rss-rules.png)
![监控文件夹多目录去重扫描](../demo/watch-folders.png)

## 00　1.6.0 高级网络、磁盘 I/O 与脱敏日志

在本地隔离环境中分别验证：手动 HTTP 代理 Basic 认证凭据经 DPAPI 加密持久化并在留空密码再保存时保留使用，日志确认记录主域名并剥离令牌、口令与用户路径；BT 启用 SOCKS5 认证代理后配合诱饵 UDP 套接字及高干扰 DHT/局域网设置，通过 `rewrite_torrent_trackers`（保留原 `info` 字节使 `info_hash` 不变）确保零 UDP/DHT/LPD 泄漏并通过代理完成下载；配置含 `127.0.0.1` 的 P2P IP 过滤规则与「同时匹配 Tracker」时零连接阻断，随后停用并保存即顺利完成传输。

Windows 通过 99 项 Rust 测试（含 `--lib` 32 项、`src/main.rs` 3 项、集成测试 63 项与 `recovery_matrix` 100 次异常退出矩阵 `[14, 12, 14, 10, 9, 16, 13, 12]`，另 `hundred_thousand_tasks` 独立通过；跳过 `public_https` 与 `compare_sample` 2 项可选/计时忽略项）。桌面冒烟脚本 `.\scripts\smoke.ps1` 在独立任务库跑通 53 步交互并产出 44 张截图（含 `bt-proxy.png`、`bt-connections-filter.png`、`diagnostics-log.png`）。Windows `bundle` 打包产出 `OFDown-1.6.0-Windows-x64.zip`（15.71 MB）与 `OFDown-1.6.0-Windows-x64.msi`（12.68 MB），均核对 28 个载荷文件；跨版本回环测试显示 `1.5.0` 暂停于 4 MiB（4,194,304 字节）的 BT 任务在 `1.6.0` 用原编号继续完成并复现 7.512 秒停发恢复，SHA-256 均一致；浏览器扩展（10/10）与注册脚本（1/1）通过。Linux x64 / musl CLI / macOS 发行包构建及安装 `marked` 重生成离线 `review.html` 未在本机 Windows 环境执行。

同环境连续 3 轮性能与磁盘 I/O 中位对照（`dist/OFDown-1.5.0-Windows-x64` → `dist/OFDown-1.6.0-Windows-x64`）：

| 测试项 | 1.5.0 基线 | 1.6.0 实测 | 关键说明 |
|---|---:|---:|---|
| `multi-http`（10 × 4 MiB） | 1.1195 s / CPU 0.375 s / 549 writes | 1.2014 s / CPU 0.3125 s / 498 writes | 写系统调用 -9.3%，CPU -16.7%，失败 0 |
| `small-http`（60 × 32 KiB） | 6.4093 s / CPU 0.6875 s / 2236 writes / 5.869 MB | 6.6630 s / CPU 0.6094 s / 1876 writes / 5.374 MB | 写操作 -16.1%，写放大量 -8.4%，CPU -11.4%，失败 0 |
| `mixed-bt`（多文件 BT） | 1.9271 s / CPU 0.2969 s / 615 reads / 834 writes | 1.9322 s / CPU 0.2969 s / 608 reads / 826 writes | 峰值工作集 16.065 MB，失败 0 |
| 磁盘微基准（3 轮中位） | `set_len+fsync` 206.51 ms；`120×8K fsync` 250.93 ms；4K 直写 52.97 ms | `zero_fill` 72.59 ms；免逐文件 110.71 ms；256K 缓冲 **21.31 ms** | 256K 缓冲合并提速 **2.49×**；大文件拒用写零预分配免 100% 写放大 |
| 桌面 `benchmark.py`（3 轮中位） | 启动 111.3 ms；空闲 [30.54, 8.032] MB；10 任务峰值 [38.109, 13.013] MB | 启动 114.1 ms；空闲 [30.822, 8.139] MB；10 任务峰值 [40.935, 15.888] MB | 空闲 CPU 均为 0.0%，完成后回落 [37.22, 12.218] MB |
| 10 万条历史数据库 | — | 冷开启 + 首页 21.083 ms；40 次子串检索 p50 32.29 ms / p95 38.55 ms / max 47.49 ms | 通过全量一致性断言 |

```powershell
cargo fmt --check
cargo clippy --locked --release --all-features --all-targets -- -D warnings
cargo test --release --locked --lib -- --test-threads=1
cargo test --release --locked --tests -- --test-threads=1
cargo test --release --locked --lib engine::recovery_tests::recovery_matrix -- --ignored --nocapture
.\scripts\smoke.ps1
python -B scripts/perf_io.py dist/OFDown-1.5.0-Windows-x64 --rounds 3
python -B scripts/perf_io.py dist/OFDown-1.6.0-Windows-x64 --disk-micro --rounds 3
python -B tests/test_archive.py dist/OFDown-1.6.0-Windows-x64.zip --bt-selection --http-connections
python -B tests/test_bt_release.py dist/OFDown-1.6.0-Windows-x64 --previous dist/OFDown-1.5.0-Windows-x64
```

![Windows BT 代理与本机绑定](../demo/bt-proxy.png)
![Windows BT 连接预算与 IP 过滤](../demo/bt-connections-filter.png)
![Windows 脱敏诊断日志](../demo/diagnostics-log.png)

## 00　1.5.0 桌面行为与文件归档

在隔离任务库先提交一个按类型归档的任务，改默认目录和分类父文件夹后再提交一个。关闭并重开，旧任务仍使用第一条路径，新任务进入新的分类目录。回归覆盖最近目录从旧版单条记录迁移、保留项数、清空、同名种子副本编号及保留原种子与成品。

Windows 桌面冒烟测试检查目录和行为设置的保存与回读。使用实际便携版、隔离任务库和含中文及空格的种子路径，验证第二个 OFDown 实例将系统打开请求交给原窗口，原窗口在确认前不会创建任务。当前用户注册表读写在独立测试键中回归，实际登录启动和 Windows 默认应用由用户选择。测试未改动个人设置。

![保存目录与归档选项](../demo/save-folders.png)

Windows 通过 95 项回归，ZIP 与 MSI 都核对了 28 个文件。Linux 共通过 94 项回归，包含单独复跑通过的区间下载和 BT 套件。离线虚拟机跳过公网 HTTPS 检查。Linux GNU 桌面包通过窗口及系统打开种子的预填实测，GNU 与 musl 命令行都完成离线下载、摘要校验和重启读回。1.4.0 中暂停于 4 MiB 的 BT 任务在 1.5.0 用原编号续传并完成，另复现了约 7.5 秒停发与恢复，两份样本的 SHA-256 均与源文件一致。Apple Silicon 通过全目标全特性编译检查。

```powershell
cargo test --release --locked --all-features -- --include-ignored --test-threads=1
.\scripts\smoke.ps1
python -B tests/test_bt_release.py dist/OFDown-1.5.0-Windows-x64 --previous dist/OFDown-1.4.0-Windows-x64
```

## 00　1.4.0 HTTP 与浏览器接管

在 HTTP 回环夹具中设置两路上限。开始分段后暂停并关闭进程，重开后读取原任务与分段上限，再从已保存的偏移续传。成品字节和 SHA-256 一致。另核对忽略 Range 的服务器、异常区间、ETag 改变、读取中断、启动限速和已有的代理转发。

![Windows 单任务 HTTP 设置](../demo/http-lanes.png)

扩展通过 10 个脚本测试。隔离 Edge 中复测规则保存、预览、同源 HEAD、不携带测试 Cookie、Shift 绕过和桌面不可用时的浏览器回退。该 UI 测试用夹具模拟宿主回执。另以实际本机宿主和隔离 OFDown 服务验证连接探测、确认及忙碌返回。Windows 和 Linux 各通过 91 项完整回归。隔离 Linux 过滤公网 HTTPS。Apple Silicon 完成全目标全特性编译检查。

Windows ZIP 与 MSI 核对了 28 个有效载荷文件。Windows、Linux GNU 和 Linux musl 发行包实际下载本地样例并验证分段设置、成品摘要和重启后状态。Linux 桌面包通过窗口、定时和预填测试。1.3.0 的 BT 任务暂停于 4 MiB 后，1.4.0 能用原任务编号续传，成品摘要与源文件一致。Firefox 新版扩展已在隔离环境临时加载，设置页与浏览器原生宿主的完整端到端复测尚未通过。Firefox 来源及清单已用实际宿主帧回归。

固定四路轮询在独立限速、首段延迟和总出流限制三个合成场景中，分别用时 0.898、1.440 和 2.470 秒。自适应分段用时 1.569、1.929 和 2.656 秒。两种方案摘要一致。总出流受限时差距较小，固定轮询所需峰值连接较高，正式版继续采用自适应分段。

```powershell
cargo test --release --locked --test parallel --test bridge -- --test-threads=1
node tests/extension-ui.cjs
python -B tests/test_archive.py dist/OFDown-1.4.0-Windows-x64.zip --http-connections
```

## 00　1.3.0 慢任务让位与限速

在同机受控环境设置总并行数为 1。备用全局限速和单任务限速分别生效时，无数据的 BT 保留工作位置。解除限速、经过观察期后，BT 保存进度并让位，排队中的普通下载完成。原始节点恢复后，BT 回到队尾并完成，同一任务的成品字节和 SHA-256 均与源文件匹配。额外回归覆盖独立的磁链探测上限、手动优先、暂停和跨午夜的限速窗口。

![BT 队列控制与慢任务让位](../demo/bt-queue.png)

![每日备用限速，示例从 23:00 至次日 07:00](../demo/rate-plan.png)

Windows 便携包运行回环样本时，常规、64 KiB/s 备用、128 KiB/s 按时段三组耗时分别为 0.44、6.18、3.32 秒，三个 SHA-256 一致。1.2.0 的整包任务暂停于 4 MiB 后，新版复用原任务完成。Windows 通过 90 项回归，Linux 通过 88 项完整回归，其中两边各通过 14 项 BT 专项。Linux 虚拟机过滤公网 HTTPS。Apple Silicon 通过全目标全特性编译检查。

```powershell
cargo test --release --locked --test torrent -- --test-threads=1
python -B tests/test_download_rate.py dist/OFDown-1.3.0-Windows-x64
```

## 00　1.2.0 种子选文件与续传

选文件验收使用本地测试种子和隔离的任务库。测试种子含影片、字幕和两个附加文件。在目录浏览和命令行阶段先核对元数据清单。部分下载开始后暂停并重开。原路径换成另一份有效种子时，任务因信息哈希变化而停止。换回原种子后，同一任务继续下载。完成校验时只发布影片和字幕，已有同名目录及其中的文件保持原样。

临时数据长度按所选内容与共享边界分块计算。下载进度只计入已校验的所选文件字节。最后重新核对所需完整分块，并按清单编号顺序计算成品 SHA-256。

![Windows 桌面选择字幕并查看合计大小](../demo/bt-file-selection.png)

Windows 完整回归通过 85 项。Linux 隔离虚拟机通过 84 项，仅过滤公网 HTTPS。两边各通过 12 项 BT 专项。Windows 便携 ZIP 和 MSI 核对了归档内容。Linux GNU 桌面包在隔离虚拟机中通过窗口和命令行启动测试，GNU 与 musl 两种 CLI 均通过清单编号、错误信息哈希和仅添加验证。Apple Silicon 完成编译检查。

用 1.1.0 下载并在 4 MiB 处暂停，1.2.0 复用同一任务编号续传并完成。分别复测了节点停发约 7.5 秒后的恢复与成品检验。两份文件的 SHA-256 都等于源文件。

```powershell
cargo test --release --locked --test torrent -- --test-threads=1
.\scripts\smoke.ps1
python -B tests/test_archive.py dist/OFDown-1.2.0-Windows-x64.zip --bt-selection
```

## 1.1.0 历史验证

**本地验收 · 2026-12-16 至 12-17 · 版本 1.1.0**

Windows x64 与 Linux x64 已生成可运行包。1.1.0 的重点为磁力找源、真实断流诊断和旧任务兼容。第 01、02 节记录本轮结果，第 03 至 08 节保留历史基线，第 09 节提供复测命令。

## 01　1.1.0 平台与回归

| 目标 | 本轮结果 | 覆盖与边界 |
|---|---|---|
| Windows x64 | 84 通过，0 失败，0 跳过 | Rust 完整回归含 26 个库用例、1 个桌面单测与 57 个集成用例。运行了公开 HTTPS 连通性测试 |
| Linux x64 GNU | 83 通过，0 失败，1 个过滤 | QEMU 虚拟机只启用回环网络，过滤了公开 HTTPS 测试。11 项 BT 集成测试均通过 |
| Windows 原生桌面 | 冒烟通过，33 张状态截图 | 独立任务库，覆盖设置、列表预览、旧磁链确认、节点停发和恢复、常用对话框和键盘操作 |
| Windows 无默认特性 | 15 个常规库测试通过，3 个长测未运行 | 默认功能版的完整回归另行执行。全特性与无默认特性两个配置均通过 Clippy 警告视为错误检查 |
| 扩展与注册脚本 | 7 个扩展用例、1 个参数化注册用例通过 | 复测本机宿主、浏览器回退和模拟注册流程。真实浏览器跨端结果见历史基线 |
| macOS Apple Silicon | 全目标、全特性 `cargo check` 通过 | 此处只验证编译检查。没有 macOS 安装包、原生链接和实机测试结果 |

两套完整回归都覆盖 100 次进程异常退出后的恢复、十万条历史数据、HTTP 区间并发、FTP、HLS、命令行和任务队列。受控恢复验证模拟进程退出，未模拟掉电或介质损坏。

| 交付文件 | 结果 |
|---|---|
| Windows ZIP 15.13 MB、MSI 12.24 MB | 各 22 个文件，ZIP 内容与 MSI 解包结果已核对。便携包另测独立目录、中文路径、同名下载、标准输入、重开及 SHA-256 |
| Linux GNU 桌面及 CLI 21.98 MB | 22 个文件，在隔离环境和 Xvfb 中运行，验证本机样例下载、定时任务与链接预填 |
| Linux musl 静态 CLI 6.63 MB | 4 个文件，在隔离 Linux 下实际解包并运行样例与命令行验收 |
| 源码与两个独立 HTML | 源码归档按清单逐文件重读。手册与路线图均嵌入截图。路线图核对 258 个唯一编号、9 个阶段、11 条结果和 77 个实测点 |

容量按十进制 MB 计算。Windows 使用 `bundle`，Linux 使用 `release`。WiX 的 ICE91 提示涉及按用户安装的路径，Linux 交叉链接器提示忽略已弃用的优化参数。没有在用户系统安装、升级或卸载 MSI，产物未做发行签名。

## 02　1.1.0 找源与断流实测

**找源**　模拟原始 Tracker 不提供节点，公开资源通过手工补充来源或显式订阅的缓存完成。独立用例验证 PeX 介绍节点和仅限本机的组播发现。已知私有种子和未授权且尚未获取元数据的磁链没有请求额外 Tracker 或在线列表。列表测试覆盖去重、重定向、截断、无效编码、两种超限响应、并发更新、失败保留和重启读取。

**误授权**　正常私有节点会拒绝交换元数据。另用一个仅在本机返回私有元数据的模拟节点，验证误授权时在下载正文前停止，清除授权并保留私有标记。重启后改用尚未缓存的新订阅源，并打开公开任务 DHT 及局域网发现。再次尝试同一任务时，备用 Tracker 和订阅源请求数均为零。

**测速**　Windows 本机节点发送 12,582,775 字节的合成文件，分块大小为 4 MiB。第 0.539 秒已观测到接收，第 4.782 秒首次观察到完整分块通过校验。第 6.281 秒让节点停发，第 10.511 秒活跃数和速度均为零，连接数仍为 1。第 13.809 秒恢复发送，第 14.111 秒速度已恢复到 216 KiB/s。第 23.185 秒观察到完成。77 个采样点保存在源码包 `doc/roadmap/transfer.csv`，独立路线图可逐点查看。

![停发期间仍有连接，曲线回落到零](../demo/bt-waiting.png)

![恢复接收后速度回升，进度仍按整块校验更新](../demo/bt-active.png)

**兼容**　用 1.0.1 在临时任务库下载至 4,194,304 字节并暂停。1.1.0 读回同一个任务 ID、暂停状态和进度，继续至完成，没有重复建任务。已完成记录未保留原链接与即时统计。两次成品独立计算的 SHA-256 均为 `f1b564c9d9903f64e33d24f951f8edaa818a279faa4c72750c184b70edab15d8`。

**发行包复测**　12 月 17 日使用 `tests/test_bt_release.py` 另建仅回环的测试节点。Windows 便携包、Linux GNU 与 musl 包、在独立目录中从源码重建的 Windows 程序，各完成一次停发恢复和一次跨版本续传，8 份成品的 SHA-256 一致。四次跨版本测试均在 1.0.1 暂停于 4 MiB，切换到 1.1.0 后同一任务完成。Windows 的空目录构建只复用了本机的依赖源码缓存。两个离线 HTML 文件和源码包在独立目录重建后与原件的 SHA-256 一致。

截图来自原生界面自动化用例，采用单独的受控节点。测试没有测量公网 DHT 找源率、真实公网磁链提速或跨设备组播可用性。连接上节点后，是否能连续收到所需分块仍取决于对端和链路。

## 03　历史基线 · 平台与产物

**1.0.1 · 2026-12-14**　以下六节保留旧版实测。1.0.0 的浏览器与性能基线另有标注。

| 目标 | 产物 | 验证到哪一步 |
|---|---|---|
| Windows x64 | ZIP 14.94 MB，MSI 12.11 MB | 本机运行、原生窗口、托盘唤回、CLI、归档校验和 MSI 内容提取。未在用户系统执行安装、升级或卸载 |
| Linux x64 GNU | 桌面和 CLI 压缩包 21.74 MB | 隔离 Linux 内核、glibc 用户空间与 Xvfb 窗口实测，完成下载、定时和链接预填。浏览器与 SSH 的独立端到端结果沿用 1.0.0 基线 |
| Linux x64 musl | 独立 CLI 压缩包 6.58 MB | 隔离 Linux 下解包运行，完成独立下载、常驻服务控制、同名保护和权限检查 |
| macOS Apple Silicon | 源代码和本机构建脚本 | `aarch64-apple-darwin` 全目标全特性 cargo check 通过。Windows 上进一步链接 CLI 时缺少 Apple SDK 和 iconv 系统库。无 macOS 可执行包，未验证实机窗口、浏览器、文件标记和系统集成 |

Windows 产物使用 `bundle` 配置，Linux 产物使用 `release`。容量按 1 MB 等于 1,000,000 字节计算。Windows ZIP 和 MSI 各包含 22 个文件，Linux 桌面包 22 个、CLI 包 4 个。脚本重读压缩包并核对内容与权限，Windows 还用 WiX 的 dark 提取 MSI 内所有文件核对。WiX 的 ICE91 提醒文件位于按用户安装的目录，本包只为当前用户安装。Windows ZIP 还在含中文和空格的独立目录里从标准输入启动下载，覆盖同名自动编号、内容校验和重启后状态读取。

![Linux 虚拟机中运行的 OFDown，已完成本地下载并保留定时任务](../demo/linux.png)

## 04　历史基线 · 自动化回归

| 套件 | 结果 | 覆盖范围 |
|---|---|---|
| Windows Rust 完整套件 | 71 通过，0 失败，0 跳过 | 20 个库测试、1 个桌面单测、50 个集成测试。含用于模拟中止的子进程辅助入口 |
| Linux Rust 扩展套件 | 70 通过，0 失败，1 个过滤 | 包含恢复矩阵、十万条记录、自动分段计时和种子损坏恢复。隔离虚拟机没有外部网络，只过滤了公开 HTTPS 连通性用例 |
| 原生桌面冒烟 | 通过，生成 27 张状态截图 | 录入、键盘操作、深浅模式、紧凑布局、下载与暂停、批量输入、计划、设置和弹窗 |
| JavaScript 扩展 | 7 通过 | 地址校验、消息投递、页面接管和浏览器回退 |
| 注册脚本 | 1 个参数化用例通过 | 隔离目录内模拟 Linux 与 macOS 三种浏览器的注册、重复执行、注销与路径保护 |
| 静态检查 | 通过 | Rust 格式化、Windows 所有目标和特性 Clippy 警告视为错误、macOS 交叉编译检查 |

**关键场景**

- HTTP 检查错误区间、重复响应头、弱验证器、重定向变化、正文截断、版本变化、重名竞争、重试间隔和摘要错误。还执行了一次公开 HTTPS 连通性测试。并行专项包含 32 路区间重组、异常探测回落、全局连接名额和首段延迟。
- 模拟服务端验证 FTP 的被动传输、条件续传与最终确认。HLS 覆盖主列表、相对地址、初始化段、隐式区间、分片中断和不支持的列表。BT 使用本地测试节点验证单文件、目录和磁力获取元数据。暂停种子后更换元数据会进入需处理且保留原始字节，恢复原种子并损坏一块本地数据后可重新验证和补齐，最终摘要一致。没有把公网节点可用性作为通过条件。
- Windows 和 Linux 分别在 8 个阶段强制终止独立写入进程各 100 次，各阶段次数依次为 14、12、14、10、9、16、13、12。覆盖写入、文件同步、数据库提交、协议收尾、改名前后和末字节边界。每次重新打开并校验。另测多文件目录恢复时的文件身份、名称和内容变化。未测试突然掉电或损坏磁盘。
- Windows 发行程序用 1,000 条模拟历史启动到托盘。手动信号让样例任务暂停在 655,360 字节，再次启动桌面命令唤回原窗口，关闭重开后进度一致。继续至 16,777,216 字节后独立计算的 SHA-256 与预期相符。
- 1.0.0 基线测试中，在无外部网卡的 Linux 虚拟机里，以两个临时用户和预置主机公钥运行 OpenSSH 客户端和服务端。远端通过标准输入接收地址，保存含空格文件名，校验文件及密钥权限。该结果未覆盖跨公网链路和 SSH 跳板。

## 05　历史基线 · 磁力下载与分块测速

Windows 使用隔离的任务库和本机单个做种节点，传输一份 12,582,775 字节的合成文件。分块大小为 4 MiB，节点上传限制为 768 KiB/s。通过本地 CLI 读取与桌面共用的任务状态。表中仅统计启动 2 秒后至结束前 1 秒处于下载中的采样，保留启动、收尾和校验状态的原始记录见源码包 `doc/v1/bt-speed.csv`。

| 客户端 | 零速采样 / 下载中采样 | 速度中位数 | 总用时 |
|---|---:|---:|---:|
| 1.0.0，不限速 | 45 / 47 | 0 KiB/s | 16.484 秒 |
| 1.0.1，不限速 | 0 / 48 | 768.47 KiB/s | 16.567 秒 |
| 1.0.1，限速 256 KiB/s | 0 / 161 | 256.69 KiB/s | 49.613 秒 |

旧版按完整分块校验进度测速。两次校验之间即使有数据传入，速度也会长时间显示为零。新版在第 0.446 秒就测到接收量，第 4.692 秒首次观察到已校验的完整分块。两版不限速时的总耗时相近。这项修复让测速反映接收过程，公网下载速度仍取决于节点与链路。

另一次测试在第 6.26 秒让节点停止发送，保持连接。第 10.58 秒采样时速度已归零，界面显示「等待数据」。第 13.78 秒恢复发送，第 14.36 秒采样时已重新显示速度。四次下载均完成，SHA-256 均与源文件一致。自动回归还分别验证了磁力链接和本地种子在首个 4 MiB 分块校验前就有多次非零测速。

![测试节点停止发送后，窗口显示等待数据，仍有 1 个连接](../demo/bt-wait.png)

## 06　历史基线 · 浏览器链路

下表记录 1.0.0 的浏览器端到端基线。1.0.1 复测了扩展脚本、注册脚本、原生宿主与桌面接收流程。

| 浏览器 | 结果与边界 |
|---|---|
| Chromium 150 / Linux | 隔离环境加载真实扩展及本机宿主。手动发送链接，确认前任务列表为空。启用当前页接管后点击本地文件，桌面确认，16 MiB 完成且摘要一致 |
| Firefox ESR 140 / Linux | 临时载入扩展，原生消息投递成功。确认前任务列表为空，第二次发送得到忙碌反馈 |
| Edge / Windows | 单独测试配置加载发行包扩展。验证错误输入、未注册宿主和受限页面提示。未改动真实浏览器配置或系统注册表 |
| Google Chrome | 复用 Chromium 扩展和宿主。未在品牌版 Chrome 上独立执行完整投递 |

![Chromium 中的 OFDown 扩展](../demo/chromium.png)

![Chromium 投递后，桌面端显示待确认表单](../demo/chromium-prefill.png)

![Firefox 扩展获得本机接收回执](../demo/firefox.png)

## 07　历史基线 · Windows 性能

本节为 1.0.0 的性能基线。1.0.1 的磁力测速与中断恢复结果见第 05 节。

测试环境为 Windows 11 x64，系统构建 26300，Intel Core i9-13900HX，32 个逻辑处理器，32 GB 内存。以发行版主进程的工作集和私有提交量分别记录内存。测试辅助服务器和短命 CLI 客户端不计入主进程。没有把共享映射页等同于独占开销。

### 持续采样

每个场景使用独立临时数据目录和 1,000 条已完成历史，三个场景并行测量。每轮新进程预热 60 秒，随后按 1 Hz 采集 300 次。单流由回环 HTTP 服务按约 512 KiB/s 发送，结束后逐文件计算摘要。表格中同一格按「工作集 / 私有提交量」排列，单位为 MB。

| 场景 | 第一轮 P95 | 第二轮 P95 | 第三轮 P95 |
|---|---:|---:|---:|
| 主窗空闲 | 32.043 / 8.806 | 33.411 / 8.753 | 34.005 / 8.962 |
| 托盘启动 | 26.411 / 3.777 | 26.415 / 3.748 | 26.415 / 3.727 |
| 单流下载 | 34.869 / 9.826 | 34.865 / 9.863 | 36.270 / 10.572 |

按原始目标把工作集和 30 / 20 / 45 MB 相比，主窗空闲和托盘均超出预算，单流达标。按后续技术方案以私有提交量为主指标，三个场景均在对应预算内。测试采用同机回环和主进程计数器，未采集整个进程树与显存。

主窗三轮的平均 CPU 占整机比例分别为 0%、0.00016% 和 0.0153%，托盘三轮均为 0%，零值表示未超过计数器分辨率。单流采样峰值最高为 36.43 / 10.60 MB。原始数据保存在源码包 `doc/v1/measurements.csv`，每行记录一个采样点，共 2,700 行。应用程序的 SHA-256 为 `c2ed99f493bd7d0ffb907b480dd030c5cc58fe757a9582a5c04074629e49e01a`。

### 并发、启动和历史

- 短测使用五个不同的回环地址，每个同时运行两个任务。每轮验证 1 个单流文件和 10 个并发文件，均为 4 MiB，3 轮共 33 个成品。单任务采样峰值的中位数为 33.60 / 8.91 MB，十任务为 37.16 / 12.76 MB。十任务低于 80 MB 的原始预算。该场景单独运行，未预置历史。
- 1,000 条历史、20 次暖启动，从创建进程到窗口响应消息，中位数 45.0 ms，P95 为 75.5 ms，最大 77.6 ms。没有清空系统文件缓存，不据此推断冷启动或首帧绘制时间。
- 100,000 条模拟历史下，重新打开数据库、加载活动任务和首个历史页共用 16.94 ms。40 次子串查询的中位数为 24.04 ms，P95 为 25.68 ms，最大 30.31 ms。该测试包含系统缓存的影响。另一次与源码编译并行时，加载耗时 33.47 ms，查询 P95 为 54.49 ms。
- 内置 16 MiB 样例对每路连接人为限速。单流 10.862 秒，自动分段 3.576 秒，最高 4 路，两份文件摘要一致。此结果用于验证策略，不能据此外推公网加速比例。

## 08　历史基线 · 交付手册

将生成的单文件 HTML 复制到独立目录，关闭网络，用 Edge 在 320、390、768、881、970、1,440 像素宽度分别打开六份文档。检查所有嵌入截图加载、章节跳转和横向溢出。搜索、键盘导航、原尺寸查看、主题切换和打印当前文档均通过。测试未发起外部请求。

源码包包含锁文件、源代码、脚本、测试、设计和验收资料。Windows 上从独立目录使用本地依赖缓存离线构建并回归。另从解压目录重建单文件手册、重新打出源码压缩包，对比归档 SHA-256，确认没有混入工作区的缓存、下载任务或用户配置。

## 09　复测方法

以下命令在仓库根目录执行。常规测试使用本地夹具，完整专项还会访问 `https://example.com/`，执行中止恢复和大数据量基准。桌面脚本在临时目录内使用独立任务库。长测的日志文件应为新路径。

```powershell
cargo test --release --locked
cargo test --release --locked --test torrent -- --test-threads=1 --nocapture
cargo test --release --locked -- --include-ignored --nocapture --test-threads=1
node --test tests/browser.cjs
python -B scripts/roadmap.py --check
node tests/roadmap.cjs
node scripts/review.cjs
node tests/review.cjs
python -B tests/test_registration.py
python -B tests/test_archive.py dist/OFDown-1.1.0-Windows-x64.zip
python -B tests/test_bt_release.py dist/OFDown-1.1.0-Windows-x64 --previous dist/OFDown-1.0.1-Windows-x64
.\scripts\smoke.ps1
cargo build --profile bundle --locked
python -B scripts/benchmark.py target/bundle --rounds 3
python -B scripts/profile_windows.py target/bundle --phase startup --rounds 20
python -B scripts/profile_windows.py target/bundle --phase restore
python -B scripts/profile_windows.py target/bundle --phase main --rounds 3 --log target/main.jsonl
python -B scripts/profile_windows.py target/bundle --phase tray --rounds 3 --log target/tray.jsonl
python -B scripts/profile_windows.py target/bundle --phase single --rounds 3 --log target/single.jsonl
```

网页回归使用 Playwright Core 与 Chromium 系浏览器，手册生成使用 marked。平台包齐备后运行 `python -B scripts/source.py --index`。工作区里的 `dist/OFDown-1.1.0-SHA256SUMS.txt` 与 `dist/SHA256SUMS.txt` 包含 4 个程序包、源码压缩包、手册和路线图共 7 份文件的摘要。Windows 上可用 `Get-FileHash -Algorithm SHA256` 复核。校验清单能帮助发现复制损坏，无法代替发行签名。

正式发布前仍需完成 macOS 实机验证、发行签名及公证、扩展商店审核、真实安装升级与回滚、冷启动、持续帧率、千兆网络和 24 小时稳定性测试。当前交付不包含这些结论。第三方依赖清单随平台包提供，项目本身的开源授权尚未由所有者指定。

[产品文档](product.md)　[设计文档](design.md)　[技术文档](technical.md)　[使用指南](guide.md)
