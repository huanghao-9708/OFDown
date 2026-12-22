//! 高级网络配置、代理凭据（加密保存）、BT 连接预算、IP 规则过滤与本机地址绑定。
use super::{Result, Url, io};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
};

const MAX_FILTER_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MANUAL_IPS: usize = 256;
const USERINFO_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// BT 对等连接代理类型。启用后会通过 SOCKS5 代理 TCP 与 HTTP Tracker，
/// 并强制禁用 UDP Tracker、DHT 与局域网发现以防止本机 IP 泄漏。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BtProxyMode {
    #[default]
    Off,
    Socks5,
    Socks5h,
}

/// 公开持久化的网络、代理结构、连接预算、绑定与 IP 过滤选项（不含明文密码）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkOptions {
    pub http_proxy_auth: bool,
    pub bt_proxy: BtProxyMode,
    pub bt_proxy_host: String,
    pub bt_proxy_port: u16,
    pub bt_proxy_auth: bool,
    pub bt_global_limit_enabled: bool,
    pub bt_global_limit: u16,
    pub bt_peer_limit_enabled: bool,
    pub bt_peer_limit: u16,
    pub ip_filter_enabled: bool,
    pub ip_filter_path: Option<PathBuf>,
    pub ip_filter_trackers: bool,
    pub blocked_ips: Vec<String>,
    pub bind_ip: String,
}

impl Default for NetworkOptions {
    fn default() -> Self {
        Self {
            http_proxy_auth: false,
            bt_proxy: BtProxyMode::Off,
            bt_proxy_host: "127.0.0.1".into(),
            bt_proxy_port: 1080,
            bt_proxy_auth: false,
            bt_global_limit_enabled: false,
            bt_global_limit: 500,
            bt_peer_limit_enabled: true,
            bt_peer_limit: 120,
            ip_filter_enabled: false,
            ip_filter_path: None,
            ip_filter_trackers: false,
            blocked_ips: Vec::new(),
            bind_ip: String::new(),
        }
    }
}

/// 经平台安全机制加密存储的代理认证凭据（不写入普通配置、任务记录、快照或日志）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyCredentials {
    pub http_username: String,
    pub http_password: String,
    pub bt_username: String,
    pub bt_password: String,
}

impl ProxyCredentials {
    pub fn validate(&self) -> Result<()> {
        for (val, label) in [
            (&self.http_username, "HTTP 代理用户名"),
            (&self.http_password, "HTTP 代理密码"),
            (&self.bt_username, "BT 代理用户名"),
            (&self.bt_password, "BT 代理密码"),
        ] {
            if val.len() > 256 || val.chars().any(|c| c.is_control()) {
                return Err(format!("{label}过长或包含非法控制字符"));
            }
        }
        Ok(())
    }
}

fn normalize_host(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 255
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || trimmed.contains(['/', '\\', '?', '#', '@', '"', '\''])
        || trimmed.contains("://")
    {
        return Err("代理主机请仅填写主机名或 IP 地址，勿包含协议或端口".into());
    }
    let clean = trimmed.trim_matches(['[', ']']);
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return Ok(match ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        });
    }
    if trimmed.contains(':') {
        return Err("代理主机请不要混填端口号，请在端口栏填写".into());
    }
    Ok(trimmed.to_ascii_lowercase())
}

impl NetworkOptions {
    /// 仅校验配置项本身的参数范围与语法格式，不依赖外部 HTTP 代理模式、凭据或过滤文件磁盘读取。
    pub fn validate(&self) -> Result<()> {
        if !(10..=1000).contains(&self.bt_global_limit) {
            return Err("BT 全局最大连接数应在 10 至 1000 之间".into());
        }
        if !(4..=200).contains(&self.bt_peer_limit) {
            return Err("单个 BT 任务最大连接数应在 4 至 200 之间".into());
        }
        if self.bt_proxy != BtProxyMode::Off {
            let _ = normalize_host(&self.bt_proxy_host)?;
            if self.bt_proxy_port == 0 {
                return Err("BT 代理端口应在 1 至 65535 之间".into());
            }
        }
        if !self.bind_ip.trim().is_empty() {
            let ip: IpAddr = self
                .bind_ip
                .trim()
                .parse()
                .map_err(|_| "绑定的本机 IP 地址格式无效，例如 192.168.1.10 或留空")?;
            if ip.is_unspecified() {
                return Err("绑定 IP 不能为全零未指定地址，留空即可跟随系统".into());
            }
        }
        if self.blocked_ips.len() > MAX_MANUAL_IPS {
            return Err("手动屏蔽 IP 规则最多支持 256 条".into());
        }
        for (i, line) in self.blocked_ips.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            if parse_ip_range(trimmed)?.is_none() {
                return Err(format!("手动屏蔽列表第 {} 行格式无效", i + 1));
            }
        }
        Ok(())
    }

    /// 完整校验网络、代理认证、连接上限、绑定 IP 及 IP 过滤规则。
    pub fn validate_with(
        &self,
        previous: &Self,
        credentials: &ProxyCredentials,
        http_proxy: &str,
    ) -> Result<()> {
        self.validate()?;
        credentials.validate()?;
        if self.http_proxy_auth {
            if matches!(http_proxy, "" | "direct") {
                return Err("仅在选择手动 HTTP 代理时才能启用代理认证".into());
            }
            if credentials.http_username.trim().is_empty() {
                return Err("已启用 HTTP 代理认证，请填写代理用户名".into());
            }
        }
        if self.bt_proxy != BtProxyMode::Off
            && self.bt_proxy_auth
            && credentials.bt_username.trim().is_empty()
        {
            return Err("已启用 BT 代理认证，请填写代理用户名".into());
        }
        if let Some(path) = &self.ip_filter_path
            && (Some(path) != previous.ip_filter_path.as_ref() || self.ip_filter_enabled)
        {
            let _ = read_filter_file(path)?;
        }
        Ok(())
    }

    /// 构造传给 reqwest 的 HTTP(S) 代理认证用户名和密码。
    pub fn http_auth<'a>(
        &self,
        http_proxy: &str,
        credentials: &'a ProxyCredentials,
    ) -> Option<(&'a str, &'a str)> {
        if self.http_proxy_auth && !matches!(http_proxy, "" | "direct") {
            Some((&credentials.http_username, &credentials.http_password))
        } else {
            None
        }
    }

    /// 构造传给 librqbit 的 SOCKS5/SOCKS5h 代理 URL（对用户名密码做安全编码）。
    pub fn bt_proxy_url(&self, credentials: &ProxyCredentials) -> Result<Option<String>> {
        let scheme = match self.bt_proxy {
            BtProxyMode::Off => return Ok(None),
            BtProxyMode::Socks5 => "socks5",
            BtProxyMode::Socks5h => "socks5h",
        };
        let host = normalize_host(&self.bt_proxy_host)?;
        let port = self.bt_proxy_port;
        if port == 0 {
            return Err("BT 代理端口无效".into());
        }
        if self.bt_proxy_auth {
            let user = utf8_percent_encode(credentials.bt_username.trim(), USERINFO_ENCODE);
            let pass = utf8_percent_encode(&credentials.bt_password, USERINFO_ENCODE);
            Ok(Some(format!("{scheme}://{user}:{pass}@{host}:{port}")))
        } else {
            Ok(Some(format!("{scheme}://{host}:{port}")))
        }
    }

    /// 解析已配置的本机绑定 IP。
    pub fn local_bind_ip(&self) -> Option<IpAddr> {
        let raw = self.bind_ip.trim();
        (!raw.is_empty()).then(|| raw.parse().ok()).flatten()
    }

    /// 按当前活跃 BT 任务数计算单个任务的连接上限预算。
    pub fn effective_bt_peer_limit(&self, active_bt_jobs: usize) -> usize {
        let per_job = if self.bt_peer_limit_enabled {
            usize::from(self.bt_peer_limit)
        } else {
            200
        };
        if self.bt_global_limit_enabled {
            let share = usize::from(self.bt_global_limit) / active_bt_jobs.max(1);
            per_job.min(share.max(4))
        } else {
            per_job
        }
    }
}

/// 已解析且可直接匹配的 IP 区间集合。
#[derive(Clone, Debug, Default)]
pub struct IpFilterSet {
    v4: Vec<(Ipv4Addr, Ipv4Addr)>,
    v6: Vec<(Ipv6Addr, Ipv6Addr)>,
}

impl IpFilterSet {
    pub fn len(&self) -> usize {
        self.v4.len() + self.v6.len()
    }

    pub fn is_empty(&self) -> bool {
        self.v4.is_empty() && self.v6.is_empty()
    }

    pub fn matches(&self, ip: IpAddr) -> bool {
        let canonical = ip.to_canonical();
        match canonical {
            IpAddr::V4(v4) => self.v4.iter().any(|(a, b)| v4 >= *a && v4 <= *b),
            IpAddr::V6(v6) => self.v6.iter().any(|(a, b)| v6 >= *a && v6 <= *b),
        }
    }

    /// 检查给定 URL 的主机字面量（或已解析 IP）是否命中过滤集。
    pub fn matches_host_literal(&self, raw_url: &str) -> bool {
        let Ok(url) = Url::parse(raw_url) else {
            return false;
        };
        let Some(host) = url.host_str() else {
            return false;
        };
        let clean = host.trim_matches(['[', ']']);
        clean.parse::<IpAddr>().is_ok_and(|ip| self.matches(ip))
    }

    fn push(&mut self, range: (IpAddr, IpAddr)) {
        match range {
            (IpAddr::V4(a), IpAddr::V4(b)) => self.v4.push((a, b)),
            (IpAddr::V6(a), IpAddr::V6(b)) => self.v6.push((a, b)),
            _ => {}
        }
    }
}

fn parse_cidr(raw: &str) -> Result<(IpAddr, IpAddr)> {
    let (ip_str, prefix_str) = raw.split_once('/').ok_or("CIDR 格式无效")?;
    let ip: IpAddr = ip_str
        .trim()
        .parse()
        .map_err(|_| "IP 过滤规则中的 CIDR 地址无效")?;
    let prefix: u32 = prefix_str
        .trim()
        .parse()
        .map_err(|_| "IP 过滤规则中的子网掩码位数无效")?;
    match ip {
        IpAddr::V4(v4) => {
            if prefix > 32 {
                return Err("IPv4 子网位数不能超过 32".into());
            }
            let mask = if prefix == 0 {
                0
            } else {
                !0u32 << (32 - prefix)
            };
            let bits = v4.to_bits();
            let start = Ipv4Addr::from_bits(bits & mask);
            let end = Ipv4Addr::from_bits((bits & mask) | !mask);
            Ok((IpAddr::V4(start), IpAddr::V4(end)))
        }
        IpAddr::V6(v6) => {
            if prefix > 128 {
                return Err("IPv6 子网位数不能超过 128".into());
            }
            let mask = if prefix == 0 {
                0
            } else {
                !0u128 << (128 - prefix)
            };
            let bits = v6.to_bits();
            let start = Ipv6Addr::from_bits(bits & mask);
            let end = Ipv6Addr::from_bits((bits & mask) | !mask);
            Ok((IpAddr::V6(start), IpAddr::V6(end)))
        }
    }
}

/// 解析单条 IP 规则，支持：单 IP、CIDR、`start-end` 以及 P2P `描述:start-end`。
pub fn parse_ip_range(line: &str) -> Result<Option<(IpAddr, IpAddr)>> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
        return Ok(None);
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(Some((ip, ip)));
    }
    if trimmed.contains('/') {
        return parse_cidr(trimmed).map(Some);
    }
    let body = if let Some((left, right)) = trimmed.rsplit_once('-') {
        let left_trim = left.trim();
        let right_trim = right.trim();
        if left_trim.parse::<IpAddr>().is_ok() {
            format!("{left_trim}-{right_trim}")
        } else {
            // 若左侧包含描述标签（如 label:1.2.3.4 或 a:b:2001:db8::1），找到冒号后可解析为 IP 的部分。
            let start_ip = left_trim
                .match_indices(':')
                .find_map(|(idx, _)| {
                    let candidate = left_trim[idx + 1..].trim();
                    candidate.parse::<IpAddr>().ok().map(|_| candidate)
                })
                .ok_or("IP 区间格式无效")?;
            format!("{start_ip}-{right_trim}")
        }
    } else {
        return Err("不支持的 IP 过滤规则格式，请使用 IP、CIDR 或 起止IP区间".into());
    };
    let (a, b) = body.split_once('-').ok_or("IP 区间缺少结束地址")?;
    let start: IpAddr = a.trim().parse().map_err(|_| "IP 区间起始地址无效")?;
    let end: IpAddr = b.trim().parse().map_err(|_| "IP 区间结束地址无效")?;
    match (start, end) {
        (IpAddr::V4(s), IpAddr::V4(e)) if s <= e => Ok(Some((IpAddr::V4(s), IpAddr::V4(e)))),
        (IpAddr::V6(s), IpAddr::V6(e)) if s <= e => Ok(Some((IpAddr::V6(s), IpAddr::V6(e)))),
        _ => Err("IP 区间起始地址必须小于等于结束地址且同属 IPv4 或 IPv6".into()),
    }
}

fn read_filter_file(path: &Path) -> Result<Vec<(IpAddr, IpAddr)>> {
    if !path.is_absolute() {
        return Err("IP 过滤文件路径必须是绝对路径".into());
    }
    let meta = fs::symlink_metadata(path).map_err(|_| "找不到指定的 IP 过滤文件")?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("IP 过滤文件不能是重解析点或符号链接".into());
        }
    }
    #[cfg(unix)]
    if meta.file_type().is_symlink() {
        return Err("IP 过滤文件不能是符号链接".into());
    }
    if !meta.is_file() || meta.len() > MAX_FILTER_BYTES {
        return Err("IP 过滤文件必须是大小不超过 16 MiB 的常规文件".into());
    }
    let text = fs::read_to_string(path).map_err(|_| "IP 过滤文件需要 UTF-8 纯文本格式")?;
    let mut rules = Vec::new();
    for (idx, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        if let Some(pair) =
            parse_ip_range(line).map_err(|e| format!("IP 过滤文件第 {} 行：{e}", idx + 1))?
        {
            rules.push(pair);
        }
    }
    Ok(rules)
}

/// 合并本地 IP 过滤文件与手动屏蔽规则，返回给 librqbit 使用的规范化 P2P 规则文件 URL 与匹配集合。
pub fn compile_blocklist(
    root: &Path,
    options: &NetworkOptions,
) -> Result<(Option<String>, IpFilterSet)> {
    let compiled_path = root.join("ip-filter.p2p");
    if !options.ip_filter_enabled {
        let _ = fs::remove_file(&compiled_path);
        return Ok((None, IpFilterSet::default()));
    }
    let mut set = IpFilterSet::default();
    if let Some(path) = &options.ip_filter_path {
        for pair in read_filter_file(path)? {
            set.push(pair);
        }
    }
    for (idx, line) in options.blocked_ips.iter().enumerate() {
        if let Some(pair) =
            parse_ip_range(line).map_err(|e| format!("手动屏蔽列表第 {} 行：{e}", idx + 1))?
        {
            set.push(pair);
        }
    }
    if set.is_empty() {
        let _ = fs::remove_file(&compiled_path);
        return Ok((None, set));
    }
    let mut buf = String::new();
    for (a, b) in &set.v4 {
        buf.push_str(&format!("block:{a}-{b}\n"));
    }
    for (a, b) in &set.v6 {
        buf.push_str(&format!("block:{a}-{b}\n"));
    }
    let write = || -> std::io::Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(root)?;
        tmp.write_all(buf.as_bytes())?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(&compiled_path)?;
        Ok(())
    };
    write().map_err(io)?;
    let url = Url::from_file_path(&compiled_path)
        .map_err(|_| "无法生成本地 IP 过滤规则地址")?
        .to_string();
    Ok((Some(url), set))
}

/// 探测本机可用的非回环默认出口 IP 供桌面参考提示。
pub fn local_interface_hints() -> Vec<String> {
    let mut found = Vec::new();
    for target in ["192.0.2.1:80", "[2001:db8::1]:80"] {
        if let Ok(sock) = std::net::UdpSocket::bind(if target.starts_with('[') {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        }) && sock.connect(target).is_ok()
            && let Ok(addr) = sock.local_addr()
        {
            let ip = addr.ip();
            if !ip.is_unspecified() && !ip.is_loopback() {
                found.push(ip.to_string());
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ip_cidr_ranges_and_compiles_blocklist() {
        let tmp = tempfile::tempdir().unwrap();
        let filter_file = tmp.path().join("list.p2p");
        fs::write(
            &filter_file,
            "# comment\n10.0.0.0/24\nbad-peer:198.51.100.5-198.51.100.10\n2001:db8::/120\n",
        )
        .unwrap();
        let opts = NetworkOptions {
            ip_filter_enabled: true,
            ip_filter_path: Some(filter_file),
            blocked_ips: vec!["203.0.113.7".into(), "192.0.2.1-192.0.2.9".into()],
            ..Default::default()
        };
        let (url, set) = compile_blocklist(tmp.path(), &opts).unwrap();
        assert!(url.unwrap().starts_with("file:///"));
        assert_eq!(set.len(), 5);
        assert!(set.matches("10.0.0.42".parse().unwrap()));
        assert!(set.matches("198.51.100.8".parse().unwrap()));
        assert!(set.matches("203.0.113.7".parse().unwrap()));
        assert!(set.matches("2001:db8::ff".parse().unwrap()));
        assert!(!set.matches("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn encodes_bt_proxy_credentials_and_computes_connection_budget() {
        let creds = ProxyCredentials {
            bt_username: "user@one".into(),
            bt_password: "p:ss/word".into(),
            ..Default::default()
        };
        let opts = NetworkOptions {
            bt_proxy: BtProxyMode::Socks5h,
            bt_proxy_host: "::1".into(),
            bt_proxy_port: 1080,
            bt_proxy_auth: true,
            bt_global_limit_enabled: true,
            bt_global_limit: 50,
            bt_peer_limit_enabled: true,
            bt_peer_limit: 40,
            ..Default::default()
        };
        let url = opts.bt_proxy_url(&creds).unwrap().unwrap();
        assert_eq!(url, "socks5h://user%40one:p%3Ass%2Fword@[::1]:1080");
        assert_eq!(opts.effective_bt_peer_limit(1), 40);
        assert_eq!(opts.effective_bt_peer_limit(2), 25);
        assert_eq!(opts.effective_bt_peer_limit(20), 4);
    }
}
