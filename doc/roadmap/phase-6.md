# 第六阶段验收记录 · OFDown 1.6.0

**验收版本 1.6.0 · 覆盖范围：阶段 06 全部 65 条（P2 高级网络与磁盘性能） · 本机平台：Windows x64**

本阶段围绕本地磁盘 I/O 与写放大优化、默认关闭的严格脱敏诊断日志、HTTP(S)/BT 代理认证（含加密凭据持久化与 BT 代理防直连 IP 泄漏隔离）、HTTP/HLS 本机出口 IP 绑定，以及 BT 全局/单任务连接预算与 IP/Tracker 规则过滤完成交付，并对 XDown 第六阶段涉及 `librqbit` 底层与高级策略的全部 65 条对照项逐一完成实测评估与安全取舍。

> Linux x64 / musl CLI / macOS 发行包与跨平台运行未在本次本地 Windows 会话执行交叉构建，需在对应宿主平台分别验证后汇总发行索引。

![BT 代理与本机出口 IP 绑定](../demo/bt-proxy.png)
![BT 连接预算与 IP 规则过滤](../demo/bt-connections-filter.png)
![默认关闭且严格脱敏的本地诊断日志](../demo/diagnostics-log.png)

## 01　三轮 I/O 与性能基准对比（1.5.0 → 1.6.0）

在同一 Windows 11 测试机上，使用同一份 `dist/OFDown-1.5.0-Windows-x64`（基线）与正式 `bundle` 构建的 `dist/OFDown-1.6.0-Windows-x64` 对照运行 `scripts/perf_io.py` 与 `scripts/benchmark.py`（各连续 3 轮取中位数，0 失败）：

### 本地回环吞吐与系统调用基准（`scripts/perf_io.py`，3 轮中位）

| 场景 | 指标 | 1.5.0 基线 | 1.6.0 实测 | 变化与结论 |
|---|---|---|---|---|
| 多任务并行 HTTP（10 × 4 MiB） | 耗时 / CPU | 1.1195 s / 0.3750 s | 1.2014 s / 0.3125 s | CPU 降 16.7%，耗时持平于 ~1.2 s，失败 0 |
| 多任务并行 HTTP（10 × 4 MiB） | 写操作 / 写入量 | 549 ops / 42.612 MB | 498 ops / 42.612 MB | 写系统调用降 9.3%，峰值内存 15.151 MB |
| 小文件密集 HTTP（60 × 32 KiB） | 耗时 / CPU | 6.4093 s / 0.6875 s | 6.6630 s / 0.6094 s | CPU 降 11.4%，失败 0 |
| 小文件密集 HTTP（60 × 32 KiB） | 写操作 / 写入量 | 2236 ops / 5.869 MB | 1876 ops / 5.374 MB | 写操作降 **16.1%**，总写入字节降 **8.4%** |
| BT 多文件目录（本地回环） | 读 / 写操作 | 615 reads / 834 writes | 608 reads / 826 writes | 耗时 1.9322 s，峰值工作集 16.065 MB，失败 0 |

### 磁盘底层微基准（`--disk-micro --rounds 3` 中位数）

| 测量项 | 方法 A | 方法 B | 实测对比与工程取舍 |
|---|---|---|---|
| 64 MiB 文件空间预置 | `set_len + fsync`：206.51 ms | `zero_fill + fsync`：72.59 ms | 写零虽在空文件小测试中耗时更短，但大文件会产生 100% 写放大；`SetFileValidData` 在 Windows 需管理员特权，故维持逻辑 `set_len` + 空间检查（`XD-03.07`） |
| 120 × 8 KiB 小文件落地 | 逐文件 `fsync`：250.93 ms | 仅末尾校验免中间态：110.71 ms | 约 2.27 倍差距；OFDown 在 HTTP ≤ 512 KiB 首次写入前跳过中间 `db.save`，并保留完成前校验和强持久提交（`XD-09.03`） |
| 16 MiB（4 KiB 小块写） | 无缓冲直写：52.97 ms | 256 KiB 缓冲合并：21.31 ms | 约 **2.49 倍**提速；已通过 `BufferedWriter` 接入 `engine.rs` 与 `stream.rs`（`XD-09.23`） |

### 桌面内存与 10 万条历史查询基准（`scripts/benchmark.py` & `--ignored hundred_thousand_tasks`）

- **桌面进程 3 轮中位（1.5.0 → 1.6.0）**：窗口出现 `111.3 ms → 114.1 ms`、空闲 CPU `0.0% → 0.0%`、空闲内存 `[30.54, 8.032] MB → [30.822, 8.139] MB`、单任务峰值 `[34.165, 8.864] MB → [34.91, 9.253] MB`、10 任务峰值 `[38.109, 13.013] MB → [40.935, 15.888] MB`（单流各持 256 KiB 写缓冲，完成后回落 `[37.22, 12.218] MB`）。
- **10 万条历史库**：冷开启 + 活跃载入 + 首页 `21.083 ms`；40 次随机子串检索 `p50 32.2869 ms`、`p95 38.5492 ms`、`max 47.485 ms`。

## 02　核心新增能力与安全实现边界

- **本地磁盘 I/O 与无锁并发随机读写**：
  - `src/engine/bt/storage.rs` 将 BT 磁盘后端从全局互斥锁 + 游标 `seek` 改造为 `Arc<RwLock<Option<File>>>` + 平台位置随机读写（Windows `seek_read`/`seek_write`、Unix `read_at`/`write_at`）；`src/engine/bt.rs` 仅在已校验字节或已接收字节推进时触发 3 秒定期检查点并升级校验缓冲至 1 MiB；`src/engine/bt/tree.rs` 增加 `checked_dirs` 父目录安全检查缓存并使用 512 KiB 复制缓冲。
  - `src/engine.rs`、`src/engine/stream.rs` 新增 256 KiB `BufferedWriter` 合并小块写入（每 250ms 上报进度、检查点、暂停与错误时同步冲刷内核句柄以维持强恢复一致性），`prepare()` 空新文件跳过冗余 `sync_all`，≤ 512 KiB 首次 HTTP 任务省去写入前额外 `db.save`。
  - `src/store.rs` 对 `user_version > 0` 已建库仅下发连接级 `PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;`，跳过冗余结构校验与全局 `WAL` 写操作。
- **默认关闭的严格脱敏诊断日志（`src/logging.rs`）**：
  - 支持启用/停用、常规绝对目录校验（默认数据目录下 `logs`）、按单文件大小阈值（16–65536 KiB）轮转备份（`ofdown-YYYYMMDD-HHMMSS.log`）及按天/月保留时长（1–365）自动清理旧备份。
  - 通过 `sanitize_source` 与 `sanitize_message` 剥离查询参数、签名令牌、用户名密码、节点 IP 及本机用户目录，磁力仅记录前 8 位散列前缀，长度限 480 字符。
- **加密代理认证与 BT 防泄漏隔离（`src/network.rs`、`src/engine/bt/sources.rs`）**：
  - HTTP(S)/HLS 代理用户名和密码及 BT SOCKS5/SOCKS5h 代理凭据统一使用平台安全机制（Windows DPAPI 等）加密存储于 SQLite `settings` 表 `id=5` 行；不写入普通配置、任务记录、`Snapshot`、`--json` 或日志，留空密码保存支持沿用已存加密密码。
  - 启用 BT SOCKS5/SOCKS5h 代理时强制禁用 UDP Tracker、DHT 与局域网发现（LPD），并通过保留原始 `info` 字典字节不变的 `rewrite_torrent_trackers` 改写传入引擎的临时种子字节（确保 `info_hash` 不变同时杜绝 `librqbit` 擅自发起直连 UDP 通告）；如无可用 HTTP(S) Tracker 或预设节点，向界面返回明确提示。
  - 支持 HTTP(S)/HLS 出口本机 IP 绑定（仅作用于 `reqwest::ClientBuilder::local_address`；Windows 下不对 BT 绑定网卡并在 UI 明示）。
- **BT 连接预算与 IP/Tracker 规则过滤**：
  - 按当前活跃 BT 任务数均分全局连接上限（10–1000）并与单任务上限（4–200，最低保留 4）共同约束 `SessionOptions::peer_limit`。
  - 支持单 IP、CIDR（IPv4/IPv6）、起止区间与 `描述:start-end` P2P 规则文本及手动黑名单（最多 256 条，文件不大于 16 MiB、拒绝符号链接/重解析点），统一规范为 `ip-filter.p2p` 并支持设置面板一键「重载」；勾选「同时匹配 Tracker」时同步拦截地址字面量或主机解析 IP（`Socks5h` 下不做本地 DNS 解析）命中的 Tracker。

## 03　复测命令（Windows）

```powershell
cargo fmt --check
cargo clippy --locked --release --all-features --all-targets -- -D warnings
cargo test --release --locked --lib -- --test-threads=1
cargo test --release --locked --tests -- --test-threads=1
cargo test --release --locked --lib engine::recovery_tests::recovery_matrix -- --ignored --nocapture
cargo test --release --locked --lib store::tests::hundred_thousand_tasks -- --ignored --nocapture
.\scripts\smoke.ps1
.\scripts\package.ps1
python -B tests/test_archive.py dist/OFDown-1.6.0-Windows-x64.zip --bt-selection --http-connections
python -B tests/test_bt_release.py dist/OFDown-1.6.0-Windows-x64 --previous dist/OFDown-1.5.0-Windows-x64
python -B scripts/perf_io.py dist/OFDown-1.5.0-Windows-x64 --rounds 3
python -B scripts/perf_io.py dist/OFDown-1.6.0-Windows-x64 --disk-micro --rounds 3
python -B scripts/benchmark.py dist/OFDown-1.6.0-Windows-x64 --rounds 3
node --test tests/browser.cjs
python -B tests/test_registration.py
```

## 04　第六阶段 65 条设置逐项交付对照

| XDown 编号 | 原设置名称 | 处理结论 | 1.6.0 实测与实现结果 |
|---|---|---|---|
| XD-01.23 | 日志文件 | 已实现 | `LogOptions.enabled` 默认关闭；在「设置 → 下载 → 桌面行为 → 诊断日志」及 `logging.rs` 控制脱敏落盘 |
| XD-01.24 | 日志保存路径 | 已实现 | `LogOptions.folder` 可指定已存在的常规绝对目录，留空使用数据目录下 `logs` 文件夹 |
| XD-01.25 | 大于指定大小时备份日志文件 | 已实现 | `LogOptions.rotate_on_size`（默认开启），超阈值时原样轮转为 `ofdown-YYYYMMDD-HHMMSS.log` |
| XD-01.26 | 日志备份大小阈值 | 已实现 | `LogOptions.max_kib`（默认 `1024`，校验范围 `16–65536 KiB`） |
| XD-01.27 | 删除早于指定时间的备份日志文件 | 已实现 | `LogOptions.prune_old`（默认开启），节流扫描仅清理带时间前缀的旧备份，不删除当前活动日志 |
| XD-01.28 | 日志备份保留时长 | 已实现 | `LogOptions.retain_value`（默认 `30`，校验范围 `1–365`） |
| XD-01.29 | 日志备份保留单位 | 已实现 | `LogRetainUnit::{Days, Months}`（默认天，月按 30 天换算） |
| XD-02.08 | Http 代理验证 | 已实现 | `NetworkOptions.http_proxy_auth` 仅在选择手动 HTTP 代理时可启用，接入 `reqwest` Basic 代理验证 |
| XD-02.09 | Http 代理用户名 | 已实现 | 独立加密存于 SQLite `settings id=5`，仅凭据对象 `ProxyCredentials` 读取，绝不写入日志/状态 |
| XD-02.10 | Http 代理密码 | 已实现 | 界面密码掩码输入，`Snapshot` 仅传 `has_http_password` 标记，留空可沿用已存加密密码 |
| XD-03.07 | 为所有文件预分配磁盘空间 | 评估后保留默认 | 微基准测得 64 MiB 写零 `72.59 ms` vs `set_len + fsync` `206.51 ms`，但写零在 GB 级产生 100% 写放大，维持逻辑 `set_len` + 可用空间校验 |
| XD-04.01 | 对等连接协议 | 评估后保留默认 | `librqbit 9.1.0` 默认开启 TCP + uTP 组合；启用 SOCKS5 BT 代理时由 `enable_tcp: true` 自动转纯 TCP 防泄漏，不暴露冗余切换开关 |
| XD-04.06 | 限制全局最大连接数 | 已实现 | `NetworkOptions.bt_global_limit_enabled`（默认关闭）；启用后按当前活跃 BT 任务均分连接预算 |
| XD-04.07 | 全局最大连接数 | 已实现 | `NetworkOptions.bt_global_limit`（默认 `200`，范围 `10–1000`），通过 `effective_bt_peer_limit` 分配单任务预算 |
| XD-04.08 | 限制每个 Torrent 的最大连接数 | 已实现 | `NetworkOptions.bt_peer_limit_enabled`（默认开启），直接驱动 `SessionOptions::peer_limit` |
| XD-04.09 | 每 Torrent 最大连接数 | 已实现 | `NetworkOptions.bt_peer_limit`（默认 `40`，范围 `4–200`，受全局均分与最低 4 连接下限联动约束） |
| XD-04.14 | 屏蔽 Peer 节点 | 已实现（由 IP 过滤统一覆盖） | `librqbit 9.1.0` 未暴露按 Peer ID 字符串屏蔽的接口，由 `XD-04.25..04.29` IP/CIDR/区间黑名单统一负责连接阻断 |
| XD-04.15 | 屏蔽 Peer 节点名单模式 | 评估后保留单模式 | `librqbit 9.1.0` 会话级黑名单稳定，白名单极易因误配置导致全盘零连接，统一采用黑名单拒绝模式 |
| XD-04.16 | Peer 节点规则 | 评估后暂缓 | 因引擎未开放按客户端指纹文本过滤的接口，暂缓 Peer ID 规则匹配 |
| XD-04.17 | BT 代理服务器类型 | 已实现 | `BtProxyMode::{Off, Socks5, Socks5h}`（默认 `Off`）；启用即接管 BT TCP Peer 与 HTTP Tracker |
| XD-04.18 | BT 代理主机 | 已实现 | `NetworkOptions.bt_proxy_host` 严格校验主机语法（禁止夹带协议、路径或端口） |
| XD-04.19 | BT 代理端口 | 已实现 | `NetworkOptions.bt_proxy_port`（默认 `1080`，范围 `1–65535`） |
| XD-04.20 | 使用代理服务器进行用户连接 | 已实现 | 开启 BT 代理后，通过 `SessionOptions::connect.proxy_url` 使全部 Peer 连接经代理出站并自动关停直连发现 |
| XD-04.21 | 只对 Torrent 使用代理 | 已实现（架构分离） | OFDown 的 HTTP/HLS 代理与 BT SOCKS5 代理本就独立配置互不干涉，无需另设排他开关 |
| XD-04.22 | BT 代理认证 | 已实现 | `NetworkOptions.bt_proxy_auth` 配合百分号编码将认证凭据注入 SOCKS5/5h 连接 URL |
| XD-04.23 | BT 代理用户名 | 已实现 | 独立加密存于 `settings id=5`，仅在运行 BT 会话构建策略时内存解码 |
| XD-04.24 | BT 代理密码 | 已实现 | 密码掩码框输入，`Snapshot`/`--json`/日志绝不泄露明文密码与口令 |
| XD-04.25 | 过滤规则路径开关 | 已实现 | `NetworkOptions.ip_filter_enabled`（默认关闭），通过统一开关控制外置规则与手动列表加载 |
| XD-04.26 | IP 过滤文件 | 已实现 | 支持单 IP、CIDR（IPv4/IPv6）、`start-end` 及带连字符标签的 P2P 规则文本，限制 ≤ 16 MiB 常规 UTF-8 文件 |
| XD-04.27 | 重新加载过滤规则 | 已实现 | 设置页「重载」按钮触发 `Command::ReloadIpFilter`，实时校验编译为 `ip-filter.p2p` 并回显有效规则条数 |
| XD-04.28 | 手动屏蔽 IP 地址 | 已实现 | `NetworkOptions.blocked_ips` 支持最多 256 行手动 IP / CIDR / 区间，已通过回环阻断并重放解除完成测试 |
| XD-04.29 | 过滤规则同时匹配 tracker | 已实现 | `NetworkOptions.ip_filter_trackers` 过滤字面量与主机解析 IP 命中规则的 Tracker（`Socks5h` 下跳过本地 DNS 解析） |
| XD-05.09 | 对 μTP 协议进行速度限制 | 评估后保留默认 | `librqbit 9.1.0` `LimitsConfig` 仅统一作用于会话 `download_bps`（含全部 Peer 传输），不支持 uTP 独立限速 |
| XD-05.10 | 对传送总开销进行速度限制 | 评估后保留默认 | 保留现有有效字节令牌桶 + `librqbit` `download_bps` 限速，协议头开销波动已在文档说明 |
| XD-05.11 | 对本地网络用户进行速度限制 | 评估后保留默认 | 默认由统一限速策略约束（BT 本地发现亦默认关闭），不单独拆分局域网节点限速通道 |
| XD-06.04 | 加密模式（MSE/PE） | 评估后保留默认 | 核实 `librqbit 9.1.0` 未暴露协议握手加密强制/禁用接口，维持引擎默认行为 |
| XD-06.05 | 启用匿名模式 | 评估后按需安全替代 | `librqbit 9.1.0` 无全局匿名模式标志，但通过 BT SOCKS5/5h 代理 + 强制禁用 UDP/DHT/LPD 等价防止真实 IP 直连泄漏 |
| XD-06.06 | 隐私与节点发现更多信息 | 评估后精简 | 将代理禁直连防泄漏、IPv4/IPv6 绑定范围及脱敏规则直接内嵌展示于设置页说明行，不设外链跳转 |
| XD-09.01 | 进程的内存优先级 | 评估后保留默认 | Windows/Unix 常规桌面客户端按标准工作进程优先级运行，避免低优先级引发 UI 卡顿或高优先级抢占系统 |
| XD-09.02 | 绑定到的可选 IP 地址 | 已实现（HTTP/HLS） | `NetworkOptions.bind_ip` 接入 `reqwest` `local_address` 并附本机非回环出口探测提示；`librqbit` Windows 暂不支持此项已在界面标明 |
| XD-09.03 | 保存恢复数据间隔 | 评估后调优实证 | 保留 HTTP/FTP 2s/16 MiB 与 BT 仅脏推进时 3s 刷盘节流，并通过 100 次 `recovery_matrix` 强杀验证，不开放弱持久化旋钮 |
| XD-09.07 | 解析用户主机名 | 评估后暂缓 | 仅用于界面显示 Peer 反向域名，且存在额外 DNS 隐私与性能开销（OFDown 本身不展示对等方 IP），明确暂缓 |
| XD-09.08 | 解析用户所在国家 | 评估后暂缓 | 需内置或拉取外部 GeoIP 库，不符合轻量化与纯本地依赖边界 |
| XD-09.12 | 下载 Tracker 的网站图标 | 评估后暂缓 | 避免向外部 Tracker 主页发送无关 HTTP/favicon 请求造成指纹与代理旁路风险 |
| XD-09.17 | 异步 I/O 线程数 | 评估后内部优化 | 将 BT 存储后端从单全局互斥锁改为 `RwLock` + 位置并发读写，保留 Tokio 默认异步线程调度（1–10 任务实测稳定无瓶颈） |
| XD-09.18 | 文件池大小 | 评估后保持有界单句柄 | OFDown 将同一任务全部文件映射至单锁定 `.ofdown-*.part` 文件句柄，根本无文件描述符膨胀问题 |
| XD-09.19 | 校验时内存使用扩增量 | 评估后调优 | 内部直接将 BT 完成校验与树发布读缓冲从默认小缓冲提高到 1 MiB / 512 KiB，内存增量 < 2 MB 无需用户调参 |
| XD-09.20 | 磁盘缓存（MiB） | 评估后由 OS 与写缓冲承担 | 经实测，256 KiB 用户态写合并已实现 2.49x 小块加速且借助 OS 页缓存与强校验；`librqbit` 内置片缓存已由自定义存储替代 |
| XD-09.21 | 磁盘缓存到期间隔 | 评估后不暴露 | 仅于内部 2s/3s 检查点与 250ms 界面刷新边界确定性落盘/提交，不引入易失延迟风险 |
| XD-09.22 | 启用操作系统缓存 | 评估后保留开启 | Windows 与 POSIX 均使用常规带 OS 页缓存的标准文件句柄，确保 10 万任务与高速回环写读不退化 |
| XD-09.23 | 合并读写 | 已内部实现 | 通过 `BufferedWriter`（256 KiB）将小块 HTTP/FTP/HLS 写入自动合并，使 `small-http` 写操作降 16.1%、总写量降 8.4% |
| XD-09.24 | 启用相连文件块下载模式 | 评估后保留默认 | 校验 `librqbit 9.1.0` 默认内置有序分块调度且不提供关闭开关，无需外部干预 |
| XD-09.30 | 传出端口（下限） | 评估后不可配 | 核实 `librqbit 9.1.0` `stream_connect.rs` 明确禁用传出绑定范围，强制按源随机分配端口以避免 `EADDRINUSE` |
| XD-09.31 | 传出端口（上限） | 评估后不可配 | 同 `XD-09.30`，由操作系统临时端口池托管 |
| XD-09.33 | μTP-TCP 混合模式策略 | 评估后保留默认 | `librqbit 9.1.0` 未暴露混合策略权重调节接口 |
| XD-09.34 | 允许来自同一 IP 地址的多个连接 | 评估后保留默认 | `librqbit 9.1.0` 未暴露同 IP 连接去重开关，遵循引擎默认 peer 管理 |
| XD-09.35 | 禁止连接到特权端口上的对等方 | 评估后保留默认 | 由 `librqbit 9.1.0` 默认端口过滤与用户 IP 规则共同防护 |
| XD-09.38 | 总是向同级的所有 Tracker 汇报 | 评估后保留默认 | 遵从 `librqbit` 标准多等级 Tracker 汇报语义与 `extra_trackers` 合并列表 |
| XD-09.39 | 总是向所有等级的 Tracker 汇报 | 评估后保留默认 | 同 `XD-09.38`，无需暴露易加剧 Tracker 负载的高级参数 |
| XD-09.40 | 向 Tracker 汇报的 IP 地址 | 评估后保留默认 | 因禁用上传及避免伪造汇报干扰 NAT/代理，保持不汇报额外手动 IP |
| XD-09.41 | 最大并发 HTTP 发布 | 评估后保留默认 | `librqbit 9.1.0` 未开放 Tracker 并发 HTTP 通告上限参数 |
| XD-09.42 | 停止 tracker 超时 | 评估后保留默认 | 任务暂停/退出时通过 `CancellationToken` 即时回收会话资源，无额外超时挂起 |
| XD-09.43 | 对等进出断开百分比 | 评估后保留默认 | 连接淘汰由 `librqbit` 内部活跃度维护 + OFDown 慢任务让位统一协调，无暴露必要 |
| XD-09.44 | 对等进出阈值百分比 | 评估后保留默认 | 同 `XD-09.43` |
| XD-09.45 | 对等进出断开间隔 | 评估后保留默认 | 同 `XD-09.43` |
