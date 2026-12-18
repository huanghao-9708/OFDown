# OFDown 技术设计与验证方案

**方案 2.0 · 实现前评审**　｜　[产品需求](product.md)　[界面规范](design.md)　[交互样稿](preview.html)

Windows 首发候选，Rust 模块化单体，单用户单实例。本文约定数据正确性、模块边界与测试方法。所有数字均为拟定预算或初始参数，未在原生程序上实测。网页样稿仅供评审，不引入桌面运行时。

## 01　不可破坏的条件

1. 一个任务在任一时刻最多有一个有效写入者。旧一轮请求即使晚到，也不能改变新一轮的文件或状态。
2. **已确认进度 ≤ 文件已同步且经核对的连续前缀 ≤ 实际写入量。** 网络接收量仅用于诊断。进度记录不能先于文件数据持久化。
3. 只有响应完整、长度与声明一致、可选预期摘要匹配并成功发布到目标路径后才能进入 Completed。未提供预期摘要时只能证明传输按协议结束。
4. 原文件和用户新建的同名文件始终优先。重试、取消、异常恢复均不可静默覆盖或清理来源不明的文件。
5. 任务控制权归管理器，调度策略与协议执行分离。界面可被销毁并重建，不能成为任务生命周期的必要条件。

## 02　边界与依赖

```text
apps/desktop        Slint 窗口、托盘、依赖组装、命令适配
      │ Command                         ▲ Snapshot / Delta
      ▼                                 │
ofdown-core         Manager ─ Scheduler ─ State machine
      │ Transport         │ Store / Writer       │ Platform
      ▼                   ▼                      ▼
ofdown-http         ofdown-storage          ofdown-platform
Reqwest / Rustls    文件 / SQLite            单实例 / 凭据 / 系统目录
```

图示运行时调用关系。编译时由 core 声明接口和领域类型，三个适配 crate 依赖 core，desktop 负责注入。core 不引用 Slint、Reqwest 或 SQLite 类型。测试时替换时钟、传输与文件系统。首版不设独立守护进程、通用插件系统或网络控制端口。

| 模块 | 首选方案 | 要验证的决定 |
|---|---|---|
| UI | Slint + Winit，分别构建软件渲染与 FemtoVG 候选 | 相同窗口与数据，对比高 DPI、滚动、隐藏内存和首帧时间。按 [BackendSelector](https://docs.rs/slint/latest/slint/struct.BackendSelector.html) 校验编译特性 |
| 调度 | 单一 Tokio runtime，单管理器按序处理命令 | 阻塞式同步、数据库和摘要工作使用有界的专用工作线程或阻塞池，避开 UI 线程 |
| 网络 | 共享 Reqwest Client + Rustls | 最小化 Cargo features，显式禁用透明解压，控制重定向。参见 [ClientBuilder](https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html) |
| 存储 | Rusqlite，数据库留在本地用户数据目录，偏好设置使用 TOML | 单写线程，WAL + synchronous=FULL，验证实际生效值，测量同步延迟。[SQLite 同步级别](https://www.sqlite.org/pragma.html#pragma_synchronous) |
| 诊断 | Tracing，结构化错误码，本地轮转 | 默认不记录 URL、路径、原始响应或请求头。按需导出脱敏报告 |

依赖版本在 v0.0 编译验证后写入 Cargo.lock。记录最低 Rust 版本、后端特性、包体积与许可证清单。正式分发前审核 Slint、字体、图标、安装器及传递依赖的许可证和署名要求。

### 命令和事件

```text
Command { request_id, task_id?, expected_revision?, action }
Action  = Create | Pause | Resume | RetryNow | RestartConfirmed
        | CancelConfirmed | RemoveRecord | Shutdown
Ack     = Accepted(task_id, revision) | Rejected(code, current_revision)
Delta   { task_id, revision, generation, phase, written, durable, total?, rate?, error? }
```

- request_id 去重，创建命令在同一事务中写入唯一标识。重复提交返回原结果，用户主动再次下载同一链接仍可建立新任务。revision 用于拒绝过期状态操作，速度采样不递增它。
- 每次重新执行递增 generation。所有传输消息带代号，旧消息丢弃。写入者停止、队列排空且文件句柄释放后才能启动下一轮。只丢弃旧事件无法阻止旧写入。
- 控制队列初设 128 条，满时立即反馈繁忙，退出与取消有独立唤醒通道。状态先落库再发布。界面遗漏版本时按任务拉取快照。
- 进度按任务覆盖旧值，250 ms 合并一次，仅对可见项及详情提交一次待执行 UI 更新。使用 [Slint 事件循环入口](https://docs.rs/slint/latest/slint/fn.invoke_from_event_loop.html) 回到主线程。窗口隐藏时停用绘制和 UI 定时器，恢复时重新拉取。
- 历史按 (created_at, id) 游标分页，每页 100 条，状态计数来自同一查询条件。子串搜索与计数放到后台，输入防抖 150 ms，查询序号淘汰过期结果。普通索引不承诺加速任意子串搜索，10 万条实测后再决定是否建专用索引。

## 03　状态机与资源预算

| 内部状态 | 允许的后继 | 触发条件 |
|---|---|---|
| Queued | Resolving / Paused | 有名额或用户暂停 |
| Resolving | Downloading / RetryWait / Pausing / NeedsAction | 确认来源和范围，或遇到错误 |
| Downloading | Pausing / RetryWait / Verifying / NeedsAction | 用户操作、临时错误、协议结束、不可恢复错误 |
| Pausing | Paused / NeedsAction | 停止生产、排空写入、同步并提交检查点 |
| Paused / NeedsAction | Queued | 可续传时用户继续或重试。无数据时可以从零开始。已有数据且不可拼接时保留原状态并另建任务 |
| RetryWait | Queued / Paused / NeedsAction | 计时结束、立即重试、用户暂停或次数用尽 |
| Verifying | Publishing / NeedsAction | 协议与数据核对通过，或校验失败 |
| Publishing | Completed / NeedsAction | 安全改名成功，或名称冲突、权限等错误 |
| Completed | 移除记录 | 仅删除数据库记录，不操作目标文件 |

除 Publishing、Completed 和正在清理的任务外，确认取消后进入 Cancelling，等待写入者退出，只清理匹配任务身份的临时文件，再移除记录。失败转 NeedsAction。暂停期间的继续需等 Paused 后执行。显式退出停止接收新任务，将排队和重试转暂停，将活动传输保存进度，等待校验和发布到达安全点，再关闭存储和运行时。

**初始参数**

- 同时最多 3 个传输任务，每个来源最多 2 条活动请求（重定向后按实际来源重新申请），按加入顺序取首个有资格的任务。暂停、退避、校验不占传输名额。校验单独限 1 个。续传重新排队。
- 每个传输最多 4 个 256 KiB 写入块，使用全局字节信号量限制合计 3 MiB 应用层在途块。分配前申请，消费后归还。满时暂停读取。网络库、TLS、系统缓冲及图形资源单独测量。
- DNS / 连接超时初值 15 秒，连续无响应数据 30 秒触发检查，本地主动背压期间暂停空闲计时。网络波动、408、429 和部分 5xx 最多自动重试 3 次，间隔约 2、5、15 秒并加抖动。有效 Retry-After 优先，超过 5 分钟交给用户决定。401 / 403、证书错误、空间不足不盲重试。
- 无法证明可续传且已接收数据时，中断进入 NeedsAction，禁止自动从零重下。无已写入数据时可安全从零重试。

## 04　HTTP 正确性

**v0.1 只写连续前缀。** 首次使用 GET，固定 Accept-Encoding 为 identity，拒绝与字节定位不兼容的内容编码。可用 Range: bytes=0- 请求完整区间。跟随至多 5 次重定向，逐次检查协议并拒绝 HTTPS 降至 HTTP。HEAD 和 Accept-Ranges 仅作提示，依据实际响应作决定。

首次 200 可作为单流完整响应使用。有效 206 须从 0 开始，解析总长度及准确的结束位置。服务器若只给部分区间，需满足后续续传前提才能接续。首次 416 且长度为 0 时用无 Range 的 GET 再确认空文件。未证实支持范围请求时提示「待确认」。

**从已确认偏移 N 恢复。** 必须满足同一有效资源 URI、相同表示选择条件、原强 ETag、已知总长度与本地连续前缀核验通过。请求携带 Range: bytes=N- 和 If-Range: 原强 ETag。保守策略要求恢复响应也提供相同强 ETag。弱标签、同名、相同字节数或单独时间戳都不足以授权拼接。依据 [RFC 9110 验证器](https://www.rfc-editor.org/rfc/rfc9110.html#section-8.8.3)、[If-Range](https://www.rfc-editor.org/rfc/rfc9110.html#section-13.1.5) 和 [范围请求](https://www.rfc-editor.org/rfc/rfc9110.html#section-14)。

| 恢复响应 | 行为 |
|---|---|
| 206 且 Content-Range 为 bytes N-M/T | 先核对起点、N ≤ M < T、T 与原长度、标签、编码及可选 Content-Length。限定最多写 M−N+1 字节，短读不算完成 |
| 206 区间错误、总量变化、验证器缺失或变化 | 在写入前终止，保留原件，标记来源待核对 |
| 200 | 服务器忽略范围或条件失效。禁止追加，保留旧任务，提示另建下载 |
| 416 | 查看 bytes */T，不能仅凭 N=T 宣告完成。仅在本地已有可信完整收尾记录时进入校验，否则重新探测或交用户决定 |
| 跳转到不同的有效资源 URI | 停止跨资源拼接。即便 ETag 字符串相同也不自动信任 |
| 连接异常结束 | 仅保留最后可信检查点，按退避与续传条件决定是否重试 |

无总长度时可显示写入量。只有明确的消息结束标志或可信预期摘要匹配才能完成。HTTP/1.1 仅靠连接关闭定界且无已知长度、无预期摘要时，保守转「无法确认文件完整」并保留临时数据，参见 [RFC 9112 §6.3](https://www.rfc-editor.org/rfc/rfc9112.html#section-6.3)。未知大小不等于零字节。长度运算检查溢出，拒绝多范围混合响应。

**后续扩展。** v0.2 将连续前缀扩展为互不重叠的半开区间 [start,end)，调度器授予独占写入范围，完成条件为区间并集精确覆盖 [0,T)。由 1 条请求开始，吞吐提升、错误率与磁盘背压共同决定增减，429 时先收缩。v0.3 换链仅在有可信、独立取得的预期摘要时允许在独立候选文件中尝试，最终全文校验通过才发布，原临时数据保持可恢复。

## 05　存储、恢复与文件安全

### 数据模型草案

| 表 | 关键字段 | 约束和生命周期 |
|---|---|---|
| tasks | id, request_id, phase, revision, generation, created_at, queue_seq, display_name, source_host, final_path, error_code | id 主键，request_id 唯一。索引 (phase, created_at, id) 与 (created_at, id) |
| transfers | task_id, protected_source, validator, total_bytes?, temp_path, file_identity, durable_bytes, expected_sha256?, eof_confirmed | task_id 唯一，字节数非负，长度已知时 durable ≤ total。完成后清理敏感字段 |
| blocks | task_id, offset, length, sha256 | 联合主键 (task_id, offset)，按顺序校验连续性，任务删除级联清理 |
| publication | task_id, candidate_path, file_identity, verified_size, actual_sha256?, stage | 发布意图先提交，完成记录与清除意图在同一事务 |
| history | task_id, completed_at, final_size, verification, digest? | 与 Completed 同事务生成，移除记录时级联清理 |

开启外键并用 schema 版本控制迁移。升级前通过 SQLite 备份接口获取一致副本，事务迁移失败回滚并保留原库。发现数据库损坏时不自动重建并清理目录，提供只读诊断和手动恢复。

### 检查点顺序

1. 在目标目录以独占创建方式建立随机任务名的 .part，保存文件身份，关闭对其他写入者的共享。用户文件名只取合法末级名称，拒绝目录逃逸、设备名、备用数据流与无效尾字符。
2. 顺序写入，按 4 MiB 记录本地块摘要，末块记录实际长度。累计 16 MiB 或 2 秒触发一次检查点，以先到为准，暂停和正常收尾强制执行。部分块扩展时重新计算该块。
3. 排空应用缓冲并同步文件，成功后再用 SQLite 事务提交块信息与 durable_bytes。同步或提交失败时回到上一可信边界，停止消费新数据并提示。文件与数据库之间没有跨介质原子事务。
4. 协议正常结束后同步最后一块并持久化 eof_confirmed。核验长度、区间和用户预期 SHA-256。内部块摘要用于本地一致性检查，不能替代外部可信摘要。
5. 先记录 Publishing 意图，再在同一卷执行拒绝覆盖的改名。Windows 候选使用 [MoveFileExW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw)，不设置替换目标或跨卷复制标志。若重名，更新候选名并重试。成功后事务提交 Completed 与历史，清除临时凭据和块数据。

### 异常重启

| 现场 | 处理 |
|---|---|
| 文件长于已提交检查点 | 验证文件身份及已提交块，仅在确认属于本任务后截去未提交尾部 |
| 文件变短、被替换或块摘要不符 | 停止自动处理，保留现场并报告不一致，禁止凭文件长度继续 |
| 崩溃发生在发布前后 | 对照意图、文件身份、长度和可用摘要。目标已正确落地则补记完成，只有临时文件则重新核对发布，两者冲突或均不存在转需处理 |
| 已确认取消但进程中断 | 仅对身份一致的 .part 幂等完成清理。身份不符保留记录 |
| 其他未完成任务 | 保留原暂停和错误，活动项转暂停。重启先做本地核对，不自动访问来源 |

首版优先验证本地 NTFS。网络卷或无法保证身份与无覆盖发布的文件系统在创建时明确提示不支持。断电耐久性需要独立故障试验，进程强杀通过不能替代断电验证。

## 06　隐私与平台集成

- 原始地址与最终 URI 可能包含签名，未完成任务仅用当前用户范围的 [Windows DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata) 保护后持久化。密钥不可用时提示重新提供地址，不回退明文。完成或移除后清理逻辑记录，不宣称物理擦除。
- 仅支持用户主动输入 HTTP(S)，拒绝内嵌账号密码，保留正常 TLS 校验。首版不读取浏览器 Cookie 或剪贴板历史。默认只展示来源主机，复制诊断信息使用允许字段列表。
- 用户目录限制为当前账户访问。下载内容不自动执行。发布时按 Windows 平台要求保留网络来源标记并测试系统提示。托盘初始化失败回退为关闭确认。第二实例仅唤起已有窗口。
- 后续浏览器接入先限制扩展来源、消息大小与字段，用户确认任务已接收后再交接。用户取消、主程序缺失、超时均应允许浏览器继续原下载。

## 07　验证与发布

**测量口径**　固定 Windows 版本、CPU、内存、显卡驱动、缩放、磁盘、构建哈希与后端。Release 独立进程，记录全进程树 Private Bytes 为内存预算主指标，同时报告 Working Set、独立和共享显存。1 MiB = 1,048,576 字节。文件大小和速率展示使用十进制 MB、GB、MB/s。

| 场景 | 方法 | 目标 |
|---|---|---|
| 主窗空闲 / 托盘 | 1,000 条已完成历史，无活动任务。隐藏场景通过测试命令保持进程。预热 60 秒，每秒采样 5 分钟 | 各轮 P95 ≤30 / 20 MiB，空闲平均 CPU <0.5% 整机 |
| 单流下载 | 固定局域网服务、不可压缩数据、独立写入盘，稳定传输 5 分钟，至少 3 轮 | 各轮 P95 ≤45 MiB，报告峰值和实际落盘吞吐 |
| 启动 | 记录进程创建至可响应输入首帧，冷启动与暖启动分开，各 20 次 | 冷启动中位数 <500 ms，另报 P95 |
| 历史和滚动 | 10 万记录，连续筛选和滚动 60 秒 | 搜索结果 P95 ≤300 ms，60 Hz 下帧耗时 P95 ≤16.7 ms |
| 长稳 | 24 小时交替完成、暂停、故障、重启窗口，清理测试历史后比较相同空闲状态 | 私有内存增长 ≤5 MiB，任务无遗失，退出无残留进程 |

内存场景均至少执行 3 轮。每个场景保存原始采样、峰值、运行参数与失败日志。首轮超预算时分别测空窗口、字体、列表、网络、存储和托盘增量。10 任务并发、千兆吞吐与安装包体积作为后续实验，不将连接数当成吞吐成绩。

**可重复测试矩阵**

| 追踪 | 注入场景 | 断言 |
|---|---|---|
| P0-01 | 无效 URL、无权限目录、同名竞争、并发双击 | 无非法路径，原文件摘要保持不变，同请求只建一项 |
| P0-02 | 第 4 项入队、同源限流、暂停时旧请求晚到 | 调度上限不破，释放名额后按序补位，旧代无写入 |
| P0-03 | 受控 HTTP 服务返回 200 / 206 / 416、短读、错偏移、换标签、编码改变 | 记录每次请求起点与落盘区间，错误响应零追加 |
| P0-03 | 固定种子随机中断 100 次，覆盖写入、同步、提交、改名各边界 | 同资源可续传样本恢复后逐个比对全文摘要，断点后首个请求从已确认位置开始 |
| P0-03 / 04 | 磁盘写满、摘要错误、0 字节、未知长度、删除或替换临时文件 | 错误不标完成，合法空文件可完成，保留需处理原因 |
| P0-04 / 05 | 删除记录、关闭主窗、托盘失效、显式退出、二次启动 | 成品仍在、仅一实例、恢复不擅自联网 |

单元测试覆盖状态迁移和区间计算，集成测试使用本地 HTTP 测试服务和隔离临时目录。CI 每次变更执行格式、静态检查、单元与协议回归。发布候选在固定机器执行性能与长稳测试。v0.0 先交付渲染对照报告、可回放故障用例和存储恢复实验，再决定原生 UI 与引擎的具体依赖版本。
