//! 第八阶段可选受控 Web 管理模块（默认关闭、默认绑定本机回环）：
//! 提供强密码哈希与防暴力破解封禁、Cookie 会话、CSRF/点击劫持/Host 头防护、
//! 可选 rustls HTTPS 证书加载与脱敏任务查询控制面，明确禁止 UPnP 外网自动端口转发与 DDNS。
mod ui;

use crate::{Logger, Phase, Result, logging, source};
use axum::{
    Extension, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path as AxumPath, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder as ServerBuilder,
    service::TowerToHyperService,
};
use ipnet::IpNet;
use ring::{
    pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    net::{IpAddr, SocketAddr},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, oneshot, watch},
};
use tokio_rustls::TlsAcceptor;

pub const MAX_WHITELIST_CIDRS: usize = 32;
pub const MAX_CUSTOM_HEADERS: usize = 16;
pub const MAX_PEM_BYTES: u64 = 1024 * 1024;
const PBKDF2_ITERS: u32 = 120_000;
const MAX_ACTIVE_SESSIONS: usize = 256;
const MAX_ACTIVE_BANS: usize = 2048;
const MAX_WEB_CONNECTIONS: usize = 64;
const DUMMY_SALT: [u8; 16] = [0x4f; 16];
const DUMMY_HASH: [u8; 32] = [0x7a; 32];

/// 禁止被自定义 HTTP 响应头覆盖的核心安全与传输头名称（全小写）。
const PROTECTED_HEADERS: &[&str] = &[
    "set-cookie",
    "cookie",
    "content-security-policy",
    "x-frame-options",
    "x-content-type-options",
    "strict-transport-security",
    "referrer-policy",
    "www-authenticate",
    "access-control-allow-origin",
    "access-control-allow-credentials",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "content-type",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "location",
    "host",
    "server",
];

/// 第八阶段 Web 管理选项（安全参数配置，与加密凭据同存 `settings id=8`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebOptions {
    pub enabled: bool,
    pub bind_ip: String,
    pub port: u16,
    pub https: bool,
    pub cert_path: Option<PathBuf>,
    pub key_path: Option<PathBuf>,
    pub username: String,
    pub bypass_localhost: bool,
    pub bypass_subnet_auth: bool,
    pub auth_subnet_whitelist: Vec<String>,
    pub ban_max_failures: u16,
    pub ban_minutes: u32,
    pub session_timeout_minutes: u32,
    pub clickjacking_protection: bool,
    pub csrf_protection: bool,
    pub secure_cookie: bool,
    pub host_validation: bool,
    pub server_domains: String,
    pub custom_headers_enabled: bool,
    pub custom_headers: Vec<String>,
}

impl Default for WebOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_ip: "127.0.0.1".into(),
            port: 8080,
            https: false,
            cert_path: None,
            key_path: None,
            username: "admin".into(),
            bypass_localhost: false,
            bypass_subnet_auth: false,
            auth_subnet_whitelist: Vec::new(),
            ban_max_failures: 5,
            ban_minutes: 60,
            session_timeout_minutes: 60,
            clickjacking_protection: true,
            csrf_protection: true,
            secure_cookie: true,
            host_validation: true,
            server_domains: String::new(),
            custom_headers_enabled: false,
            custom_headers: Vec::new(),
        }
    }
}

impl WebOptions {
    pub fn normalized(&self, has_password: bool) -> Result<Self> {
        let mut out = self.clone();
        out.bind_ip = out.bind_ip.trim().to_owned();
        if out.bind_ip.is_empty() {
            out.bind_ip = "127.0.0.1".into();
        }
        out.bind_ip
            .parse::<IpAddr>()
            .map_err(|_| "Web 监听 IP 必须是有效的 IPv4 或 IPv6 地址（如 127.0.0.1）")?;
        if out.port == 0 {
            return Err("Web 监听端口应在 1 至 65535 之间".into());
        }
        out.username = out.username.trim().to_owned();
        if out.username.is_empty()
            || out.username.chars().count() > 64
            || out
                .username
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == ':')
        {
            return Err("Web 用户名应为 1 至 64 位非空字符，且不能包含空白、控制符或冒号".into());
        }
        if !(1..=50).contains(&out.ban_max_failures) {
            return Err("连续失败封禁阈值应在 1 至 50 次之间".into());
        }
        if !(1..=1440).contains(&out.ban_minutes) {
            return Err("IP 封禁时长应在 1 至 1440 分钟之间".into());
        }
        if !(5..=10080).contains(&out.session_timeout_minutes) {
            return Err("Web 会话超时应在 5 至 10080 分钟之间".into());
        }
        if out.auth_subnet_whitelist.len() > MAX_WHITELIST_CIDRS {
            return Err(format!(
                "IP 子网免验证白名单最多支持 {MAX_WHITELIST_CIDRS} 条"
            ));
        }
        let mut clean_nets = Vec::with_capacity(out.auth_subnet_whitelist.len());
        for raw in &out.auth_subnet_whitelist {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let net: IpNet = trimmed
                .parse()
                .map_err(|_| format!("无效的 CIDR 子网规则：{trimmed}"))?;
            clean_nets.push(net.to_string());
        }
        if out.bypass_subnet_auth && clean_nets.is_empty() {
            return Err(
                "启用子网免验证前请至少添加一条有效的 CIDR 网段（如 192.168.1.0/24）".into(),
            );
        }
        out.auth_subnet_whitelist = clean_nets;

        let domains = parse_domains(&out.server_domains)?;
        out.server_domains = domains.join(", ");

        let custom_clean = parse_custom_headers(&out.custom_headers)?;
        out.custom_headers = custom_clean
            .into_iter()
            .map(|(n, v)| format!("{}: {}", n.as_str(), v.to_str().unwrap_or_default()))
            .collect();

        out.cert_path = out.cert_path.take().filter(|p| !p.as_os_str().is_empty());
        out.key_path = out.key_path.take().filter(|p| !p.as_os_str().is_empty());
        if out.https {
            let cert = out
                .cert_path
                .as_deref()
                .ok_or("启用 HTTPS 时必须提供 PEM 证书文件路径")?;
            let key = out
                .key_path
                .as_deref()
                .ok_or("启用 HTTPS 时必须提供 PEM 私钥文件路径")?;
            let _ = build_tls_acceptor(cert, key)?;
        }

        if out.enabled && !has_password {
            return Err("出于安全要求，启用 Web 管理前请先设置至少 8 位登录密码".into());
        }
        Ok(out)
    }

    pub fn bind_addr(&self) -> Result<SocketAddr> {
        let ip: IpAddr = self
            .bind_ip
            .trim()
            .parse()
            .map_err(|_| "Web 监听 IP 无效")?;
        Ok(SocketAddr::new(ip, self.port))
    }

    pub fn header_pairs(&self) -> Result<Vec<(HeaderName, HeaderValue)>> {
        if !self.custom_headers_enabled {
            return Ok(Vec::new());
        }
        parse_custom_headers(&self.custom_headers)
    }

    pub fn allowed_subnets(&self) -> Vec<IpNet> {
        if !self.bypass_subnet_auth {
            return Vec::new();
        }
        self.auth_subnet_whitelist
            .iter()
            .filter_map(|s| s.parse::<IpNet>().ok())
            .collect()
    }
}

/// 持久化在 `settings id=8`（系统级加密存储）的完整 Web 配置与加盐密码哈希。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebProfile {
    pub options: WebOptions,
    pub password_salt: Vec<u8>,
    pub password_hash: Vec<u8>,
}

impl WebProfile {
    pub fn has_password(&self) -> bool {
        self.password_salt.len() == 16 && self.password_hash.len() == 32
    }

    pub fn set_password(&mut self, raw: &str) -> Result<()> {
        if raw.chars().count() < 8 || raw.len() > 256 || raw.chars().any(char::is_control) {
            return Err("Web 登录密码长度需为 8 至 256 位且不能包含控制字符".into());
        }
        let rng = SystemRandom::new();
        let mut salt = [0u8; 16];
        rng.fill(&mut salt)
            .map_err(|_| "系统安全随机数不可用，无法生成密码盐")?;
        let mut hash = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(PBKDF2_ITERS).unwrap(),
            &salt,
            raw.as_bytes(),
            &mut hash,
        );
        self.password_salt = salt.to_vec();
        self.password_hash = hash.to_vec();
        Ok(())
    }

    pub fn verify_credentials(&self, username: &str, password: &str) -> bool {
        let user_ok = ct_eq(username.as_bytes(), self.options.username.as_bytes());
        let (salt, hash) = if self.has_password() {
            (self.password_salt.as_slice(), self.password_hash.as_slice())
        } else {
            (DUMMY_SALT.as_slice(), DUMMY_HASH.as_slice())
        };
        let pw_ok = pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(PBKDF2_ITERS).unwrap(),
            salt,
            password.as_bytes(),
            hash,
        )
        .is_ok();
        user_ok && pw_ok && self.has_password()
    }
}

/// 投影至桌面 `Snapshot`、`ofdown-cli web --json` 与诊断接口的安全脱敏状态（不含密码哈希/盐值）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebStatus {
    pub options: WebOptions,
    pub has_password: bool,
    pub listening: bool,
    pub listen_addr: String,
    pub scheme: String,
    pub active_sessions: usize,
    pub banned_clients: usize,
    pub error: String,
}

/// 发往管理线程与 `bridge` 本地加密管道的 Web 管理指令。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum WebControl {
    Status,
    SetEnabled(bool),
    SetPassword(String),
    SaveProfile {
        options: Box<WebOptions>,
        new_password: Option<String>,
    },
}

/// 来自 Web 管理端受控操作到管理线程的内部指令（与桌面 `Control` 共用统一状态机）。
pub(crate) enum WebCommand {
    Tasks {
        query: String,
        group: i32,
        page: usize,
    },
    Add {
        url: String,
        single: bool,
    },
    Pause(String),
    Resume(String),
    Prioritize(String),
    Remove(String),
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct WebTaskItem {
    pub id: String,
    pub name: String,
    pub protocol: &'static str,
    pub host: String,
    pub bytes: u64,
    pub total: Option<u64>,
    pub ratio: f32,
    pub percent: String,
    pub bytes_per_second: u64,
    pub state: &'static str,
    pub group: i32,
    pub message: String,
    pub can_pause: bool,
    pub pause_reason: Option<&'static str>,
    pub can_resume: bool,
    pub can_prioritize: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct WebTasksResponse {
    pub tasks: Vec<WebTaskItem>,
    pub active: usize,
    pub history_total: usize,
    pub page: usize,
    pub pages: usize,
}

impl WebTasksResponse {
    fn project_item(j: &crate::Job) -> WebTaskItem {
        let g = j.phase.group();
        let units = j.total.is_none() && j.units_total > 0;
        let done_like = matches!(j.phase, Phase::Done | Phase::Seeding);
        let ratio = if done_like {
            1.0
        } else if units {
            j.units_done as f32 / j.units_total as f32
        } else {
            j.total
                .filter(|t| *t != 0)
                .map_or(0.0, |t| j.bytes as f32 / t as f32)
        };
        let percent = if done_like || j.total.is_some() || units {
            format!("{}%", (ratio * 100.0) as i32)
        } else {
            "—".into()
        };
        let can_pause = j.can_pause();
        let pause_reason = j.pause_disabled_reason();
        let can_resume = j.can_resume();
        let can_prioritize = j.phase == Phase::Queued || (j.phase == Phase::RetryWait && j.yielded);
        WebTaskItem {
            id: j.id.clone(),
            name: j.name.clone(),
            protocol: j.protocol.label(),
            host: j.host.clone(),
            bytes: j.bytes,
            total: j.total,
            ratio,
            percent,
            bytes_per_second: if j.phase == Phase::Seeding {
                j.upload_rate.max(0.0) as u64
            } else {
                j.rate.max(0.0) as u64
            },
            state: j.phase.label(),
            group: g,
            message: logging::sanitize_message(&j.message),
            can_pause,
            pause_reason,
            can_resume,
            can_prioritize,
        }
    }

    pub fn from_parts(
        active_jobs: &[crate::Job],
        done_jobs: &[crate::Job],
        history_total: usize,
        page: usize,
        pages: usize,
        query: &str,
        group: i32,
    ) -> Self {
        let q = query.trim().to_lowercase();
        let active = active_jobs.iter().filter(|j| j.phase.group() == 1).count();
        let mut tasks = Vec::new();
        let mut seen = std::collections::HashSet::new();
        if group != 4 {
            for j in active_jobs {
                let g = j.phase.group();
                if g == 4 || (group != 0 && g != group) {
                    continue;
                }
                if !q.is_empty()
                    && !j.name.to_lowercase().contains(&q)
                    && !j.host.to_lowercase().contains(&q)
                {
                    continue;
                }
                if seen.insert(j.id.as_str()) {
                    tasks.push(Self::project_item(j));
                }
            }
        }
        if group == 0 || group == 4 {
            for j in done_jobs {
                if j.phase != Phase::Done {
                    continue;
                }
                if !q.is_empty()
                    && !j.name.to_lowercase().contains(&q)
                    && !j.host.to_lowercase().contains(&q)
                {
                    continue;
                }
                if seen.insert(j.id.as_str()) {
                    tasks.push(Self::project_item(j));
                }
            }
        }
        Self {
            tasks,
            active,
            history_total,
            page,
            pages,
        }
    }
}

/// 校验并筛选网页端提交的新增下载链接：仅接受 HTTP(S)/FTP/HLS/磁力，严禁通过网页触发本地 `.torrent`/`file://` 探测。
pub fn validate_web_add_url(raw: &str) -> Result<String> {
    let clean = source::normalized(raw)?;
    let (proto, _) = source::parse_source(&clean)?;
    if proto == crate::Protocol::Torrent {
        return Err("Web 端不支持打开服务端本地种子路径，请使用磁力链接或桌面端".into());
    }
    Ok(clean)
}

fn validate_regular_file(path: &Path, max_bytes: u64, label: &str) -> Result<Vec<u8>> {
    if !path.is_absolute() {
        return Err(format!("{label}必须是绝对路径"));
    }
    let meta = fs::symlink_metadata(path).map_err(|_| format!("找不到{label}，请检查路径"))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!("{label}不能是符号链接或重解析点"));
        }
    }
    #[cfg(unix)]
    if meta.file_type().is_symlink() {
        return Err(format!("{label}不能是符号链接"));
    }
    if !meta.is_file() || meta.len() == 0 || meta.len() > max_bytes {
        return Err(format!("{label}必须是 1 字节至 1 MiB 之间的常规文件"));
    }
    fs::read(path).map_err(|_| format!("无法读取{label}"))
}

fn build_tls_acceptor(cert_path: &Path, key_path: &Path) -> Result<TlsAcceptor> {
    let cert_bytes = validate_regular_file(cert_path, MAX_PEM_BYTES, "TLS 证书文件")?;
    let key_bytes = validate_regular_file(key_path, MAX_PEM_BYTES, "TLS 私钥文件")?;
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&cert_bytes)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| "无法解析 PEM 证书链")?;
    if certs.is_empty() {
        return Err("PEM 证书文件中未找到有效证书".into());
    }
    let key: PrivateKeyDer<'static> = PrivateKeyDer::from_pem_slice(&key_bytes)
        .map_err(|_| "无法解析 PEM 私钥文件（支持 PKCS#8 / RSA / EC 私钥）")?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| "无法初始化 TLS 协议配置")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|_| "TLS 证书与私钥不匹配或格式无效")?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

fn parse_domains(raw: &str) -> Result<Vec<String>> {
    let mut domains = Vec::new();
    for part in raw.split([',', ';', '\n', ' ']) {
        let d = part.trim().trim_matches(['[', ']']).to_ascii_lowercase();
        if d.is_empty() {
            continue;
        }
        if d.len() > 253
            || d.contains(['/', '\\', '?', '#', '@'])
            || d.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(format!("服务器域名格式无效：{part}"));
        }
        if !domains.contains(&d) {
            domains.push(d);
        }
    }
    if domains.len() > 32 {
        return Err("服务器域名最多填写 32 个".into());
    }
    Ok(domains)
}

fn parse_custom_headers(lines: &[String]) -> Result<Vec<(HeaderName, HeaderValue)>> {
    let clean_lines: Vec<&str> = lines
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if clean_lines.len() > MAX_CUSTOM_HEADERS {
        return Err(format!("自定义 HTTP 头最多支持 {MAX_CUSTOM_HEADERS} 条"));
    }
    let mut out = Vec::with_capacity(clean_lines.len());
    for line in clean_lines {
        let (raw_name, raw_val) = line
            .split_once(':')
            .ok_or_else(|| format!("自定义头需使用“名称: 值”格式：{line}"))?;
        let name_str = raw_name.trim().to_ascii_lowercase();
        if PROTECTED_HEADERS.contains(&name_str.as_str()) {
            return Err(format!("出于安全策略，不允许覆盖内置响应头：{name_str}"));
        }
        let name = HeaderName::from_bytes(name_str.as_bytes())
            .map_err(|_| format!("自定义 HTTP 头名称无效：{raw_name}"))?;
        let val_str = raw_val.trim();
        if val_str.len() > 1024 || val_str.chars().any(|c| c.is_control()) {
            return Err(format!(
                "自定义 HTTP 头值包含非法字符或过长：{}",
                name.as_str()
            ));
        }
        let val = HeaderValue::from_str(val_str)
            .map_err(|_| format!("自定义 HTTP 头值包含非法 ASCII 字符：{}", name.as_str()))?;
        out.push((name, val));
    }
    Ok(out)
}

struct SessionEntry {
    username: String,
    csrf_token: String,
    last_seen: Instant,
}

struct FailEntry {
    count: u16,
    banned_until: Option<Instant>,
}

struct SecurityStore {
    sessions: HashMap<String, SessionEntry>,
    failures: HashMap<IpAddr, FailEntry>,
}

impl SecurityStore {
    fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            failures: HashMap::new(),
        }
    }

    fn prune(&mut self, timeout: Duration, now: Instant) {
        self.sessions
            .retain(|_, s| now.saturating_duration_since(s.last_seen) < timeout);
        self.failures
            .retain(|_, f| f.banned_until.is_some_and(|until| until > now) || f.count > 0);
    }

    fn check_ban(&mut self, ip: IpAddr, now: Instant) -> bool {
        if let Some(entry) = self.failures.get_mut(&ip)
            && let Some(until) = entry.banned_until
        {
            if now < until {
                return true;
            }
            entry.banned_until = None;
            entry.count = 0;
        }
        false
    }

    fn record_failure(&mut self, ip: IpAddr, max: u16, ban_dur: Duration, now: Instant) -> bool {
        if self.failures.len() >= MAX_ACTIVE_BANS && !self.failures.contains_key(&ip) {
            self.failures
                .retain(|_, f| f.banned_until.is_some_and(|u| u > now));
            if self.failures.len() >= MAX_ACTIVE_BANS
                && let Some(k) = self.failures.keys().next().copied()
            {
                self.failures.remove(&k);
            }
        }
        let entry = self.failures.entry(ip).or_insert(FailEntry {
            count: 0,
            banned_until: None,
        });
        entry.count = entry.count.saturating_add(1);
        if entry.count >= max {
            entry.banned_until = Some(now + ban_dur);
            true
        } else {
            false
        }
    }

    fn clear_failures(&mut self, ip: IpAddr) {
        self.failures.remove(&ip);
    }

    fn issue_session(
        &mut self,
        username: &str,
        timeout: Duration,
        now: Instant,
    ) -> Result<(String, String)> {
        self.prune(timeout, now);
        if self.sessions.len() >= MAX_ACTIVE_SESSIONS
            && let Some(oldest) = self
                .sessions
                .iter()
                .min_by_key(|(_, s)| s.last_seen)
                .map(|(k, _)| k.clone())
        {
            self.sessions.remove(&oldest);
        }
        let sid = random_hex(32)?;
        let csrf = random_hex(24)?;
        self.sessions.insert(
            sid.clone(),
            SessionEntry {
                username: username.to_owned(),
                csrf_token: csrf.clone(),
                last_seen: now,
            },
        );
        Ok((sid, csrf))
    }

    fn validate_session(
        &mut self,
        sid: &str,
        timeout: Duration,
        now: Instant,
    ) -> Option<(String, String)> {
        let entry = self.sessions.get_mut(sid)?;
        if now.saturating_duration_since(entry.last_seen) >= timeout {
            self.sessions.remove(sid);
            return None;
        }
        entry.last_seen = now;
        Some((entry.username.clone(), entry.csrf_token.clone()))
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    let mut diff = (a.len() ^ b.len()) as u8;
    for (x, y) in ha.iter().zip(hb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn random_hex(bytes: usize) -> Result<String> {
    let rng = SystemRandom::new();
    let mut buf = vec![0u8; bytes];
    rng.fill(&mut buf).map_err(|_| "安全随机数生成失败")?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Clone)]
struct WebApp {
    profile: WebProfile,
    bind_ip: IpAddr,
    subnets: Vec<IpNet>,
    domains: Vec<String>,
    custom_headers: Vec<(HeaderName, HeaderValue)>,
    store: Arc<Mutex<SecurityStore>>,
    manager_tx: mpsc::SyncSender<crate::manager::Event>,
    logger: Arc<Logger>,
}

impl WebApp {
    fn session_timeout(&self) -> Duration {
        Duration::from_secs(u64::from(self.profile.options.session_timeout_minutes) * 60)
    }

    fn is_host_allowed(&self, headers: &HeaderMap) -> bool {
        if !self.profile.options.host_validation {
            return true;
        }
        let hosts: Vec<_> = headers.get_all(header::HOST).iter().collect();
        if hosts.len() != 1 {
            return false;
        }
        let Ok(raw) = hosts[0].to_str() else {
            return false;
        };
        let Some(host) = extract_host_only(raw) else {
            return false;
        };
        let bind_str = self.bind_ip.to_string().to_ascii_lowercase();
        if host == bind_str {
            return true;
        }
        if (self.bind_ip.is_loopback() || self.bind_ip.is_unspecified())
            && matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1")
        {
            return true;
        }
        self.domains.iter().any(|d| d == &host)
    }

    fn is_bypass_allowed(&self, peer_ip: IpAddr) -> bool {
        (self.profile.options.bypass_localhost && peer_ip.is_loopback())
            || (self.profile.options.bypass_subnet_auth
                && self.subnets.iter().any(|net| net.contains(&peer_ip)))
    }

    async fn call_manager(
        &self,
        cmd: WebCommand,
    ) -> std::result::Result<serde_json::Value, (StatusCode, String)> {
        let (tx, rx) = oneshot::channel();
        self.manager_tx
            .try_send(crate::manager::Event::WebControl(cmd, tx))
            .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "任务管理器忙".into()))?;
        let res = rx
            .await
            .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "任务管理器已停止".into()))?;
        res.map_err(|e| (StatusCode::BAD_REQUEST, e))
    }
}

fn extract_host_only(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if let Some(rest) = s.strip_prefix('[') {
        let (ip, after) = rest.split_once(']')?;
        if !after.is_empty() && !after.starts_with(':') {
            return None;
        }
        return Some(ip.to_ascii_lowercase());
    }
    let host = match s.rsplit_once(':') {
        Some((h, port)) if port.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => return None,
        None => s,
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for hdr in headers.get_all(header::COOKIE) {
        let Ok(s) = hdr.to_str() else {
            continue;
        };
        for pair in s.split(';') {
            let Some((k, v)) = pair.trim().split_once('=') else {
                continue;
            };
            if k.trim() == name {
                return Some(v.trim().to_owned());
            }
        }
    }
    None
}

fn json_resp<T: Serialize>(status: StatusCode, body: &T) -> Response {
    let text = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
    (
        status,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        text,
    )
        .into_response()
}

fn err_resp(status: StatusCode, msg: &str) -> Response {
    json_resp(status, &serde_json::json!({ "error": msg }))
}

fn build_cookie_header(name: &str, value: &str, max_age_secs: Option<u32>, secure: bool) -> String {
    let mut s = format!("{name}={value}; Path=/; HttpOnly; SameSite=Strict");
    if let Some(age) = max_age_secs {
        s.push_str(&format!("; Max-Age={age}"));
    }
    if secure {
        s.push_str("; Secure");
    }
    s
}

async fn security_middleware(
    State(app): State<Arc<WebApp>>,
    Extension(peer): Extension<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    let mut resp = if !app.is_host_allowed(req.headers()) {
        err_resp(StatusCode::FORBIDDEN, "Host 头校验未通过，请求已拦截")
    } else if req.method() == Method::POST && app.profile.options.csrf_protection {
        let same_origin = check_origin_matches_host(req.headers(), &app);
        if !same_origin {
            err_resp(StatusCode::FORBIDDEN, "跨源请求已被 CSRF 防护拒绝")
        } else {
            let _ = peer;
            next.run(req).await
        }
    } else {
        next.run(req).await
    };

    let h = resp.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

    let mut csp = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'".to_owned();
    if app.profile.options.clickjacking_protection {
        h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        csp.push_str("; frame-ancestors 'none'");
    }
    if let Ok(csp_val) = HeaderValue::from_str(&csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, csp_val);
    }
    for (k, v) in &app.custom_headers {
        if !PROTECTED_HEADERS.contains(&k.as_str()) {
            h.append(k.clone(), v.clone());
        }
    }
    resp
}

fn check_origin_matches_host(headers: &HeaderMap, app: &WebApp) -> bool {
    let Some(host_hdr) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some(expected_host) = extract_host_only(host_hdr) else {
        return false;
    };
    if let Some(origin) = headers.get(header::ORIGIN) {
        let Ok(origin_str) = origin.to_str() else {
            return false;
        };
        let Ok(url) = reqwest::Url::parse(origin_str) else {
            return false;
        };
        let origin_host = url
            .host_str()
            .map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase())
            .unwrap_or_default();
        let expected_scheme = if app.profile.options.https {
            "https"
        } else {
            "http"
        };
        return origin_host == expected_host && url.scheme() == expected_scheme;
    }
    true
}

async fn index_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        Html(ui::HTML),
    )
}

async fn session_handler(
    State(app): State<Arc<WebApp>>,
    Extension(peer): Extension<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let now = Instant::now();
    let timeout = app.session_timeout();
    let secure_flag = app.profile.options.https && app.profile.options.secure_cookie;
    let mut store = app.store.lock().unwrap();
    store.prune(timeout, now);
    if let Some(sid) = extract_cookie(&headers, "ofdown_sid")
        && let Some((user, csrf)) = store.validate_session(&sid, timeout, now)
    {
        return json_resp(
            StatusCode::OK,
            &serde_json::json!({
                "authenticated": true,
                "auth_bypass": false,
                "username": user,
                "csrf_token": csrf,
                "version": env!("CARGO_PKG_VERSION"),
            }),
        );
    }
    drop(store);

    if app.is_bypass_allowed(peer.ip()) {
        // 免验证模式下若启用了 CSRF 防护，自动签发仅作用域同源的只写 CSRF Cookie + Token。
        if let Some(existing_csrf) = extract_cookie(&headers, "ofdown_bypass_csrf")
            && existing_csrf.len() == 48
            && existing_csrf.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return json_resp(
                StatusCode::OK,
                &serde_json::json!({
                    "authenticated": true,
                    "auth_bypass": true,
                    "username": app.profile.options.username,
                    "csrf_token": existing_csrf,
                    "version": env!("CARGO_PKG_VERSION"),
                }),
            );
        }
        let Ok(csrf) = random_hex(24) else {
            return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "无法生成会话令牌");
        };
        let mut resp = json_resp(
            StatusCode::OK,
            &serde_json::json!({
                "authenticated": true,
                "auth_bypass": true,
                "username": app.profile.options.username,
                "csrf_token": csrf,
                "version": env!("CARGO_PKG_VERSION"),
            }),
        );
        if let Ok(cookie) = HeaderValue::from_str(&build_cookie_header(
            "ofdown_bypass_csrf",
            &csrf,
            Some(app.profile.options.session_timeout_minutes * 60),
            secure_flag,
        )) {
            resp.headers_mut().insert(header::SET_COOKIE, cookie);
        }
        return resp;
    }

    json_resp(
        StatusCode::OK,
        &serde_json::json!({
            "authenticated": false,
            "auth_bypass": false,
            "csrf_token": "",
            "version": env!("CARGO_PKG_VERSION"),
        }),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginReq {
    username: String,
    password: String,
}

async fn login_handler(
    State(app): State<Arc<WebApp>>,
    Extension(peer): Extension<SocketAddr>,
    body: Bytes,
) -> Response {
    let now = Instant::now();
    {
        let mut store = app.store.lock().unwrap();
        if store.check_ban(peer.ip(), now) {
            return err_resp(
                StatusCode::TOO_MANY_REQUESTS,
                "连续登录失败次数过多，该来源 IP 已被临时封禁",
            );
        }
    }
    let Ok(req) = serde_json::from_slice::<LoginReq>(&body) else {
        return err_resp(StatusCode::BAD_REQUEST, "登录请求格式无效");
    };
    let ok = app.profile.verify_credentials(&req.username, &req.password);
    let mut store = app.store.lock().unwrap();
    if !ok {
        let banned = store.record_failure(
            peer.ip(),
            app.profile.options.ban_max_failures,
            Duration::from_secs(u64::from(app.profile.options.ban_minutes) * 60),
            now,
        );
        app.logger.record(
            "WEB",
            None,
            if banned {
                "Web 登录失败次数达上限，已临时封禁客户端"
            } else {
                "Web 登录身份校验失败"
            },
        );
        return if banned {
            err_resp(
                StatusCode::TOO_MANY_REQUESTS,
                "连续失败次数过多，该来源 IP 已被临时封禁",
            )
        } else {
            err_resp(StatusCode::UNAUTHORIZED, "用户名或密码错误")
        };
    }
    store.clear_failures(peer.ip());
    let timeout = app.session_timeout();
    let Ok((sid, csrf)) = store.issue_session(&app.profile.options.username, timeout, now) else {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "无法创建 Web 会话");
    };
    drop(store);

    app.logger.record("WEB", None, "Web 会话登录成功");
    let secure_flag = app.profile.options.https && app.profile.options.secure_cookie;
    let cookie_val = build_cookie_header(
        "ofdown_sid",
        &sid,
        Some(app.profile.options.session_timeout_minutes * 60),
        secure_flag,
    );
    let mut resp = json_resp(
        StatusCode::OK,
        &serde_json::json!({
            "ok": true,
            "username": app.profile.options.username,
            "csrf_token": csrf,
        }),
    );
    if let Ok(hdr) = HeaderValue::from_str(&cookie_val) {
        resp.headers_mut().insert(header::SET_COOKIE, hdr);
    }
    resp
}

async fn logout_handler(
    State(app): State<Arc<WebApp>>,
    Extension(peer): Extension<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err((code, msg)) = authorize_request(&app, peer.ip(), &headers, true) {
        return err_resp(code, msg);
    }
    if let Some(sid) = extract_cookie(&headers, "ofdown_sid") {
        app.store.lock().unwrap().sessions.remove(&sid);
    }
    let secure_flag = app.profile.options.https && app.profile.options.secure_cookie;
    let mut resp = json_resp(StatusCode::OK, &serde_json::json!({ "ok": true }));
    if let Ok(hdr) =
        HeaderValue::from_str(&build_cookie_header("ofdown_sid", "", Some(0), secure_flag))
    {
        resp.headers_mut().insert(header::SET_COOKIE, hdr);
    }
    resp
}

fn authorize_request(
    app: &WebApp,
    peer_ip: IpAddr,
    headers: &HeaderMap,
    require_csrf: bool,
) -> std::result::Result<(), (StatusCode, &'static str)> {
    let now = Instant::now();
    let timeout = app.session_timeout();
    let expected_csrf = {
        let mut store = app.store.lock().unwrap();
        if let Some(sid) = extract_cookie(headers, "ofdown_sid")
            && let Some((_user, csrf)) = store.validate_session(&sid, timeout, now)
        {
            Some(csrf)
        } else {
            None
        }
    };
    let csrf_target = match expected_csrf {
        Some(csrf) => csrf,
        None if app.is_bypass_allowed(peer_ip) => {
            extract_cookie(headers, "ofdown_bypass_csrf").unwrap_or_default()
        }
        None => return Err((StatusCode::UNAUTHORIZED, "未登录或会话已过期")),
    };
    if require_csrf && app.profile.options.csrf_protection {
        let sent = headers
            .get("x-ofdown-csrf")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if csrf_target.is_empty() || !ct_eq(sent.as_bytes(), csrf_target.as_bytes()) {
            return Err((StatusCode::FORBIDDEN, "CSRF 令牌无效或缺失"));
        }
    }
    Ok(())
}

#[derive(Default)]
struct TasksQuery {
    query: String,
    q: String,
    group: i32,
    page: usize,
}

fn decode_query_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = &raw[i + 1..i + 3];
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_tasks_query(raw: Option<&str>) -> TasksQuery {
    let mut out = TasksQuery::default();
    let Some(qs) = raw else {
        return out;
    };
    for pair in qs.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode_query_component(k);
        let val = decode_query_component(v);
        match key.as_str() {
            "q" => out.q = val,
            "query" => out.query = val,
            "group" => {
                if let Ok(g) = val.parse::<i32>() {
                    out.group = g;
                }
            }
            "page" => {
                if let Ok(p) = val.parse::<usize>() {
                    out.page = p;
                }
            }
            _ => {}
        }
    }
    out
}

async fn list_tasks_handler(
    State(app): State<Arc<WebApp>>,
    Extension(peer): Extension<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if let Err((code, msg)) = authorize_request(&app, peer.ip(), &headers, false) {
        return err_resp(code, msg);
    }
    let q = parse_tasks_query(uri.query());
    let query = if q.q.is_empty() { q.query } else { q.q };
    match app
        .call_manager(WebCommand::Tasks {
            query,
            group: q.group,
            page: q.page,
        })
        .await
    {
        Ok(val) => json_resp(StatusCode::OK, &val),
        Err((code, msg)) => err_resp(code, &msg),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddReq {
    url: String,
    #[serde(default)]
    single: bool,
}

async fn add_task_handler(
    State(app): State<Arc<WebApp>>,
    Extension(peer): Extension<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err((code, msg)) = authorize_request(&app, peer.ip(), &headers, true) {
        return err_resp(code, msg);
    }
    let Ok(req) = serde_json::from_slice::<AddReq>(&body) else {
        return err_resp(StatusCode::BAD_REQUEST, "请求体格式无效");
    };
    let clean_url = match validate_web_add_url(&req.url) {
        Ok(u) => u,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, &e),
    };
    match app
        .call_manager(WebCommand::Add {
            url: clean_url,
            single: req.single,
        })
        .await
    {
        Ok(val) => json_resp(StatusCode::OK, &val),
        Err((code, msg)) => err_resp(code, &msg),
    }
}

async fn task_op_handler(
    State(app): State<Arc<WebApp>>,
    Extension(peer): Extension<SocketAddr>,
    headers: HeaderMap,
    AxumPath((id, op)): AxumPath<(String, String)>,
) -> Response {
    if let Err((code, msg)) = authorize_request(&app, peer.ip(), &headers, true) {
        return err_resp(code, msg);
    }
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return err_resp(StatusCode::BAD_REQUEST, "任务编号格式无效");
    }
    let cmd = match op.as_str() {
        "pause" => WebCommand::Pause(id),
        "resume" => WebCommand::Resume(id),
        "prioritize" => WebCommand::Prioritize(id),
        "remove" => WebCommand::Remove(id),
        _ => return err_resp(StatusCode::BAD_REQUEST, "不支持的 Web 任务操作"),
    };
    match app.call_manager(cmd).await {
        Ok(val) => json_resp(StatusCode::OK, &val),
        Err((code, msg)) => err_resp(code, &msg),
    }
}

/// 运行中的 Web 服务端生命周期句柄；丢弃或调用 `stop()` 时立即释放监听端口。
pub(crate) struct WebServerHandle {
    pub listen_addr: SocketAddr,
    store: Arc<Mutex<SecurityStore>>,
    pub session_timeout_minutes: u32,
    stop_tx: watch::Sender<bool>,
    join: Option<tokio::task::JoinHandle<()>>,
}

impl WebServerHandle {
    pub fn start(
        runtime: &tokio::runtime::Handle,
        profile: &WebProfile,
        manager_tx: mpsc::SyncSender<crate::manager::Event>,
        logger: Arc<Logger>,
    ) -> Result<Self> {
        let valid_opts = profile.options.normalized(profile.has_password())?;
        if !valid_opts.enabled {
            return Err("Web 管理未启用".into());
        }
        let bind_addr = valid_opts.bind_addr()?;
        let acceptor = if valid_opts.https {
            let cert = valid_opts
                .cert_path
                .as_deref()
                .ok_or("缺少 HTTPS 证书路径")?;
            let key = valid_opts
                .key_path
                .as_deref()
                .ok_or("缺少 HTTPS 私钥路径")?;
            Some(build_tls_acceptor(cert, key)?)
        } else {
            None
        };
        let custom_headers = valid_opts.header_pairs()?;
        let domains = parse_domains(&valid_opts.server_domains)?;
        let subnets = valid_opts.allowed_subnets();
        let store = Arc::new(Mutex::new(SecurityStore::new()));
        let app_state = Arc::new(WebApp {
            profile: WebProfile {
                options: valid_opts.clone(),
                password_salt: profile.password_salt.clone(),
                password_hash: profile.password_hash.clone(),
            },
            bind_ip: bind_addr.ip(),
            subnets,
            domains,
            custom_headers,
            store: store.clone(),
            manager_tx,
            logger: logger.clone(),
        });

        let std_listener = std::net::TcpListener::bind(bind_addr)
            .map_err(|e| format!("无法监听 Web 管理地址 {bind_addr}：{e}"))?;
        std_listener
            .set_nonblocking(true)
            .map_err(|e| format!("无法切换 Web 监听句柄为非阻塞模式：{e}"))?;
        let _guard = runtime.enter();
        let listener = TcpListener::from_std(std_listener)
            .map_err(|e| format!("无法托管 Web 监听句柄 {bind_addr}：{e}"))?;
        let actual_addr = listener.local_addr().unwrap_or(bind_addr);

        let router = Router::new()
            .route("/", get(index_handler))
            .route("/api/session", get(session_handler))
            .route("/api/login", post(login_handler))
            .route("/api/logout", post(logout_handler))
            .route("/api/tasks", get(list_tasks_handler))
            .route("/api/tasks/add", post(add_task_handler))
            .route("/api/tasks/{id}/{op}", post(task_op_handler))
            .layer(DefaultBodyLimit::max(16 * 1024))
            .layer(middleware::from_fn_with_state(
                app_state.clone(),
                security_middleware,
            ))
            .with_state(app_state);

        let (stop_tx, mut stop_rx) = watch::channel(false);
        let join = runtime.spawn(async move {
            let sem = Arc::new(Semaphore::new(MAX_WEB_CONNECTIONS));
            let mut builder = ServerBuilder::new(TokioExecutor::new());
            builder
                .http1()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(15));
            let builder = Arc::new(builder);
            loop {
                tokio::select! {
                    biased;
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, peer_addr)) = accepted else {
                            break;
                        };
                        let Ok(permit) = sem.clone().try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let svc = router.clone().layer(Extension(peer_addr));
                        let svc = TowerToHyperService::new(svc);
                        let acceptor = acceptor.clone();
                        let builder = builder.clone();
                        let mut conn_stop = stop_rx.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let run_conn = async move {
                                if let Some(tls) = acceptor {
                                    let Ok(Ok(tls_stream)) = tokio::time::timeout(
                                        Duration::from_secs(10),
                                        tls.accept(stream),
                                    ).await else {
                                        return;
                                    };
                                    let io = TokioIo::new(tls_stream);
                                    let conn = builder.serve_connection(io, svc);
                                    tokio::pin!(conn);
                                    tokio::select! {
                                        _ = conn.as_mut() => {}
                                        _ = conn_stop.changed() => {
                                            conn.as_mut().graceful_shutdown();
                                            let _ = tokio::time::timeout(Duration::from_millis(500), conn).await;
                                        }
                                    }
                                } else {
                                    let io = TokioIo::new(stream);
                                    let conn = builder.serve_connection(io, svc);
                                    tokio::pin!(conn);
                                    tokio::select! {
                                        _ = conn.as_mut() => {}
                                        _ = conn_stop.changed() => {
                                            conn.as_mut().graceful_shutdown();
                                            let _ = tokio::time::timeout(Duration::from_millis(500), conn).await;
                                        }
                                    }
                                }
                            };
                            run_conn.await;
                        });
                    }
                }
            }
        });

        logger.record(
            "WEB",
            None,
            &format!(
                "Web 管理已启动 scheme={} addr={}",
                if valid_opts.https { "https" } else { "http" },
                actual_addr
            ),
        );
        Ok(Self {
            listen_addr: actual_addr,
            store,
            session_timeout_minutes: valid_opts.session_timeout_minutes,
            stop_tx,
            join: Some(join),
        })
    }

    pub fn metrics(&self) -> (usize, usize) {
        let now = Instant::now();
        let timeout = Duration::from_secs(u64::from(self.session_timeout_minutes) * 60);
        let mut store = self.store.lock().unwrap();
        store.prune(timeout, now);
        let bans = store
            .failures
            .values()
            .filter(|f| f.banned_until.is_some_and(|u| u > now))
            .count();
        (store.sessions.len(), bans)
    }

    pub fn stop(&mut self, runtime: &tokio::runtime::Handle) {
        let _ = self.stop_tx.send(true);
        if let Some(join) = self.join.take() {
            runtime.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(2), join).await;
            });
        }
    }
}

impl Drop for WebServerHandle {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(join) = self.join.take() {
            join.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_password_before_enabling_and_protects_headers() {
        let mut profile = WebProfile::default();
        assert!(!profile.options.enabled);
        profile.options.enabled = true;
        assert!(profile.options.normalized(profile.has_password()).is_err());

        profile.set_password("StrongPass#2026").unwrap();
        assert!(profile.verify_credentials("admin", "StrongPass#2026"));
        assert!(!profile.verify_credentials("admin", "wrong"));
        assert!(!profile.verify_credentials("other", "StrongPass#2026"));
        assert!(profile.options.normalized(profile.has_password()).is_ok());

        let mut bad_hdr = profile.options.clone();
        bad_hdr.custom_headers_enabled = true;
        bad_hdr.custom_headers = vec!["X-Frame-Options: ALLOWALL".into()];
        assert!(bad_hdr.normalized(true).is_err());

        let mut bad_cidr = profile.options.clone();
        bad_cidr.bypass_subnet_auth = true;
        bad_cidr.auth_subnet_whitelist = vec!["not-a-cidr".into()];
        assert!(bad_cidr.normalized(true).is_err());
    }
}
