//! OFDown CLI. The same commands work directly, against the desktop instance,
//! or over an existing authenticated SSH session. No network management API.
use clap::{Parser, Subcommand};
use ofdown::{
    BtSelection, Phase, SeedingControl, SeedingLimitAction, SeedingOptions, Service, WebControl,
    WebStatus, bridge,
    control::{Answer, Control, Status},
    data_folder,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, Read, Write},
    path::PathBuf,
    process::{Command as Process, ExitCode, Stdio},
    time::Duration,
};

#[derive(Parser)]
#[command(
    version,
    about = "OFDown · 原生多协议下载器",
    arg_required_else_help = true
)]
struct Args {
    /// 输出可供脚本读取的 JSON，隐藏原始链接
    #[arg(long, global = true)]
    json: bool,
    /// 使用已配置且可信的 SSH 主机，例如 user@nas。远端需要安装 ofdown-cli
    #[arg(long, global = true, value_name = "SSH_HOST")]
    remote: Option<String>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Action {
    /// Internal stdin protocol. Never parse command-line strings or a shell command from stdin.
    #[command(hide = true)]
    #[serde(skip)]
    Rpc,
    /// 下载 HTTP(S)、匿名 FTP、M3U8、磁力链接或本地 .torrent。使用 - 从标准输入读取
    #[command(alias = "get")]
    Download {
        source: String,
        /// 已存在的保存目录，默认当前目录
        #[arg(short = 'd', long, default_value = ".")]
        dir: PathBuf,
        /// 自定义文件名，BT 为目标名称
        #[arg(short = 'o', long, default_value = "")]
        name: String,
        /// 来自可信来源的 64 位 SHA-256 校验值
        #[arg(long, default_value = "")]
        sha256: String,
        /// HTTP 只使用一个请求流
        #[arg(long)]
        single: bool,
        /// HTTP 自动分段的单任务并发上限（2–32），同时受全局预算限制
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[arg(long, conflicts_with_all = ["single", "files", "only_add", "public_magnet"], value_parser = clap::value_parser!(u8).range(2..=32))]
        connections: Option<u8>,
        /// 按本地时间开始，格式 "YYYY-MM-DD HH:MM"，需保持实例运行
        #[arg(long)]
        at: Option<String>,
        /// 提交给正在运行的实例后立即返回
        #[arg(long)]
        detach: bool,
        /// 种子清单中选定的编号，逗号分隔，从 0 开始
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[arg(long)]
        files: Option<String>,
        /// 校验种子清单所示的信息哈希
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[arg(long, requires = "files")]
        info_hash: Option<String>,
        /// 仅添加 BT 任务，稍后手动继续
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[arg(long, conflicts_with = "at")]
        only_add: bool,
        /// 确认磁链公开，允许提前使用补充来源
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[arg(long)]
        public_magnet: bool,
        /// 仅限 BT/磁力：授权本任务在下载与完成后上传做种（默认严格禁传）
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[arg(long)]
        seed: bool,
    },
    /// 读取本地种子或磁力链接的文件清单
    Inspect {
        source: String,
        #[arg(long)]
        public_magnet: bool,
    },
    /// 列出任务，默认最近 25 条
    List {
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(short,long,default_value_t=25,value_parser=clap::value_parser!(u32).range(1..=100))]
        count: u32,
    },
    /// 查看单个任务
    Status { id: String },
    /// 将排队或让位等待的任务移到队首，仍遵守并行上限
    Prioritize { id: String },
    /// 安全暂停可续传的任务
    Pause { id: String },
    /// 恢复暂停任务或重新尝试出错的任务
    Resume {
        id: String,
        #[arg(long)]
        detach: bool,
    },
    /// 在已启动的桌面窗口中预填一条 HTTP(S) 链接
    Send { url: String },
    /// 在前台运行任务管理器以接受本机命令，Ctrl+C 保存进度退出
    #[serde(skip)]
    Serve,
    /// 管理 RSS 订阅、规则与导入导出
    Rss {
        #[command(subcommand)]
        cmd: RssAction,
    },
    /// 管理本地 .torrent 监控文件夹
    Watch {
        #[command(subcommand)]
        cmd: WatchAction,
    },
    /// 管理受控 Web 界面（默认关闭、默认绑定本机回环，需先设强密码）
    Web {
        #[command(subcommand)]
        cmd: WebAction,
    },
    /// 对已完成的整包 BT/磁力任务启动只读做种
    Seed {
        id: String,
        #[arg(long)]
        detach: bool,
    },
    /// 停止做种并安全回到已完成状态（绝不删除成品文件）
    StopSeed { id: String },
    /// 设置单个 BT/磁力任务是否允许上传与做种
    AllowUpload {
        id: String,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        allowed: bool,
    },
    /// 查看或修改全局做种与上传限速、阈值、入站端口策略
    SeedingConfig {
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        enable: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        while_downloading: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        after_finish: Option<bool>,
        #[arg(long)]
        upload_limit: Option<u32>,
        #[arg(long)]
        alt_upload_limit: Option<u32>,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=10))]
        max_seeds: Option<u8>,
        #[arg(long)]
        slow_kib: Option<u32>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        ratio_enable: Option<bool>,
        #[arg(long)]
        ratio: Option<f64>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        duration_enable: Option<bool>,
        #[arg(long)]
        duration_min: Option<u32>,
        #[arg(long, value_parser = ["stop", "pause"])]
        limit_action: Option<String>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        prevent_sleep: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        listen: Option<bool>,
        #[arg(long, value_parser = clap::value_parser!(u16).range(1024..=65535))]
        port: Option<u16>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        random_port: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        new_port_each_start: Option<bool>,
    },
}

#[derive(Subcommand, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum RssAction {
    /// 查看 RSS 状态、脱敏订阅源与文章缓存
    Status,
    /// 刷新已启用的 RSS 订阅源；若自动下载已开启则执行规则匹配
    Refresh,
    /// 导出全部 RSS 下载规则 JSON
    Export {
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// 从 JSON 文件（或 - 标准输入）导入并校验 RSS 规则
    Import {
        file: String,
        #[arg(skip)]
        #[serde(default)]
        inline_json: Option<String>,
    },
}

#[derive(Subcommand, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum WatchAction {
    /// 查看监控目录开关状态与候选预览
    Status,
    /// 扫描监控目录中的 .torrent；加 --import 自动入队未见种子
    Scan {
        #[arg(long)]
        import: bool,
    },
}

#[derive(Subcommand, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum WebAction {
    /// 查看 Web 管理运行状态与脱敏安全策略
    Status,
    /// 启用 Web 管理监听（未设置密码时拒绝启用）
    Enable,
    /// 停用 Web 管理并释放监听端口
    Disable,
    /// 设置或更新 Web 管理管理员密码（传 - 从标准输入读取一行）
    SetPassword { password: String },
    /// 覆盖调整 Web 管理监听、HTTPS 与安全防护参数
    Config {
        #[arg(long)]
        bind: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..=65535))]
        port: Option<u16>,
        #[arg(long)]
        username: Option<String>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        https: Option<bool>,
        #[arg(long)]
        cert: Option<PathBuf>,
        #[arg(long)]
        key: Option<PathBuf>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        bypass_localhost: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        bypass_subnet: Option<bool>,
        #[arg(long)]
        whitelist: Option<String>,
        #[arg(long)]
        max_failures: Option<u16>,
        #[arg(long)]
        ban_minutes: Option<u32>,
        #[arg(long)]
        session_minutes: Option<u32>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        clickjacking: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        csrf: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        secure_cookie: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        host_validation: Option<bool>,
        #[arg(long)]
        server_domains: Option<String>,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        custom_headers_enabled: Option<bool>,
        #[arg(long = "custom-header")]
        custom_headers: Vec<String>,
        #[arg(long)]
        clear_custom_headers: bool,
        #[arg(long, action = clap::ArgAction::Set, value_name = "true|false")]
        enable: Option<bool>,
    },
}

const REQUEST_LIMIT: usize = 128 * 1024;
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RemoteRequest {
    version: u8,
    json: bool,
    action: Action,
}
fn request() -> Result<Args, String> {
    let mut raw = String::new();
    io::stdin()
        .lock()
        .take(REQUEST_LIMIT as u64 + 1)
        .read_line(&mut raw)
        .map_err(|_| "远程请求读取失败")?;
    if raw.len() > REQUEST_LIMIT {
        return Err("远程请求过长".into());
    }
    let req: RemoteRequest = serde_json::from_str(&raw).map_err(|_| "远程请求格式有误")?;
    if req.version != 1 {
        return Err("远程协议版本不兼容".into());
    }
    if matches!(&req.action,Action::Download{source,..}|Action::Inspect{source,..}|Action::Send{url:source} if source=="-")
        || matches!(
            &req.action,
            Action::Web {
                cmd: WebAction::SetPassword { password }
            } if password == "-"
        )
    {
        return Err("缺少远程参数输入".into());
    }
    Ok(Args {
        action: req.action,
        json: req.json,
        remote: None,
    })
}

fn ssh_target(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && !s.starts_with('-')
        && !s.ends_with('@')
        && s.matches('@').count() <= 1
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.@:-[]".contains(&b))
}

fn remote(host: &str, mut action: Action, json: bool) -> Result<(), String> {
    if !ssh_target(host) {
        return Err("请指定 SSH 主机别名或 user@host，端口在 SSH 配置中设置".into());
    }
    match &mut action {
        Action::Serve | Action::Rpc => {
            return Err("请在远端本地运行 serve，远程只支持任务操作".into());
        }
        Action::Download { source, .. }
        | Action::Inspect { source, .. }
        | Action::Send { url: source }
            if source == "-" =>
        {
            *source = read_input(std::mem::take(source))?
        }
        Action::Rss {
            cmd: RssAction::Import { file, inline_json },
        } if inline_json.is_none() => {
            *inline_json = Some(read_rules_input(file)?);
        }
        Action::Web {
            cmd: WebAction::SetPassword { password },
        } if password == "-" => {
            *password = read_input(std::mem::take(password))?;
        }
        _ => {}
    }
    let mut data = serde_json::to_vec(&RemoteRequest {
        version: 1,
        action,
        json,
    })
    .map_err(|_| "无法编码远程任务")?;
    data.push(b'\n');
    if data.len() > REQUEST_LIMIT {
        return Err("远程请求过长".into());
    }
    // All variable data travels over stdin. The remote command is fixed.
    let mut child = Process::new("ssh")
        .args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=15",
            "--",
            host,
            "ofdown-cli",
            "rpc",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| "无法启动 OpenSSH 客户端")?;
    let write = child
        .stdin
        .take()
        .ok_or("无法写入远程请求")?
        .write_all(&data);
    let status = child
        .wait()
        .map_err(|_| "无法确定远程请求结果，请查看远端列表")?;
    if status.code() == Some(255) || write.is_err() {
        return Err("SSH 连接中断或认证失败，请核对主机配置与远程任务列表".into());
    }
    if !status.success() {
        // The remote CLI already wrote a concrete failure, including JSON when requested.
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

fn read_rules_input(file: &str) -> Result<String, String> {
    let bytes = if file == "-" {
        let mut buf = Vec::new();
        io::stdin()
            .lock()
            .take((ofdown::automation::MAX_RULES_IMPORT_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|_| "无法读取规则输入")?;
        buf
    } else {
        let meta = std::fs::metadata(file).map_err(|_| "找不到指定的规则 JSON 文件")?;
        if meta.len() > ofdown::automation::MAX_RULES_IMPORT_BYTES as u64 {
            return Err("规则文件不能超过 1 MiB".into());
        }
        std::fs::read(file).map_err(|_| "无法读取规则 JSON 文件")?
    };
    if bytes.len() > ofdown::automation::MAX_RULES_IMPORT_BYTES {
        return Err("规则文件不能超过 1 MiB".into());
    }
    String::from_utf8(bytes).map_err(|_| "规则文件必须是 UTF-8 编码".into())
}

fn read_input(raw: String) -> Result<String, String> {
    let mut s = raw;
    if s == "-" {
        s = io::stdin()
            .lock()
            .take(16386)
            .lines()
            .next()
            .ok_or("标准输入为空")?
            .map_err(|_| "无法读取输入")?;
    }
    if s.len() > 16384 {
        return Err("地址超过 16 KiB".into());
    }
    Ok(s)
}
fn source(raw: String) -> Result<String, String> {
    let mut s = read_input(raw)?;
    if s.to_ascii_lowercase().ends_with(".torrent") && !s.contains("://") {
        let path = std::path::absolute(s).map_err(|_| "种子文件路径无效")?;
        s = path.to_string_lossy().into_owned();
    }
    Ok(s)
}

struct Endpoint<'a> {
    app: Option<&'a Service>,
    root: PathBuf,
}
impl Endpoint<'_> {
    async fn call(&self, cmd: Control) -> Answer {
        match self.app {
            Some(local) => local.control(cmd).await,
            None => bridge::control(&self.root, cmd).await,
        }
    }
    async fn automation(
        &self,
        cmd: ofdown::AutomationControl,
    ) -> Result<ofdown::AutomationReply, String> {
        match self.app {
            Some(local) => local.automation(cmd).await,
            None => bridge::automation(&self.root, cmd).await,
        }
    }
    async fn web(&self, cmd: WebControl) -> Result<WebStatus, String> {
        match self.app {
            Some(local) => local.web(cmd).await,
            None => bridge::web(&self.root, cmd).await,
        }
    }
    async fn seeding(&self, cmd: SeedingControl) -> Result<SeedingOptions, String> {
        match self.app {
            Some(local) => local.seeding(cmd).await,
            None => bridge::seeding(&self.root, cmd).await,
        }
    }
}

fn print_seeding_options(
    opts: &SeedingOptions,
    json: bool,
    standalone: bool,
) -> Result<(), String> {
    if json {
        println!(
            "{}",
            serde_json::to_string(opts).map_err(|_| "无法生成做种配置 JSON")?
        );
        return Ok(());
    }
    println!(
        "做种与上传：{} · 边下边传={} · 完成后自动做种={} · 并发上限={} · 防睡眠={}",
        if opts.enabled { "开启" } else { "关闭" },
        if opts.allow_while_downloading {
            "开"
        } else {
            "关"
        },
        if opts.seed_after_finish { "开" } else { "关" },
        opts.max_active_seeds,
        if opts.prevent_sleep_while_seeding {
            "开"
        } else {
            "关"
        }
    );
    println!(
        "上传限速：常规 {} KiB/s · 备用 {} KiB/s（随限速时段切换）· 慢速阈值 {} KiB/s",
        opts.global_upload_kib, opts.alternate_upload_kib, opts.upload_slow_kib
    );
    println!(
        "达标停止：分享率={}{:.2}x · 时长={}{} 分钟 · 动作={} · 入站监听={}（端口 {} · 随机={} · 每次换={} · 禁用 UPnP）",
        if opts.ratio_limit_enabled {
            "开 "
        } else {
            "关 "
        },
        f64::from(opts.ratio_limit_milli) / 1000.0,
        if opts.duration_limit_enabled {
            "开 "
        } else {
            "关 "
        },
        opts.duration_limit_minutes,
        match opts.limit_action {
            SeedingLimitAction::StopSeeding => "停种",
            SeedingLimitAction::PauseSeeding => "停顿",
        },
        if opts.listen_enabled { "开" } else { "关" },
        opts.listen_port,
        if opts.random_port { "开" } else { "关" },
        if opts.new_port_each_start {
            "开"
        } else {
            "关"
        },
    );
    if standalone && opts.enabled {
        println!("提示：当前未检测到常驻实例，配置已校验并保存，启动桌面端或 serve 后生效。");
    }
    Ok(())
}

fn print_web_status(status: &WebStatus, json: bool, standalone: bool) -> Result<(), String> {
    if json {
        println!(
            "{}",
            serde_json::to_string(status).map_err(|_| "无法生成 Web 管理状态 JSON")?
        );
        return Ok(());
    }
    let state = if status.listening {
        format!("运行中（{}://{}）", status.scheme, status.listen_addr)
    } else if status.options.enabled {
        "已启用（待主程序常驻运行）".into()
    } else {
        "已关闭".into()
    };
    println!(
        "Web 管理：{state} · 监听 {}:{} · 协议 {} · 密码{}设置",
        status.options.bind_ip,
        status.options.port,
        if status.options.https {
            "HTTPS"
        } else {
            "HTTP"
        },
        if status.has_password { "已" } else { "未" }
    );
    println!(
        "安全策略：CSRF={} · 点击劫持={} · SecureCookie={} · Host校验={} · 本机免密={} · 子网免密={}（{} 个网段）",
        if status.options.csrf_protection {
            "开"
        } else {
            "关"
        },
        if status.options.clickjacking_protection {
            "开"
        } else {
            "关"
        },
        if status.options.secure_cookie {
            "开"
        } else {
            "关"
        },
        if status.options.host_validation {
            "开"
        } else {
            "关"
        },
        if status.options.bypass_localhost {
            "开"
        } else {
            "关"
        },
        if status.options.bypass_subnet_auth {
            "开"
        } else {
            "关"
        },
        status.options.auth_subnet_whitelist.len()
    );
    println!(
        "防暴破与会话：连续失败 {} 次封禁 {} 分钟 · 会话超时 {} 分钟 · 活跃会话 {} · 封禁 IP {}",
        status.options.ban_max_failures,
        status.options.ban_minutes,
        status.options.session_timeout_minutes,
        status.active_sessions,
        status.banned_clients
    );
    if !status.error.is_empty() {
        println!("最近错误：{}", status.error);
    }
    if standalone && status.options.enabled {
        println!(
            "提示：当前未检测到常驻实例，配置已校验并保存，启动桌面端或运行 ofdown-cli serve 后生效。"
        );
    }
    Ok(())
}

fn print_automation_report(
    report: &ofdown::AutomationReport,
    json: bool,
    watch_only: bool,
) -> Result<(), String> {
    if json {
        println!(
            "{}",
            serde_json::to_string(report).map_err(|_| "无法生成自动化状态 JSON")?
        );
        return Ok(());
    }
    if watch_only {
        println!(
            "监控文件夹：{}（已配置 {} 个目录，当前发现 {} 项）",
            if report.watch_enabled {
                "开启"
            } else {
                "关闭"
            },
            report.watch_folders,
            report.watch_candidates.len()
        );
        for c in &report.watch_candidates {
            println!(
                "  {}  {}  {} B  {}",
                if c.already_seen {
                    "[已导入]"
                } else {
                    "[待处理]"
                },
                c.file_name,
                c.total_bytes,
                c.torrent_name
            );
        }
        return Ok(());
    }
    println!(
        "RSS 阅读器：{} · 间隔 {} 分钟 · 每源 {} 条 · 自动下载：{} · REPACK优先：{}",
        if report.rss_enabled {
            "开启"
        } else {
            "关闭"
        },
        report.refresh_minutes,
        report.max_articles_per_feed,
        if report.auto_download_enabled {
            "开"
        } else {
            "关"
        },
        if report.smart_repack_proper {
            "开"
        } else {
            "关"
        }
    );
    println!(
        "订阅源 {} 个 · 下载规则 {} 条 · 缓存文章 {} 条",
        report.feeds.len(),
        report.rules_count,
        report.articles.len()
    );
    for f in &report.feeds {
        println!(
            "  {}  {}  {}{}",
            if f.enabled { "[启用]" } else { "[停用]" },
            f.name,
            f.host,
            if f.last_error.is_empty() {
                String::new()
            } else {
                format!(" · 错误：{}", f.last_error)
            }
        );
    }
    for a in report.articles.iter().take(20) {
        println!(
            "  {}  [{}] {} ({})",
            if a.downloaded { "[已下]" } else { "[预览]" },
            a.protocol_label,
            a.title,
            a.source_label
        );
    }
    Ok(())
}

fn print_status(items: &[Status], json: bool, one: bool) -> Result<(), String> {
    if json {
        let encoded = if one {
            serde_json::to_string(items.first().ok_or("未找到该任务")?)
        } else {
            serde_json::to_string(items)
        };
        println!("{}", encoded.map_err(|_| "无法生成状态 JSON")?);
    } else {
        for j in items {
            let total = j.total.map_or_else(|| "?".into(), |t| t.to_string());
            println!(
                "{}  {}  {}  {}/{} B  {}",
                j.id,
                j.phase.label(),
                j.protocol.label(),
                j.bytes,
                total,
                j.name
            );
            if j.allow_upload || j.uploaded_bytes > 0 || j.upload_bytes_per_second > 0 {
                println!(
                    "  上传：{} · ↑ {:.1} KiB/s · 累计已传 {} B · 耗时 {} 秒",
                    if j.allow_upload {
                        "授权允许"
                    } else {
                        "禁止上传"
                    },
                    j.upload_bytes_per_second as f64 / 1024.,
                    j.uploaded_bytes,
                    j.seeding_seconds
                );
            }
            if let Some(bt) = j.bt {
                println!(
                    "  接收 {:.1} KiB/s · 节点 {} 活跃，{} 已连接，{} 连接中",
                    j.bytes_per_second as f64 / 1024.,
                    bt.active_peers,
                    bt.connected_peers,
                    bt.connecting_peers
                );
                println!(
                    "  {} · {} · {}",
                    bt.activity.label(),
                    bt.last_payload(),
                    bt.sources()
                );
            }
            if j.queue_position > 0 {
                println!("  队列第 {} 位", j.queue_position);
            }
            if let Some(at) = j
                .start_at
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            {
                println!(
                    "  计划开始  {}",
                    at.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S")
                );
            }
            if !j.message.is_empty() {
                println!("  {}", j.message);
            }
            if let Some(hash) = &j.sha256 {
                println!("  SHA-256  {hash}");
            }
        }
        if items.is_empty() {
            println!("暂无任务");
        }
    }
    Ok(())
}

async fn perform(args: Args) -> Result<(), String> {
    let root = data_folder();
    let json = args.json;
    if let Action::Inspect {
        source: input,
        public_magnet,
    } = args.action
    {
        let preview = ofdown::preview_bt(&root, &source(input)?, public_magnet).await?;
        if json {
            println!(
                "{}",
                serde_json::to_string(&preview).map_err(|_| "无法生成种子清单")?
            );
        } else {
            println!("{}  {}", preview.info_hash, preview.name);
            for file in preview.files {
                println!("{}  {} B  {}", file.index, file.bytes, file.path);
            }
        }
        return Ok(());
    }
    if let Action::Send { url } = args.action {
        let response = bridge::send(&root, &source(url)?).await;
        if response != "accepted" {
            return Err(format!("桌面端未接受链接 · {response}"));
        }
        println!(
            "{}",
            if json {
                r#"{"status":"accepted"}"#
            } else {
                "请在桌面端确认下载"
            }
        );
        return Ok(());
    }
    let detached = matches!(
        args.action,
        Action::Download { detach: true, .. }
            | Action::Resume { detach: true, .. }
            | Action::Seed { detach: true, .. }
    );
    let mut app = if detached {
        None
    } else if matches!(args.action, Action::Serve) {
        match Service::serve(root.clone()) {
            Ok(s) => Some(s),
            Err(e) if e.contains("已经在运行") => return Err(e),
            Err(e) => return Err(e),
        }
    } else {
        match Service::headless(root.clone()) {
            Ok(s) => Some(s),
            Err(e) if e.contains("已经在运行") => None,
            Err(e) => return Err(e),
        }
    };
    if let Some(s) = &app {
        s.listen(|_, reply| {
            let _ = reply.send(false);
        })?;
    }
    if matches!(args.action, Action::Serve) {
        let service = app.as_mut().ok_or("OFDown 已经在运行")?;
        if json {
            println!(r#"{{"status":"ready"}}"#);
        } else {
            println!("OFDown 已就绪 · Ctrl+C 保存进度并退出");
        }
        tokio::signal::ctrl_c()
            .await
            .map_err(|_| "无法等待退出信号")?;
        service.shutdown();
        return Ok(());
    }
    let endpoint = Endpoint {
        app: app.as_ref(),
        root,
    };
    match args.action {
        Action::Rss { cmd } => {
            use ofdown::{AutomationControl, AutomationReply};
            match cmd {
                RssAction::Status => {
                    let AutomationReply::Report(report) =
                        endpoint.automation(AutomationControl::Status).await?
                    else {
                        return Err("无效的自动化响应".into());
                    };
                    print_automation_report(&report, json, false)?;
                }
                RssAction::Refresh => {
                    let AutomationReply::Report(report) = endpoint
                        .automation(AutomationControl::RefreshRss { run_rules: true })
                        .await?
                    else {
                        return Err("无效的自动化响应".into());
                    };
                    print_automation_report(&report, json, false)?;
                }
                RssAction::Export { out } => {
                    let AutomationReply::RulesJson(rules_json) =
                        endpoint.automation(AutomationControl::ExportRules).await?
                    else {
                        return Err("无效的规则导出响应".into());
                    };
                    if let Some(path) = out {
                        std::fs::write(&path, &rules_json).map_err(|_| "写入规则 JSON 文件失败")?;
                        if json {
                            println!("{}", serde_json::json!({ "exported": true, "path": path }));
                        } else {
                            println!("已导出 RSS 下载规则至 {}", path.display());
                        }
                    } else {
                        println!("{rules_json}");
                    }
                }
                RssAction::Import { file, inline_json } => {
                    let raw_json = match inline_json {
                        Some(raw) => raw,
                        None => read_rules_input(&file)?,
                    };
                    let AutomationReply::Imported { imported, total } = endpoint
                        .automation(AutomationControl::ImportRules { raw_json })
                        .await?
                    else {
                        return Err("无效的规则导入响应".into());
                    };
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({ "imported": imported, "total": total })
                        );
                    } else {
                        println!("已导入 {imported} 条规则（当前共 {total} 条）");
                    }
                }
            }
            return Ok(());
        }
        Action::Watch { cmd } => {
            use ofdown::{AutomationControl, AutomationReply};
            let ctl = match cmd {
                WatchAction::Status => AutomationControl::Status,
                WatchAction::Scan { import } => AutomationControl::ScanWatch { import },
            };
            let AutomationReply::Report(report) = endpoint.automation(ctl).await? else {
                return Err("无效的监控扫描响应".into());
            };
            print_automation_report(&report, json, true)?;
            return Ok(());
        }
        Action::Web { cmd } => {
            let standalone = endpoint.app.is_some();
            let status = match cmd {
                WebAction::Status => endpoint.web(WebControl::Status).await?,
                WebAction::Enable => endpoint.web(WebControl::SetEnabled(true)).await?,
                WebAction::Disable => endpoint.web(WebControl::SetEnabled(false)).await?,
                WebAction::SetPassword { password } => {
                    let pw = read_input(password)?;
                    endpoint.web(WebControl::SetPassword(pw)).await?
                }
                WebAction::Config {
                    bind,
                    port,
                    username,
                    https,
                    cert,
                    key,
                    bypass_localhost,
                    bypass_subnet,
                    whitelist,
                    max_failures,
                    ban_minutes,
                    session_minutes,
                    clickjacking,
                    csrf,
                    secure_cookie,
                    host_validation,
                    server_domains,
                    custom_headers_enabled,
                    custom_headers,
                    clear_custom_headers,
                    enable,
                } => {
                    let current = endpoint.web(WebControl::Status).await?;
                    let mut opts = current.options;
                    if let Some(v) = bind {
                        opts.bind_ip = v;
                    }
                    if let Some(v) = port {
                        opts.port = v;
                    }
                    if let Some(v) = username {
                        opts.username = v;
                    }
                    if let Some(v) = https {
                        opts.https = v;
                    }
                    if let Some(v) = cert {
                        opts.cert_path = Some(v);
                    }
                    if let Some(v) = key {
                        opts.key_path = Some(v);
                    }
                    if let Some(v) = bypass_localhost {
                        opts.bypass_localhost = v;
                    }
                    if let Some(v) = bypass_subnet {
                        opts.bypass_subnet_auth = v;
                    }
                    if let Some(v) = whitelist {
                        opts.auth_subnet_whitelist = v
                            .split([',', ';', '\n'])
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    if let Some(v) = max_failures {
                        opts.ban_max_failures = v;
                    }
                    if let Some(v) = ban_minutes {
                        opts.ban_minutes = v;
                    }
                    if let Some(v) = session_minutes {
                        opts.session_timeout_minutes = v;
                    }
                    if let Some(v) = clickjacking {
                        opts.clickjacking_protection = v;
                    }
                    if let Some(v) = csrf {
                        opts.csrf_protection = v;
                    }
                    if let Some(v) = secure_cookie {
                        opts.secure_cookie = v;
                    }
                    if let Some(v) = host_validation {
                        opts.host_validation = v;
                    }
                    if let Some(v) = server_domains {
                        opts.server_domains = v;
                    }
                    if let Some(v) = custom_headers_enabled {
                        opts.custom_headers_enabled = v;
                    }
                    if clear_custom_headers {
                        opts.custom_headers.clear();
                    }
                    if !custom_headers.is_empty() {
                        opts.custom_headers.extend(custom_headers);
                    }
                    if let Some(v) = enable {
                        opts.enabled = v;
                    }
                    endpoint
                        .web(WebControl::SaveProfile {
                            options: Box::new(opts),
                            new_password: None,
                        })
                        .await?
                }
            };
            print_web_status(&status, json, standalone)?;
            return Ok(());
        }
        Action::SeedingConfig {
            enable,
            while_downloading,
            after_finish,
            upload_limit,
            alt_upload_limit,
            max_seeds,
            slow_kib,
            ratio_enable,
            ratio,
            duration_enable,
            duration_min,
            limit_action,
            prevent_sleep,
            listen,
            port,
            random_port,
            new_port_each_start,
        } => {
            let standalone = endpoint.app.is_some();
            let has_changes = enable.is_some()
                || while_downloading.is_some()
                || after_finish.is_some()
                || upload_limit.is_some()
                || alt_upload_limit.is_some()
                || max_seeds.is_some()
                || slow_kib.is_some()
                || ratio_enable.is_some()
                || ratio.is_some()
                || duration_enable.is_some()
                || duration_min.is_some()
                || limit_action.is_some()
                || prevent_sleep.is_some()
                || listen.is_some()
                || port.is_some()
                || random_port.is_some()
                || new_port_each_start.is_some();
            let opts = if has_changes {
                let mut opts = endpoint.seeding(SeedingControl::Get).await?;
                if let Some(v) = enable {
                    opts.enabled = v;
                }
                if let Some(v) = while_downloading {
                    opts.allow_while_downloading = v;
                }
                if let Some(v) = after_finish {
                    opts.seed_after_finish = v;
                }
                if let Some(v) = upload_limit {
                    opts.global_upload_kib = v;
                }
                if let Some(v) = alt_upload_limit {
                    opts.alternate_upload_kib = v;
                }
                if let Some(v) = max_seeds {
                    opts.max_active_seeds = v;
                }
                if let Some(v) = slow_kib {
                    opts.upload_slow_kib = v;
                }
                if let Some(v) = ratio_enable {
                    opts.ratio_limit_enabled = v;
                }
                if let Some(v) = ratio {
                    if !v.is_finite() || !(0.10..=100.0).contains(&v) {
                        return Err("分享率阈值必须在 0.10–100.00 倍之间".into());
                    }
                    opts.ratio_limit_milli = (v * 1000.0).round() as u32;
                }
                if let Some(v) = duration_enable {
                    opts.duration_limit_enabled = v;
                }
                if let Some(v) = duration_min {
                    opts.duration_limit_minutes = v;
                }
                if let Some(v) = limit_action.as_deref() {
                    opts.limit_action = match v {
                        "pause" => SeedingLimitAction::PauseSeeding,
                        _ => SeedingLimitAction::StopSeeding,
                    };
                }
                if let Some(v) = prevent_sleep {
                    opts.prevent_sleep_while_seeding = v;
                }
                if let Some(v) = listen {
                    opts.listen_enabled = v;
                }
                if let Some(v) = port {
                    opts.listen_port = v;
                }
                if let Some(v) = random_port {
                    opts.random_port = v;
                }
                if let Some(v) = new_port_each_start {
                    opts.new_port_each_start = v;
                }
                opts.validate()?;
                endpoint
                    .seeding(SeedingControl::Save(Box::new(opts)))
                    .await?
            } else {
                endpoint.seeding(SeedingControl::Get).await?
            };
            print_seeding_options(&opts, json, standalone)?;
            return Ok(());
        }
        _ => {}
    }
    let (cmd, wait, one) = match args.action {
        Action::Download {
            source: input,
            dir,
            name,
            sha256,
            single,
            connections,
            at,
            files,
            info_hash,
            only_add,
            public_magnet,
            seed,
            ..
        } => {
            let folder = std::path::absolute(dir).map_err(|_| "保存目录无效")?;
            let input = source(input)?;
            if seed
                && (connections.is_some()
                    || ofdown::parse_source(&input).is_ok_and(|(p, _)| !p.p2p()))
            {
                return Err("--seed 仅适用于 BT 种子或磁力链接".into());
            }
            let at = at.as_deref().map(ofdown::parse_schedule).transpose()?;
            if let Some(range_limit) = connections {
                if !(2..=32).contains(&range_limit)
                    || single
                    || files.is_some()
                    || only_add
                    || public_magnet
                {
                    return Err("分段上限为 2–32，仅适用于 HTTP 自动分段".into());
                }
                (
                    Control::AddHttp {
                        input,
                        name,
                        folder,
                        sha256,
                        range_limit,
                        at,
                    },
                    true,
                    true,
                )
            } else if files.is_some() || only_add || public_magnet {
                let preview = ofdown::preview_bt(&endpoint.root, &input, public_magnet).await?;
                if info_hash.is_some_and(|hash| !hash.eq_ignore_ascii_case(&preview.info_hash)) {
                    return Err("种子信息哈希已变化，请重新读取文件清单".into());
                }
                let files =
                    match files {
                        None => preview.files.iter().map(|file| file.index).collect(),
                        Some(raw) => {
                            let mut ids = raw
                                .split(',')
                                .map(|value| value.trim().parse::<usize>())
                                .collect::<Result<Vec<_>, _>>()
                                .map_err(|_| "文件编号必须为逗号分隔的整数")?;
                            ids.sort_unstable();
                            ids.dedup();
                            if ids.iter().any(|id| {
                                preview
                                    .files
                                    .binary_search_by_key(id, |file| file.index)
                                    .is_err()
                            }) {
                                return Err("种子清单中没有选定的文件编号".into());
                            }
                            if !preview.files.iter().any(|file| {
                                file.bytes > 0 && ids.binary_search(&file.index).is_ok()
                            }) {
                                return Err("请至少选择一个有内容的文件".into());
                            }
                            ids
                        }
                    };
                (
                    Control::AddBt {
                        input,
                        folder,
                        name,
                        sha256,
                        selection: BtSelection {
                            info_hash: preview.info_hash,
                            files,
                        },
                        public: public_magnet,
                        paused: only_add,
                        at,
                        seed,
                    },
                    !only_add,
                    true,
                )
            } else {
                (
                    Control::Add {
                        input,
                        name,
                        folder,
                        sha256,
                        single,
                        at,
                        seed,
                    },
                    true,
                    true,
                )
            }
        }
        Action::Resume { id, .. } => (Control::Resume(id), true, true),
        Action::Seed { id, .. } => (Control::Seed(id), true, true),
        Action::StopSeed { id } => (Control::StopSeed(id), false, true),
        Action::AllowUpload { id, allowed } => {
            (Control::SetUploadAllowed { id, allowed }, false, true)
        }
        Action::Prioritize { id } => (Control::Prioritize(id), false, true),
        Action::Pause { id } => (Control::Pause(id), false, true),
        Action::Status { id } => (Control::Status(id), false, true),
        Action::List { offset, count } => (
            Control::List {
                offset,
                count: count as usize,
            },
            false,
            false,
        ),
        _ => unreachable!(),
    };
    let mut results = endpoint.call(cmd).await?;
    if wait && !detached {
        let id = results.first().ok_or("找不到已创建的任务")?.id.clone();
        if !json {
            eprintln!("任务 {id} · Ctrl+C 停止等待");
        }
        let mut previous = std::time::Instant::now();
        let interrupt = tokio::signal::ctrl_c();
        tokio::pin!(interrupt);
        loop {
            let state = results.first().ok_or("找不到任务")?;
            if state.phase.group() != 1 {
                break;
            }
            if !json && previous.elapsed() >= Duration::from_secs(1) {
                if state.phase == Phase::Seeding || state.upload_bytes_per_second > 0 {
                    eprintln!(
                        "{}  已上传 {} B  ↑ {:.1} KiB/s",
                        state.phase.label(),
                        state.uploaded_bytes,
                        state.upload_bytes_per_second as f64 / 1024.
                    );
                } else {
                    eprintln!(
                        "{}  {} B  {} KiB/s",
                        state.phase.label(),
                        state.bytes,
                        state.bytes_per_second / 1024
                    );
                }
                previous = std::time::Instant::now();
            }
            tokio::select! {
                _=&mut interrupt=> {
                    if endpoint.app.is_some() {
                        let _=endpoint.call(Control::Pause(id.clone())).await;
                    }
                    return Err("已停止等待，独立进程将保存进度并退出，已有桌面任务可在窗口中管理".into());
                },
                _=tokio::time::sleep(Duration::from_millis(350))=>()
            }
            results = endpoint.call(Control::Status(id.clone())).await?;
        }
    }
    print_status(&results, json, one)?;
    if wait && !detached && results.first().is_some_and(|s| s.phase != Phase::Done) {
        return Err("下载尚未完成".into());
    }
    Ok(())
}

fn execute(args: Args) -> Result<(), String> {
    if let Some(host) = args.remote {
        return remote(&host, args.action, args.json);
    }
    let args = if matches!(args.action, Action::Rpc) {
        request()?
    } else {
        args
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|rt| rt.block_on(perform(args)))
}

fn main() -> ExitCode {
    let args = Args::parse();
    let json = args.json || matches!(args.action, Action::Rpc);
    match execute(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if json {
                eprintln!("{}", serde_json::json!({"error":e}));
            } else {
                eprintln!("OFDown · {e}");
            }
            ExitCode::FAILURE
        }
    }
}
