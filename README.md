# OFDown 1.11.1

原生、多协议、黑白两色的下载管理器。用同一份本地任务库管理 HTTP(S)、匿名 FTP、HLS 点播、BT v1 种子和磁力链接，并支持默认关闭的 RSS 订阅与监控自动化、受控本地 Web 管理界面、可选的只读显式 BT 做种与上传，以及 Chrome / Edge / Firefox 浏览器插件全局下载接管。可以只打开桌面窗口，也可以通过命令行、Web 管理或已有的 SSH 连接操作。

[离线交付手册](doc/v1/review.html) · [产品文档](doc/v1/product.md) · [设计文档](doc/v1/design.md) · [技术文档](doc/v1/technical.md) · [使用指南](doc/v1/guide.md) · [验证报告](doc/v1/verification.md) · [性能采样](doc/v1/measurements.csv) · [BT 测速对照](doc/v1/bt-speed.csv)

[分阶段路线图](doc/roadmap/README.md) · [检索全部 258 条设置](doc/roadmap/index.html) · [逐项对照表](doc/roadmap/backlog.csv) · [第一阶段验收](doc/roadmap/phase-1.md) · [第二阶段验收](doc/roadmap/phase-2.md) · [第三阶段验收](doc/roadmap/phase-3.md) · [第四阶段验收](doc/roadmap/phase-4.md) · [第五阶段验收](doc/roadmap/phase-5.md) · [第六阶段验收](doc/roadmap/phase-6.md) · [第七阶段验收](doc/roadmap/phase-7.md) · [第八阶段验收](doc/roadmap/phase-8.md) · [第九阶段验收](doc/roadmap/phase-9.md) · [停发与恢复采样](doc/roadmap/transfer.csv)

![Windows 桌面版自动分段下载](doc/demo/active.png)

## 直接运行

- **Windows x64**　工作区已打包时可直接打开 `dist\OFDown-1.11.1-Windows-x64\OFDown.exe`。也可解压 `OFDown-1.11.1-Windows-x64.zip` 后启动，或选择按用户安装的 MSI。需要托盘启动时使用 `.\OFDown.exe --tray`。下载目标请选择本地 NTFS 盘。
- **Linux x64**　本仓库含 `sh scripts/package-unix.sh` 打包脚本；1.11.1 尚需在 Linux 宿主环境独立编译生成 `OFDown-1.11.1-Linux-x64.tar.gz`（需中文字体、Fontconfig 和图形桌面）或 `--cli-only` 静态 musl 命令行包。
- **macOS**　目前提供源代码和本机打包脚本。Apple Silicon 目标已通过交叉编译检查，尚未完成 macOS 实机链接和运行验收。

第一次打开可按左下角「本地试下载」，选择可写目录，开始后试试暂停和继续。示例只使用本机回环网络。完成的文件为 16 MiB，SHA-256 应为 `341aacac661ccb210720bedaa9ead5d668fe5ea41a73532fc147c71e34040df1`。

## 日常使用

| 操作 | 用法 |
|---|---|
| 新建或批量 | Ctrl+N 新建，Ctrl+V 从文字提取链接，每批最多 100 个不同来源。种子可用文件选择器添加 |
| 管理队列 | 定时、暂停、继续、优先下载、全局与单任务限速。HTTP 默认按需增加到 4 路，新建时可设置本任务分段上限或单流 |
| 查看磁力和种子下载 | 速度按近 4 秒的接收量计算，进度按已校验分块计算。点击「BT 节点」查看[最近 60 秒的曲线](doc/demo/bt-active.png)和[停发时间](doc/demo/bt-waiting.png) |
| 慢 BT 让位 | 「设置 → 下载 → BT 队列」可开启。取数停滞且有其他任务能接手时，会保存进度并释放并发位置 |
| 备用限速 | 「设置 → 下载 → 备用限速」可使用常规速度、固定备用速度或按每天的本地时段切换 |
| 种子选文件 | 单条 BT 任务提交前可浏览目录、按名称或后缀筛选、全选、反选和清空。选择「仅添加」可稍后开始 |
| 补充来源 | 在[BT 与磁力](doc/demo/bt-settings.png)设置 DHT（默认「公开任务」并持久化路由表）、局域网发现（默认开启）与手工 Tracker。内置推荐在线列表（`cf.trackerslist.com/best.txt`）一键填入与自动引导，支持 TCP + μTP 双协议穿透（开启 BT 代理自动禁 UDP/DHT/LPD 防泄漏） |
| 文件归档 | 可设固定默认目录（显式展示并在 `config.json` 同步）、最近目录和分类父文件夹。按任务保存本地种子的添加时或完成后副本 |
| 桌面行为 | 默认关闭窗口缩入系统托盘后台运行，最小化保留任务栏图标；支持单击/双击托盘唤醒置顶、双击任务操作与启动最小化。全部非敏感设置显式保存在 `config.json`，支持在「设置 → 通用与外观」一键打开位置。Windows 支持可撤销的登录启动、默认应用候选与防休眠 |
| 搜索和筛选 | Ctrl+K 按名称搜索，组合状态、类别和排序。已完成历史分页显示 |
| 校验与恢复 | 可填写可信 SHA-256。校验失败保留现场。已有同名文件自动避让。移除完成记录保留文件 |
| 浏览器接管 | 在 Chrome、Edge、Firefox 中启用[浏览器连接](browser/README.md)，支持右键发送、手动粘贴以及全局 `downloads` 自动无弹窗接管（传递建议文件名、来源页 `Referer`、MIME 与大小，不转发 Cookie；确认模式下桌面弹窗自动置前激活，接管后自动取消浏览器原下载，不弹出浏览器保存对话框；也可切换为直接加入队列下载） |
| 网络与诊断 | 支持 HTTP/BT 代理加密认证（开 BT 代理自动禁 UDP/DHT/LPD 防泄漏）、本机出口 IP 绑定、[连接与 IP 过滤](doc/demo/bt-connections-filter.png)与默认关闭的[脱敏诊断日志](doc/demo/diagnostics-log.png) |
| RSS 与自动 | 顶栏入口打开[RSS 订阅预览](doc/demo/rss-feeds.png)、[规则匹配实时预览](doc/demo/rss-rules.png)与[监控文件夹](doc/demo/watch-folders.png)。支持智能剧集、`REPACK/PROPER` 升级、内容布局、规则 JSON 导入导出与目录 `.torrent` 去重导入（默认全部关闭） |
| Web 管理 | 顶栏与系统设置进入[基本与 HTTPS](doc/demo/web-general.png)、[认证与安全](doc/demo/web-security.png)设置。默认关闭且仅绑 `127.0.0.1:8080`，启用前必设 8 位以上强密码，支持 `rustls` HTTPS、防爆破 429 封禁、CSRF/点击劫持/`Host` 防重绑定及基于真实 TCP IP 的显式子网白名单；禁用 UPnP 自动映射，DDNS 与外部 UI 目录暂缓 |
| 可选做种 | [做种设置](doc/demo/seeding-settings.png)默认全关禁止分块上传；需同时打开全局做种开关及单任务授权方可边下边传或只读做种成品。支持常规/备用时段上传限速、并发做种隔离、分享率/时长达标停种、做种防睡眠与代理下强禁监听；禁 UPnP 与内置 Tracker |

FTP 限匿名被动模式。HLS 限未加密且已结束的可合并点播列表。BT 支持选择部分文件并保留目录结构，默认关闭文件分块上传（需全局总开关与单任务显式授权后才做种）。HTTP 代理适用于 HTTP(S) 和 HLS；BT 代理支持 SOCKS5 / SOCKS5h。详见[使用边界与恢复](doc/v1/guide.md)。

[深色任务列表](doc/demo/mixed-dark.png) · [多协议任务](doc/demo/protocols.png) · [紧凑布局](doc/demo/compact.png) · [设置](doc/demo/settings.png) · [BT 代理](doc/demo/bt-proxy.png) · [Linux 窗口](doc/demo/linux.png)

## 命令行

在解压目录使用 PowerShell。Linux 与 macOS 将 `.\ofdown-cli.exe` 换成 `./ofdown-cli`。

```powershell
.\ofdown-cli.exe --help
.\ofdown-cli.exe --json download http://demo.ofdown.invalid/OFDown-Sample.bin --dir .
.\ofdown-cli.exe --json list --count 10
.\ofdown-cli.exe inspect .\example.torrent
.\ofdown-cli.exe download .\example.torrent --files 0,2 --only-add
.\ofdown-cli.exe --json rss status
.\ofdown-cli.exe --json rss refresh
.\ofdown-cli.exe --json watch scan --import
.\ofdown-cli.exe --json web status
.\ofdown-cli.exe web set-password -
.\ofdown-cli.exe web config --port 8080 --enable true
.\ofdown-cli.exe download .\example.torrent --seed
.\ofdown-cli.exe seeding-config --enable true --upload-limit 512 --ratio-enable true --ratio 2.0
.\ofdown-cli.exe seed TASK_ID --detach
.\ofdown-cli.exe stop-seed TASK_ID
.\ofdown-cli.exe serve
```

`serve` 在前台运行，按 Ctrl+C 保存并退出。桌面或服务运行期间，另一终端可以 `download --detach`、`status`、`pause`、`resume` 和 `prioritize`。远端已配置免交互 OpenSSH 时，使用 `ofdown-cli --remote user@nas --json list`。链接中有令牌时建议用 `download -` 从标准输入读取。

配置目录由 `OFDOWN_HOME` 覆盖。启动多个入口时要使用同一目录。备份前先保存进度并退出，保留任务库、密钥和未完成文件。请勿让旧版本重新打开已升级的数据库。

## 开发与打包

使用 Rust 2024 工具链和本机 C 编译环境。测试使用 Rust 1.98.1、Slint 1.18.1，版本锁定在 `Cargo.lock`。Windows 使用 MSVC、Windows SDK，生成 MSI 另需 WiX 3.14。平台打包脚本需要 Python 3.10 或以上。

```sh
cargo run --locked --release
cargo run --locked --release --no-default-features --features bt --bin ofdown-cli -- --help
cargo fmt --check
cargo clippy --locked --release --all-features --all-targets -- -D warnings
cargo test --locked --release
node --test tests/browser.cjs
python -B tests/test_registration.py
```

Windows 执行 `.\scripts\smoke.ps1` 做独立桌面回归，`.\scripts\package.ps1` 生成 ZIP 与 MSI。仅构建便携版可加 `-PortableOnly`。Linux 和 macOS 执行 `sh scripts/package-unix.sh`，仅命令行可加 `--cli-only`。执行 `python -B scripts/source.py` 可生成本地源代码包。所有发行文件保存在 `dist/`。四个平台程序包齐备后执行 `python -B scripts/source.py --index` 可汇总发行清单。

要复核本机平台的发行包，可用 `python -B tests/test_archive.py 压缩包路径`。脚本会在独立临时目录检查文件清单，用本地样例验证中文路径、重名避让、摘要与重启后状态。加 `--http-connections` 可验证单任务分段上限。跨平台检查文件时加 `--check-only`。

通过 `python -B tests/test_bt_release.py dist/OFDown-1.11.1-Windows-x64` 可离线复现节点停发、恢复和成品校验。加上 `--previous dist/OFDown-1.8.0-Windows-x64` 可复测跨版本暂停续传。通过 `python -B scripts/perf_io.py dist/OFDown-1.11.1-Windows-x64 --rounds 3` 与 `benchmark.py` 可复现 I/O 吞吐与桌面资源占用测量。脚本只使用临时任务库，Linux 同样传入已解压的对应目录。

离线手册已经包含截图，阅读时无需联网或安装前端依赖。重新生成时可在 Node.js 22.15+ 环境准备 `marked@18.4.1` 后运行 `node scripts/review.cjs`。安装 `playwright-core` 并指定 `OFDOWN_BROWSER` 为 Chromium 系浏览器路径后可运行 `node tests/review.cjs` 进行离线检查。

运行 `python -B scripts/roadmap.py` 可从对照表、路线图、截图与停发采样重建离线页。使用 `python -B scripts/roadmap.py --check` 核对版本和全部条目，再用 `node tests/roadmap.cjs` 验证搜索、筛选、曲线和 CSV 导出。

## 目录

- `src/engine/` 包含分段、FTP、HLS、BT、恢复测试与自定义存储。
- `src/manager.rs`、`src/store.rs`、`src/publication.rs` 管理任务、持久进度和发布恢复。
- `src/bin/` 提供 CLI 和浏览器本机宿主，`browser/` 提供扩展与按用户连接脚本。
- `ui/` 和 `src/desktop.rs` 实现原生桌面。`tests/` 与 `scripts/` 提供集成回归、资源采样和发行打包。
- `doc/roadmap/` 记录阶段、逐项归属和验收。`doc/research/` 保存脱敏后的 XDown 设置清单。
- `doc/v1/` 是当前实现文档。`doc/product.md` 是最初设想，`doc/v2/` 保留早期设计方案。

桌面界面使用 [Slint](https://slint.dev/)。当前为本地验收构建，未做发行签名或扩展商店发布。第三方清单见各程序包的 `THIRD-PARTY.txt`。

## 许可证

Copyright (C) 2026 huanghao

本项目基于 [GNU General Public License v3.0](LICENSE)（SPDX: `GPL-3.0-only`）开源发布，详见根目录的 `LICENSE` 文件。
