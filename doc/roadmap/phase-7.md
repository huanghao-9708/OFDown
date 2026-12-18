# 第七阶段验收记录 · OFDown 1.7.0

**验收版本 1.7.0 · 覆盖范围：阶段 07 全部 46 条（P2 RSS 与自动化） · 本机平台：Windows x64**

本阶段围绕「默认关闭、先只读预览并去重，再显式授权自动化下载」的核心原则完成交付：新增 `src/automation.rs` 安全规则与订阅核心、独立黑白色系「RSS 与自动」三页签弹窗（`src/desktop/automation.rs` + `ui/main.slint`）及 `ofdown-cli rss/watch` 命令行工具，支持 HTTPS（仅回环测试允许 HTTP）RSS/Atom 安全抓取解析、通配符/线性正则、包含排除、剧集区间、`REPACK/PROPER` 修正版升级、冷却天数、指定分类/目录、添加后暂停、`TorrentContentLayout` 内容布局、`version: 1` 规则 JSON 导入导出与本地 `.torrent` 监控文件夹防符号链接去重扫描。同时对 RSS 代理、完成邮件通知与完成后运行外部程序 17 条涉及冗余设置及命令执行安全的条目完成评估与安全取舍。

> Linux x64 / musl CLI / macOS 发行包与跨平台运行未在本次本地 Windows 会话执行交叉构建，需在对应宿主平台分别验证后汇总发行索引。

![RSS 订阅源与文章安全只读预览](../demo/rss-feeds.png)
![下载规则配置与实时匹配预览](../demo/rss-rules.png)
![监控文件夹多目录管理与去重扫描](../demo/watch-folders.png)

## 01　性能、资源占用与跨版本基准对比（1.6.0 → 1.7.0）

在同一 Windows 11 测试机上，使用正式 `bundle` 构建的 `dist/OFDown-1.7.0-Windows-x64` 运行 `scripts/perf_io.py --rounds 3` 与 `scripts/benchmark.py --rounds 3`（与 1.6.0 同口径连续 3 轮取中位数，0 失败）：

### 本地回环吞吐与系统调用基准（3 轮中位）

| 场景 | 1.6.0 实测 | 1.7.0 实测 | 结论 |
|---|---|---|---|
| 多任务并行 HTTP（10 × 4 MiB） | 耗时 `1.2014 s` / CPU `0.3125 s` / 写操作 `498` | 耗时 `1.1988 s` / CPU `0.3594 s` / 写操作 `499` / 峰值工作集 `15.311 MB` / 失败 `0` | 性能与写放大保持一致 |
| 小文件密集 HTTP（60 × 32 KiB） | 耗时 `6.6630 s` / CPU `0.6094 s` / 写操作 `1876` | 耗时 `6.7643 s` / CPU `0.6719 s` / 写操作 `1876` / 写量 `5.374 MB` / 失败 `0` | `BufferedWriter` 写合并稳态保持 |
| BT 多文件目录（本地回环） | 耗时 `1.9322 s` / 读 `608` / 写 `826` | 耗时 `1.9289 s` / CPU `0.2969 s` / 读 `608` / 写 `826` / 峰值工作集 `16.216 MB` / 失败 `0` | 支持内容布局后零额外开销 |

### 桌面端进程启动与内存基准（`scripts/benchmark.py`，3 轮中位）

- **1.6.0 → 1.7.0**：窗口出现 `114.1 ms → 156.6 ms`、**空闲 CPU 占用保持 `0.0%`（默认未开启后台定时 RSS 与监控扫描时管理器零额外唤醒）**、空闲内存 `[30.822, 8.139] MB → [31.039, 8.163] MB`、单任务峰值 `[34.91, 9.253] MB → [34.947, 9.22] MB`、10 任务峰值 `[40.935, 15.888] MB → [41.116, 15.741] MB`，完成后回落 `[37.573, 12.1] MB`。
- **打包与跨版本续传**：Windows `bundle` 产出 `OFDown-1.7.0-Windows-x64.zip`（`16,360,948` 字节，28 项文件）与 `OFDown-1.7.0-Windows-x64.msi`（`13,131,776` 字节，28 项文件）。`1.6.0` 暂停于 `4,194,304` 字节的 BT 任务在 `1.7.0` 用原任务编号续传完成并复测 `7.511` 秒节点停发恢复，成品 SHA-256 均为 `f1b564c9d9903f64e33d24f951f8edaa818a279faa4c72750c184b70edab15d8`。

## 02　核心新增能力与安全实现边界

- **RSS / Atom 安全抓取与只读预览（`src/automation.rs`）**：
  - 使用禁止 DTD/XXE 的 `roxmltree` 严格解析 RSS 2.0 与 Atom；限制响应体 ≤ 2 MiB、订阅地址强制 HTTPS（仅本机回环可用于本地测试 HTTP），并剔除条目中的 `file://` 及非常规协议链接。
  - 直接复用管理线程共享的 `reqwest::Client`（`client_with`），自动继承第六阶段全局 HTTP(S) 代理模式、DPAPI 加密 Basic 认证凭据与出口 IP 绑定。
  - 所有订阅 URL（含私密 passkey/token）与状态去重历史分别使用系统加密接口持久化保存于 SQLite `settings id=6` 与 `id=7`；CLI `--json`、日志及快照状态投影通过 `logging::sanitize_source` 剥离查询参数。
- **线性规则引擎、剧集过滤与实时预览（`src/automation.rs`、`src/engine/bt.rs`）**：
  - `RssRule` 支持关键字/通配符（`*`/`?`/`|`）及受 `size_limit`/`dfa_size_limit` 约束的线性时间 `regex` 引擎（彻底免疫 ReDoS 灾难性回溯）、排除关键字、季集区间表达式（`1x01-1x05;1x08;` 等）、智能剧集去重历史与 `REPACK/PROPER` 修正版升级、冷却期天数（`0–365`）、显式指定固定分类与自定义普通绝对目录、添加后暂停（`RuleAddMode::AlwaysPaused`）、限定订阅源与 BT 内容布局策略（`TorrentContentLayout::{Original, Subfolder, NoSubfolder}`，`engine/bt/tree.rs::publish_single` 保障单文件不建子目录时仍原子重命名发布）。
  - 桌面端规则编辑器实时调用 `preview_rule_matches` 刷新右侧逐条预览及跳过原因；支持 `version: 1` JSON 格式导入导出（≤ 1 MiB，拒绝越界路径、非法正则与 `file://`）。
- **监控文件夹与命令行自动化（`src/bin/ofdown-cli.rs`、`src/bridge.rs`）**：
  - `WatchOptions`（默认关闭）支持多条本地监控目录、可选覆盖保存目录与添加后自动开始/暂停选项；扫描时强制校验目录与文件非符号链接/重解析点、限制单个 `.torrent` ≤ 16 MiB 并按 `btih:<info_hash>` 与活跃任务双层去重，允许先扫描预览再按条目手动导入。
  - `ofdown-cli` 新增 `rss status|refresh|export|import` 与 `watch status|scan [--import]` 子命令，通过 `bridge.rs` 加密管道支持联机桌面控制、离线无头执行及 `--remote` 远程调用。
- **架构与安全取舍**：
  - **暂缓完成邮件通知（`XD-03.26..03.33`）与运行外部程序（`XD-03.34..03.36`）**：已内置系统通知与完成文件定位，邮件需维护高风险明文账号密码与外发链路，而将不可信外部订阅标题或文件名交给系统命令行属于高危命令注入风险，故明确暂缓并在界面及文档说明。
  - **复用全局代理替代独立 RSS 代理（`XD-07.08..07.13`）**：避免重复表单并消除旁路泄露隐患。

## 03　复测命令（Windows）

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

> 说明：本机环境未安装 `playwright-core` / `marked`，`tests/roadmap.cjs`、`tests/review.cjs` 及重生成 `doc/v1/review.html` 暂未在本机执行；Linux x64 / musl CLI / macOS 发行包未在本机交叉构建。

## 04　第七阶段 46 条设置逐项交付对照

| XDown 编号 | 原设置名称 | 处理结论 | 1.7.0 实测与实现结果 |
|---|---|---|---|
| XD-03.22 | 监控文件夹 | 已实现 | `WatchOptions`（默认关闭，`settings id=6` 加密保存）支持常规本地目录 `.torrent` 扫描、防符号链接/重解析点与 `btih:<hash>` 去重 |
| XD-03.23 | 覆盖保存位置 | 已实现 | `WatchFolder.save_folder` 允许每条监控目录指定可选覆盖绝对路径，留空跟随默认目录 |
| XD-03.24 | 添加条目 | 已实现 | 桌面「监控目录」页支持浏览并添加多条目录规则（最多 32 条），支持「自动开始 / 添后暂停」切换 |
| XD-03.25 | 移除条目 | 已实现 | 桌面「监控目录」每条规则均带「移除」按钮，保存后即时停止扫描 |
| XD-03.26 | 启用完成邮件 | 评估后暂缓 | 已有内置系统通知与定位提示；邮件引入明文账号配置与 SMTP 外发风险，经安全评估暂缓实装并在界面说明 |
| XD-03.27 | 从 | 评估后暂缓 | 同 `XD-03.26` |
| XD-03.28 | 到 | 评估后暂缓 | 同 `XD-03.26` |
| XD-03.29 | SMTP 服务器 | 评估后暂缓 | 同 `XD-03.26` |
| XD-03.30 | 该服务器需要安全链接（SSL） | 评估后暂缓 | 同 `XD-03.26` |
| XD-03.31 | 验证 | 评估后暂缓 | 同 `XD-03.26` |
| XD-03.32 | 邮件用户名 | 评估后暂缓 | 同 `XD-03.26` |
| XD-03.33 | 邮件密码 | 评估后暂缓 | 同 `XD-03.26` |
| XD-03.34 | 完成后运行外部程序 | 评估后暂缓 | 严禁将不可信订阅标题或文件名转为 OS 命令行执行，明确暂缓并保留内置文件定位与完成通知 |
| XD-03.35 | 外部程序及参数 | 评估后暂缓 | 同 `XD-03.34` |
| XD-03.36 | 显示控制台窗口 | 评估后暂缓 | 同 `XD-03.34` |
| XD-07.01 | 启用获取 RSS 订阅 | 已实现 | `RssOptions.enabled` 默认关闭；通过禁 DTD/XXE 的 `roxmltree` 与限制 HTTPS（仅本机回环可用 HTTP）安全解析 RSS 2.0 / Atom |
| XD-07.02 | RSS 订阅源更新间隔 | 已实现 | `RssOptions.refresh_minutes` 默认 `30`，校验范围 `5–1440` 分钟；停用时管理线程零后台定时唤醒 |
| XD-07.03 | 每个订阅源文章数目最大值 | 已实现 | `RssOptions.max_articles_per_feed` 默认 `100`，校验范围 `10–500` 条，单次抓取限 2 MiB |
| XD-07.04 | 启用 RSS Torrent 自动下载 | 已实现 | `RssOptions.auto_download_enabled` 与订阅源级 `auto_download` 双重显式授权（默认关闭）；关闭时仍允许只读刷新预览与单条手动下载 |
| XD-07.05 | 修改自动下载规则 | 已实现 | 顶栏「RSS 与自动 → 下载规则」页集中增删改全部下载规则并加密落库 |
| XD-07.06 | 下载 REPACK / PROPER 版剧集 | 已实现 | `RssOptions.smart_repack_proper`（默认开启）；开启智能剧集过滤时同集出现 `REPACK`/`PROPER` 修正版自动放行升级 |
| XD-07.07 | 过滤器 | 已实现 | 提取 `SxxExx`/`1x01`/`EP01` 季集范围并在智能过滤中持久化剧集历史，界面清晰说明匹配规则与原因 |
| XD-07.08 | RSS 代理方式 | 评估后复用全局代理 | RSS 抓取直接复用共享 `reqwest::Client`，自动继承第六阶段全局 HTTP(S) 代理开关 |
| XD-07.09 | 主机 | 评估后复用全局代理 | 同 `XD-07.08`，复用全局 HTTP(S) 代理主机与端口 |
| XD-07.10 | 端口 | 评估后复用全局代理 | 同 `XD-07.08` |
| XD-07.11 | 验证 | 评估后复用全局代理 | 同 `XD-07.08`，已由回环代理 Basic 认证集成测试验证通过 |
| XD-07.12 | 代理用户名 | 评估后复用全局代理 | 同 `XD-07.08`，复用 `settings id=5` 加密凭据 |
| XD-07.13 | 代理密码 | 评估后复用全局代理 | 同 `XD-07.08`，绝不输出明文口令至 `--json` 或日志 |
| XD-07.14 | 下载规则列表 | 已实现 | 桌面左侧规则列表实时展示启用标记（`●`/`○`）与全部条目（上限 128 条） |
| XD-07.15 | 新建规则 | 已实现 | 支持一键「+ 新建规则」并在右栏配置所有匹配、目录与发布选项 |
| XD-07.16 | 删除规则 | 已实现 | 支持选中删除规则，保存后从配置移除并即时刷新预览 |
| XD-07.17 | 导入 | 已实现 | 支持桌面文件导入与 `ofdown-cli rss import` 校验 `version: 1` JSON（≤ 1 MiB），拦截相对路径与恶意链接 |
| XD-07.18 | 导出 | 已实现 | 支持桌面另存为 JSON 与 `ofdown-cli rss export` 导出可迁移规则文件（不含任何密钥或账户） |
| XD-07.19 | 使用正则表达式 | 已实现 | `RssRule.use_regex` 开关；采用线性有限自动机 `regex`（限 编译/DFA 体积防 ReDoS），关闭时使用安全通配符与 `\|` 语法 |
| XD-07.20 | 必须包含 | 已实现 | `RssRule.must_contain` 限制 ≤ 512 字节且拒绝控制字符 |
| XD-07.21 | 必须不含 | 已实现 | `RssRule.must_not` 在命中包含条件后排除不需要的条目 |
| XD-07.22 | 剧集过滤器 | 已实现 | 支持 `1x01-1x05;1x08;`、单集与末尾开放范围语法解析及即时反馈 |
| XD-07.23 | 使用智能剧集过滤器 | 已实现 | 按规则 ID 记录已匹配剧集避免同季同集重复下载，并联动 `REPACK/PROPER` 修正版升级 |
| XD-07.24 | 指定分类 | 已实现 | 支持留空或指定固定分类（`压缩包/视频/音频/图片/文档/软件/其他`），经 `fixed_category_folder` 安全创建子目录 |
| XD-07.25 | 保存到其他目录 | 已实现 | `RssRule.save_to_other` 显式决定是否使用规则自定义目标目录 |
| XD-07.26 | 保存到 | 已实现 | `RssRule.save_folder` 严格验证为已存在的普通绝对目录，拒绝符号链接与相对路径 |
| XD-07.27 | 忽略指定时间后的匹配项 | 已实现 | `RssRule.ignore_days`（`0–365` 天）在首次匹配触发后记录时间戳，于冷却期窗口内屏蔽再次触发 |
| XD-07.28 | 添加后不开始下载 | 已实现 | `RuleAddMode` 提供「默认入队 / 立即开始 / 添加后暂停（`AlwaysPaused`）」三档，暂停态不占用并发下载位 |
| XD-07.29 | Torrent content layout | 已实现 | `TorrentContentLayout::{Original, Subfolder, NoSubfolder}` 接入 `Job` 与 `bt.rs`/`tree.rs`，已通过单文件套子目录实测 |
| XD-07.30 | 对以下订阅源应用规则 | 已实现 | `RssRule.feed_urls` 可勾选限定生效的 RSS 源（未勾选时匹配所有启用订阅源） |
| XD-07.31 | 匹配 RSS 文章 | 已实现 | 编辑规则时实时调用 `preview_rule_matches` 渲染「`[命中]` / `[跳过]`」与详细原因预览列表，只检查不自动下单 |
