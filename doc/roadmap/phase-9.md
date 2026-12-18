# 第九阶段验收记录 · OFDown 1.9.0

**验收版本 1.9.0 · 覆盖范围：阶段 09 全部 28 条（P3 可选的做种与上传） · 全路线图 9 阶段 258 条全数完结 · 本机平台：Windows x64**

本阶段遵循「默认严禁文件分块上传、单任务显式授权、只读成品隔离与安全监听可控」的设计基线完成交付：新增核心策略结构与 IPC 枚举 `src/seeding.rs`（`SeedingOptions` / `SeedingControl`）、已完成成品只读存储后端 `src/engine/bt/storage.rs::ReadOnlyFactory` 与 `ReadOnlyPieces`（只读文件句柄按片偏移读取，显式拒绝任何写入或删除请求）、独立只读做种会话与 `seeds/<id>.seed` 加密缓存（`src/engine/bt.rs`、`src/engine/bt/sources.rs`）、下载与做种并发隔离队列调度与均衡上传速率分配（`src/manager.rs`）、桌面「设置 → BT 与磁力 → 做种设置 ›」（`section == 12`、`src/desktop/seeding_settings.rs`）与任务详情右栏单任务做种控制及 Windows 做种防休眠，以及 `ofdown-cli download --seed`、`seed`、`stop-seed`、`allow-upload`、`seeding-config` 全套命令行命令。明确禁用路由器 UPnP / NAT-PMP 自动端口映射（`XD-04.04` / `XD-09.32`）、开启 BT 代理时强制关闭入站监听防止本机真实 IP 泄漏、评估暂缓内置 Tracker 服务端（`XD-09.15..09.16`），并对 `librqbit 9.1.0` 未暴露底层传输槽位/发送缓冲/上传淘汰旋钮沿用安全默认策略。

> Linux x64 / musl CLI / macOS 发行包与跨平台运行未在本次本地 Windows 会话执行交叉构建，需在对应宿主平台分别验证后汇总发行索引。

![桌面端「做种设置」与单任务上传权限控制](../demo/seeding-settings.png)
![桌面端「BT 与磁力」新增做种设置入口](../demo/bt-settings.png)

## 01　性能、资源占用与跨版本基准对比（1.8.0 → 1.9.0）

在同一 Windows 11 测试机上，使用正式 `bundle` 构建的 `dist/OFDown-1.9.0-Windows-x64` 连续 3 轮运行 `scripts/perf_io.py --rounds 3` 与 `scripts/benchmark.py --rounds 3`（均 0 失败）：

### 本地回环吞吐与系统调用基准（3 轮中位）

| 场景 | 1.8.0 实测 | 1.9.0 实测 | 结论 |
|---|---|---|---|
| 多任务并行 HTTP（10 × 4 MiB） | 耗时 `1.0522 s` / CPU `0.2812 s` / 写操作 `497` / 峰值工作集 `15.737 MB` | 耗时 `1.2195 s` / CPU `0.2656 s` / 写操作 `495` / 峰值工作集 `15.802 MB` / 失败 `0` | 非 BT 下载路径零额外上传或 I/O 开销 |
| 小文件密集 HTTP（60 × 32 KiB） | 耗时 `5.7918 s` / CPU `0.5938 s` / 写操作 `1876` / 写量 `5.374 MB` | 耗时 `6.7132 s` / CPU `0.5469 s` / 写操作 `1876` / 写量 `5.374 MB` / 失败 `0` | 写操作与写量持平，`BufferedWriter` 稳态保持 |
| BT 多文件目录（本地回环） | 耗时 `1.9238 s` / CPU `0.2656 s` / 读 `608` / 写 `826` / 峰值工作集 `16.626 MB` | 耗时 `1.932 s` / CPU `0.3438 s` / 读 `608` / 写 `827` / 峰值工作集 `16.79 MB` / 失败 `0` | 默认零上传模式仅新增 1 次加密 `.seed` 缓存写入，耗时近零波动 |

### 桌面端进程启动、内存基准与打包验证

- **1.8.0 → 1.9.0（`scripts/benchmark.py`，3 轮中位）**：窗口出现 `108.4 ms → 94.9 ms`、**空闲 CPU 占用保持 `0.0%`（默认关闭做种与 Web 管理时不监听端口、零轮询唤醒）**、空闲内存 `[31.318, 8.163] MB → [31.216, 8.167] MB`、单任务峰值 `[35.549, 9.4] MB → [35.467, 9.339] MB`、10 任务峰值 `[41.464, 15.708] MB → [41.497, 15.593] MB`，完成后回落 `[37.794, 12.292] MB`。
- **打包与跨版本续传**：Windows `bundle` 产出 `OFDown-1.9.0-Windows-x64.zip`（`17,262,370` 字节，28 项文件）与 `OFDown-1.9.0-Windows-x64.msi`（`13,774,848` 字节，28 项文件）。`1.8.0` 暂停于 `4,194,304` 字节的 BT 任务在 `1.9.0` 用原任务编号续传完成并复测 `7.514` 秒节点停发恢复（7 个等待采样点，46 个恢复接收采样点），成品 SHA-256 均为 `f1b564c9d9903f64e33d24f951f8edaa818a279faa4c72750c184b70edab15d8`。
- **全量测试复核**：`cargo fmt --check`、全特性及 `--no-default-features --features bt` 双配置 `clippy -D warnings`、`--release` 全量 Rust 回归 `119` 项通过（38 项核心库单测 + 4 项桌面单测 + 76 项集成测试含 `tests/seeding.rs` 5 项 + `recovery_matrix` 100 次进程崩溃恢复矩阵 `[14, 12, 14, 10, 9, 16, 13, 12]`，跳过 `public_https`、`compare_sample` 与 `hundred_thousand_tasks` 3 项可选/大样本忽略项）、`tests/browser.cjs`（10/10）、`tests/test_registration.py`（1/1）与 `smoke.ps1`（63 步产出 50 张截图，桌面重验已核对 `seeding-settings.png` 与 `bt-settings.png` 无截断/重叠）全部通过。

## 02　核心新增能力与安全架构边界

- **双保险默认零上传与单任务显式授权（`src/seeding.rs`、`src/lib.rs`）**：
  - 全局 `SeedingOptions::default()` 默认 `enabled = false`、`allow_while_downloading = false`、`listen_enabled = false`，且新建/批量/RSS/监控自动化任务默认 `job.allow_upload = false`；非授权或未开启总开关时 `librqbit` 保持 `disable_upload: true` 且 `listen: None`。
  - 仅当全局总开关开启 **且** 任务明确授予上传权限（桌面详情页「允许上传 · 开」/「开始做种」或 CLI `--seed` / `seed <ID>` / `allow-upload`）时，才放行分块上传或独立只读做种。
- **只读成品映射存储与防篡改校验（`src/engine/bt/storage.rs`、`src/engine/bt.rs`）**：
  - 完整全包 BT 任务发布前将 `torrent_bytes` 通过本机 DPAPI / `source.key` 加密保存为 `seeds/<id>.seed` 并置 `seed_ready = true`（部分选文件任务不生成 `.seed` 缓存且显式禁止独立做种）。
  - 独立做种时启用专属 `ReadOnlyFactory` + `ReadOnlyPieces`：只允许打开非符号链接常规只读文件句柄并逐项校验长度一致，`pwrite_all` 显式返回错误拒写、`remove_file` 绝不删改磁盘成品；停种、达到阈值或异常退出时统一收口回归 `Phase::Done`（绝不进入 `Paused` 或触发临时清理 `clean`）；移除已完成历史记录时自动清理 `.seed` 缓存并完整保留盘上成品。
- **带宽、并发隔离与限速联动（`src/manager.rs`、`src/limits.rs`）**：
  - `Manager::queue_candidate` 将常规下载并发槽位（`settings.concurrent` / `queue.bt_jobs`）与活动做种上限（`max_active_seeds`，1–10）严格隔离，互不抢占名额；
  - 全局与备用时段上传限速（`XD-05.01` / `XD-05.03`）接入 `RateOptions` 分钟级时段切换，管理线程按活跃上传会话数量均衡折算并实时调用 `session.ratelimits.set_upload_bps(...)`；
  - 分享率（千分比整数乘法防浮点舍入漂移 `100..=100000`）与做种累计时长上限（分钟）在 `bt::seed` 主循环中实时监测，达标即优雅停止 `session.stop().await` 并释放监听端口。
- **隐私泄露与安全边界**：
  - **代理防泄漏强制锁**：只要启用 BT SOCKS5/SOCKS5h 代理，无论入站端口选项如何设置，`SeedingOptions::effective_listen_port` 与 `BtPolicy::with_seeding` 均双重强制关闭 TCP 入站监听（`listen_port = None`）防本机真实 IP 泄露。
  - **明确禁用与暂缓边界**：固定 `enable_upnp_port_forwarding: false`（禁用 UPnP / NAT-PMP 映射 `XD-04.04` / `XD-09.32`）；内置 Tracker 服务端（`XD-09.15..09.16`）经边界评估暂缓；对 `librqbit 9.1.0` 未暴露底层参数（上传槽位、发送建议、发送缓冲系数、backlog 大小、上传淘汰算法）沿用引擎安全默认并在界面明示。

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
python -B tests/test_archive.py dist/OFDown-1.9.0-Windows-x64.zip --bt-selection --http-connections
python -B tests/test_bt_release.py dist/OFDown-1.9.0-Windows-x64 --previous dist/OFDown-1.8.0-Windows-x64
python -B scripts/perf_io.py dist/OFDown-1.9.0-Windows-x64 --rounds 3
python -B scripts/benchmark.py dist/OFDown-1.9.0-Windows-x64 --rounds 3
node --test tests/browser.cjs
python -B tests/test_registration.py
python -B scripts/roadmap.py --check
python -B scripts/source.py
```

> 说明：本机环境未安装 `playwright-core` / `marked`，`tests/roadmap.cjs`、`tests/review.cjs` 及重生成 `doc/v1/review.html` 暂未在本机执行；Linux x64 / musl CLI / macOS 发行包未在本机交叉构建。

## 04　第九阶段 28 条设置逐项交付对照

| XDown 编号 | 原设置名称 | 处理结论 | 1.9.0 实测与实现结果 |
|---|---|---|---|
| XD-01.22 | 做种时禁止系统自动睡眠 | 已实现 | `SeedingOptions.prevent_sleep_while_seeding`（默认开启）；桌面在启用做种且存在活跃 `Phase::Seeding` 任务时向 Windows 申请防睡眠并于停种/停用后即时释放 |
| XD-04.02 | 用于传入连接的端口 | 已实现 | `SeedingOptions.listen_enabled` 默认关闭，`listen_port` 支持 `1024–65535`（默认 `6881`）；仅在显式开启做种且允许传入连接时绑定 TCP 入站端口（开 BT 代理时强制禁用防 IP 泄漏） |
| XD-04.03 | 随机 | 已实现 | `SeedingOptions.random_port` 允许绑定系统分配随机可用端口并持久化于 `last_listen_port` 以便同任务续用 |
| XD-04.04 | 使用路由器的 UPnP / NAT-PMP 端口转发 | 评估后禁用 | 所有做种与普通 BT 会话固定 `enable_upnp_port_forwarding: false`，禁止自动向路由器请求 UPnP / NAT-PMP 外网映射 |
| XD-04.05 | 在每次启动时使用不同的端口 | 已实现 | `SeedingOptions.new_port_each_start` 在每次重新开启做种会话时强制向操作系统申请全新随机监听端口 |
| XD-04.10 | 限制全局上传窗口数 | 评估后沿用引擎策略 | 核实 `librqbit 9.1.0` 未暴露底层 libtorrent 式全局上传 choked-slots 上限旋钮，由并发活跃做种数（`max_active_seeds`）与上传带宽上限协同控制 |
| XD-04.11 | 全局上传窗口数上限 | 评估后沿用引擎策略 | 同 `XD-04.10`，不向用户暴露无底层对应的无效旋钮并在做种设置页明示 |
| XD-04.12 | 限制单个 Torrent 的上传窗口数 | 评估后沿用引擎策略 | `librqbit 9.1.0` 由单会话连接预算与共享 `upload_bps` 令牌统管上传活跃度，界面无需虚设槽位开关 |
| XD-04.13 | 每个 Torrent 上传窗口数上限 | 评估后沿用引擎策略 | 同 `XD-04.12`，配合已有 `bt_peer_limit` 控制单任务连接预算 |
| XD-05.01 | 全局速度限制 · 上传 | 已实现 | `SeedingOptions.global_upload_kib`（0–1048576 KiB/s，0 不限速）经管理层按活跃上传者均衡折算后实时下发 `librqbit` `set_upload_bps` |
| XD-05.03 | 备用速度限制 · 上传 | 已实现 | `SeedingOptions.alternate_upload_kib` 联动第三阶段 `RateOptions` 本地备用时段计划，到点每分钟自动切换生效 |
| XD-06.09 | 最大活动的上传数 | 已实现 | `SeedingOptions.max_active_seeds`（1–10，默认 2）于 `Manager::queue_candidate` 与下载并发 `concurrent` 严格隔离调度 |
| XD-06.13 | 上传速度阈值 | 已实现 | `SeedingOptions.upload_slow_kib`（0–10240 KiB/s）支持桌面与 CLI 校验持久化，标识低活跃上传参考阈值且不占用下载槽位 |
| XD-06.16 | 当分享率达到 | 已实现 | `SeedingOptions.ratio_limit_enabled` 开启后，按已传字节与有效种子字节精确整数乘法对比分享率阈值并自动停种回已完成 |
| XD-06.17 | 分享率阈值 | 已实现 | `SeedingOptions.ratio_limit_milli`（千分比 100–100000 对应 0.10–100.00 倍，默认 2.00 倍）经回环实测验证零浮点误差触发停种 |
| XD-06.18 | 当做种时间达到 | 已实现 | `SeedingOptions.duration_limit_enabled` 累计各轮有效做种秒数（`seeding_seconds`）并于达到上限后自动优雅停种 |
| XD-06.19 | 做种时间阈值 | 已实现 | `SeedingOptions.duration_limit_minutes` 支持 1–525600 分钟（最长 1 年，默认 1440 分钟）并经桌面与 CLI 校验保存 |
| XD-06.20 | 达到上限后 | 已实现 | `SeedingOptions.limit_action` 支持「停种 / 停顿」两种停机语义标记并统一安全收口至 `Phase::Done`，绝不清理已完成成品文件 |
| XD-09.15 | 启用内置 Tracker | 评估后暂缓 | 内置 Tracker 属匿名公开通告服务而非个人下载/做种核心能力，评估复杂度与滥用暴露面后明确暂缓并在界面说明 |
| XD-09.16 | 内置 Tracker 端口 | 评估后暂缓 | 随 `XD-09.15` 一并暂缓 |
| XD-09.25 | 发送分块上传建议 | 评估后沿用引擎策略 | 核实 `librqbit 9.1.0` 使用异步 piece 发送流与内部背压且未暴露该开关，保持只读按片读取 |
| XD-09.26 | 发送缓冲区上限 | 评估后沿用引擎策略 | `librqbit 9.1.0` 遵循 Tokio/OS 套接字发送缓冲管理，未暴露底层 libtorrent 缓冲区阈值参数 |
| XD-09.27 | 发送缓冲区下限 | 评估后沿用引擎策略 | 同 `XD-09.26` |
| XD-09.28 | 发送缓冲区增长系数 | 评估后沿用引擎策略 | 同 `XD-09.26` |
| XD-09.29 | 套接字 backlog 大小 | 评估后沿用引擎策略 | `librqbit 9.1.0` `ListenerOptions` 使用系统与 Tokio `TcpListener` 默认监听积压值，未暴露手动 backlog 长度旋钮 |
| XD-09.32 | UPnP 租期 | 评估后禁用 | 因 `XD-04.04` 明确禁用 UPnP 自动端口映射，无需配置转发租期 |
| XD-09.36 | 上传窗口策略 | 评估后沿用引擎策略 | 核实 `librqbit 9.1.0` 对上传片调度采用统一速率限制与内部公平排队，未暴露策略算法切换项 |
| XD-09.37 | 上传连接策略 | 评估后沿用引擎策略 | 同 `XD-09.36`，按引擎默认 peer 连接调度执行 |
