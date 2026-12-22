//! 统一可读配置文件（`<数据目录>/config.json`）：
//! 显式持久化全部非敏感配置项的真实值（含默认保存路径、默认日志路径、外观主题与各模块默认值），
//! 密码、代理凭据及含私有令牌的订阅/Tracker 地址仍仅保存在加密任务库中，绝不明文落盘。
use crate::{
    AutomationProfile, BtProxyMode, DesktopOptions, LogOptions, LogRetainUnit, NetworkOptions,
    ProxyCredentials, QueueOptions, RateMode, RateOptions, Result, SaveOptions, SeedingOptions,
    Settings, WebOptions, WebProfile, WindowClose,
    discovery::{Dht, Discovery},
    io,
};
use chrono::{NaiveTime, Timelike};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const CONFIG_VERSION: u32 = 1;
pub const CONFIG_FILE_NAME: &str = "config.json";

/// 返回指定数据目录下的统一 JSON 配置文件绝对路径。
pub fn config_path(root: &Path) -> PathBuf {
    root.join(CONFIG_FILE_NAME)
}

/// 解析显式默认下载保存目录：优先系统「下载」目录，其次用户主目录，最终兜底数据目录。
pub fn default_download_folder(root: &Path) -> PathBuf {
    dirs::download_dir()
        .filter(|p| p.is_absolute() && p.is_dir())
        .or_else(|| dirs::home_dir().filter(|p| p.is_absolute() && p.is_dir()))
        .unwrap_or_else(|| root.to_path_buf())
}

/// 解析显式默认诊断日志保存目录（`<数据目录>/logs`）。
pub fn default_log_folder(root: &Path) -> PathBuf {
    root.join("logs")
}

/// 比较两个目录路径是否指向同一位置（在 Windows 上忽略盘符与路径大小写差异）。
pub fn paths_equal(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let mut text = abs.to_string_lossy().replace('/', "\\");
        while text.len() > 3 && text.ends_with('\\') {
            text.pop();
        }
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    };
    norm(a) == norm(b)
}

/// 将用户填写的日志目录规范化为内部存储形式：留空或等于默认 `<数据目录>/logs` 时归一化为 `None`。
pub fn normalize_log_folder(root: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(trimmed);
    if paths_equal(&candidate, &default_log_folder(root)) {
        None
    } else {
        Some(candidate)
    }
}

/// 从 `config.json` 读取外观主题（是否为深色），若尚未生成则兼容读取旧版 `theme` 文件。
pub fn read_dark_theme(root: &Path) -> bool {
    if let Ok(Some(cfg)) = AppConfig::load(root) {
        return cfg.appearance.theme.eq_ignore_ascii_case("dark");
    }
    fs::read_to_string(root.join("theme"))
        .map(|s| s.trim().eq_ignore_ascii_case("dark"))
        .unwrap_or(false)
}

/// 将外观主题写入 `config.json`（同时保留旧版 `theme` 文本以兼容历史工具）。
pub fn write_dark_theme(root: &Path, dark: bool) -> Result<()> {
    let label = if dark { "dark" } else { "light" };
    let _ = fs::write(root.join("theme"), label);
    if let Ok(Some(mut cfg)) = AppConfig::load(root) {
        cfg.appearance.theme = label.into();
        cfg.save_atomic(root)?;
    }
    Ok(())
}

fn format_minute(minute: u16) -> String {
    format!("{:02}:{:02}", (minute / 60) % 24, minute % 60)
}

fn parse_minute(raw: &str, label: &str) -> Result<u16> {
    let time = NaiveTime::parse_from_str(raw.trim(), "%H:%M")
        .map_err(|_| format!("{label}格式无效，请使用 HH:MM（例如 23:00）"))?;
    Ok((time.hour() * 60 + time.minute()) as u16)
}

fn path_to_string(path: &Option<PathBuf>) -> String {
    path.as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn string_to_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub theme: String,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            theme: "light".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub single: bool,
    pub categorize: bool,
    pub notify: bool,
    pub reveal: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        let s = Settings::default();
        Self {
            single: s.single,
            categorize: s.categorize,
            notify: s.notify,
            reveal: s.reveal,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RatePlanConfig {
    pub mode: RateMode,
    pub alternate_kib: u32,
    pub from: String,
    pub until: String,
}

impl Default for RatePlanConfig {
    fn default() -> Self {
        let r = RateOptions::default();
        Self {
            mode: r.mode,
            alternate_kib: r.alternate_kib,
            from: format_minute(r.from_minute),
            until: format_minute(r.until_minute),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadConfig {
    pub global_kib: u32,
    pub concurrent: u8,
    pub range_limit: u8,
    pub retries: u8,
    pub queue: QueueOptions,
    pub rate_plan: RatePlanConfig,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        let s = Settings::default();
        Self {
            global_kib: s.global_kib,
            concurrent: s.concurrent,
            range_limit: s.range_limit,
            retries: s.retries,
            queue: s.queue,
            rate_plan: RatePlanConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PathsConfig {
    pub default_folder: String,
    pub category_group: String,
    pub torrent_on_add: String,
    pub torrent_on_finish: String,
    pub recent_folders: u8,
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            default_folder: String::new(),
            category_group: String::new(),
            torrent_on_add: String::new(),
            torrent_on_finish: String::new(),
            recent_folders: DesktopOptions::default().recent_folders,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    pub active_double_pause: bool,
    pub done_double_reveal: bool,
    pub start_minimized: bool,
    pub close: WindowClose,
    pub tray_always: bool,
    pub tray_hint: bool,
    pub prevent_sleep: bool,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        let d = DesktopOptions::default();
        Self {
            active_double_pause: d.active_double_pause,
            done_double_reveal: d.done_double_reveal,
            start_minimized: d.start_minimized,
            close: d.close,
            tray_always: d.tray_always,
            tray_hint: d.tray_hint,
            prevent_sleep: d.prevent_sleep,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub proxy_mode: String,
    pub proxy: String,
    pub http_proxy_auth: bool,
    pub bt_proxy: BtProxyMode,
    pub bt_proxy_host: String,
    pub bt_proxy_port: u16,
    pub bt_proxy_auth: bool,
    pub bind_ip: String,
    pub bt_global_limit_enabled: bool,
    pub bt_global_limit: u16,
    pub bt_peer_limit_enabled: bool,
    pub bt_peer_limit: u16,
    pub ip_filter_enabled: bool,
    pub ip_filter_path: String,
    pub ip_filter_trackers: bool,
    pub blocked_ips: Vec<String>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        let n = NetworkOptions::default();
        Self {
            proxy_mode: "system".into(),
            proxy: String::new(),
            http_proxy_auth: n.http_proxy_auth,
            bt_proxy: n.bt_proxy,
            bt_proxy_host: n.bt_proxy_host,
            bt_proxy_port: n.bt_proxy_port,
            bt_proxy_auth: n.bt_proxy_auth,
            bind_ip: n.bind_ip,
            bt_global_limit_enabled: n.bt_global_limit_enabled,
            bt_global_limit: n.bt_global_limit,
            bt_peer_limit_enabled: n.bt_peer_limit_enabled,
            bt_peer_limit: n.bt_peer_limit,
            ip_filter_enabled: n.ip_filter_enabled,
            ip_filter_path: String::new(),
            ip_filter_trackers: n.ip_filter_trackers,
            blocked_ips: n.blocked_ips,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscoveryConfig {
    pub dht: Dht,
    pub local_peers: bool,
    pub subscribe: bool,
    pub feed: String,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        let d = Discovery::default();
        Self {
            dht: d.dht,
            local_peers: d.local,
            subscribe: d.subscribe,
            feed: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    pub enabled: bool,
    pub folder: String,
    pub rotate_on_size: bool,
    pub max_kib: u32,
    pub prune_old: bool,
    pub retain_value: u16,
    pub retain_unit: LogRetainUnit,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        let l = LogOptions::default();
        Self {
            enabled: l.enabled,
            folder: String::new(),
            rotate_on_size: l.rotate_on_size,
            max_kib: l.max_kib,
            prune_old: l.prune_old,
            retain_value: l.retain_value,
            retain_unit: l.retain_unit,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    pub enabled: bool,
    pub bind_ip: String,
    pub port: u16,
    pub username: String,
    pub https: bool,
    pub cert_path: String,
    pub key_path: String,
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

impl Default for WebConfig {
    fn default() -> Self {
        let w = WebOptions::default();
        Self {
            enabled: w.enabled,
            bind_ip: w.bind_ip,
            port: w.port,
            username: w.username,
            https: w.https,
            cert_path: String::new(),
            key_path: String::new(),
            bypass_localhost: w.bypass_localhost,
            bypass_subnet_auth: w.bypass_subnet_auth,
            auth_subnet_whitelist: w.auth_subnet_whitelist,
            ban_max_failures: w.ban_max_failures,
            ban_minutes: w.ban_minutes,
            session_timeout_minutes: w.session_timeout_minutes,
            clickjacking_protection: w.clickjacking_protection,
            csrf_protection: w.csrf_protection,
            secure_cookie: w.secure_cookie,
            host_validation: w.host_validation,
            server_domains: w.server_domains,
            custom_headers_enabled: w.custom_headers_enabled,
            custom_headers: w.custom_headers,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationConfig {
    pub rss_enabled: bool,
    pub rss_refresh_minutes: u32,
    pub rss_max_articles_per_feed: usize,
    pub rss_auto_download_enabled: bool,
    pub rss_smart_repack_proper: bool,
    pub watch_enabled: bool,
}

impl Default for AutomationConfig {
    fn default() -> Self {
        let a = AutomationProfile::default();
        Self {
            rss_enabled: a.rss.enabled,
            rss_refresh_minutes: a.rss.refresh_minutes,
            rss_max_articles_per_feed: a.rss.max_articles_per_feed,
            rss_auto_download_enabled: a.rss.auto_download_enabled,
            rss_smart_repack_proper: a.rss.smart_repack_proper,
            watch_enabled: a.watch.enabled,
        }
    }
}

/// 全量显式配置文件结构：所有字段都会输出到 `config.json`，方便直观查看与手动调整。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    pub appearance: AppearanceConfig,
    pub general: GeneralConfig,
    pub download: DownloadConfig,
    pub paths: PathsConfig,
    pub desktop: DesktopConfig,
    pub network: NetworkConfig,
    pub discovery: DiscoveryConfig,
    pub seeding: SeedingOptions,
    pub logging: LoggingConfig,
    pub web: WebConfig,
    pub automation: AutomationConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            appearance: AppearanceConfig::default(),
            general: GeneralConfig::default(),
            download: DownloadConfig::default(),
            paths: PathsConfig::default(),
            desktop: DesktopConfig::default(),
            network: NetworkConfig::default(),
            discovery: DiscoveryConfig::default(),
            seeding: SeedingOptions::default(),
            logging: LoggingConfig::default(),
            web: WebConfig::default(),
            automation: AutomationConfig::default(),
        }
    }
}

/// 从 `config.json` 应用后产出的全部模块状态集合。
pub struct ResolvedState {
    pub settings: Settings,
    pub destinations: SaveOptions,
    pub proxy: String,
    pub discovery: Discovery,
    pub automation: AutomationProfile,
    pub web_profile: WebProfile,
}

impl AppConfig {
    /// 从当前内存/任务库状态构造包含全部显式默认值的 `AppConfig`。
    #[allow(clippy::too_many_arguments)]
    pub fn from_state(
        root: &Path,
        settings: &Settings,
        destinations: &SaveOptions,
        proxy: &str,
        discovery: &Discovery,
        automation: &AutomationProfile,
        web_options: &WebOptions,
        theme_dark: bool,
    ) -> Self {
        let trimmed_proxy = proxy.trim();
        let (proxy_mode, manual_proxy) = match trimmed_proxy {
            "" => ("system".to_owned(), String::new()),
            "direct" => ("direct".to_owned(), String::new()),
            other => ("manual".to_owned(), other.to_owned()),
        };
        let default_folder = destinations
            .default_folder
            .clone()
            .unwrap_or_else(|| default_download_folder(root));
        let log_folder = settings
            .logging
            .folder
            .clone()
            .unwrap_or_else(|| default_log_folder(root));

        Self {
            version: CONFIG_VERSION,
            appearance: AppearanceConfig {
                theme: if theme_dark {
                    "dark".into()
                } else {
                    "light".into()
                },
            },
            general: GeneralConfig {
                single: settings.single,
                categorize: settings.categorize,
                notify: settings.notify,
                reveal: settings.reveal,
            },
            download: DownloadConfig {
                global_kib: settings.global_kib,
                concurrent: settings.concurrent,
                range_limit: settings.range_limit,
                retries: settings.retries,
                queue: settings.queue,
                rate_plan: RatePlanConfig {
                    mode: settings.rate_plan.mode,
                    alternate_kib: settings.rate_plan.alternate_kib,
                    from: format_minute(settings.rate_plan.from_minute),
                    until: format_minute(settings.rate_plan.until_minute),
                },
            },
            paths: PathsConfig {
                default_folder: default_folder.to_string_lossy().into_owned(),
                category_group: destinations.category_group.clone(),
                torrent_on_add: path_to_string(&destinations.torrent_on_add),
                torrent_on_finish: path_to_string(&destinations.torrent_on_finish),
                recent_folders: settings.desktop.recent_folders,
            },
            desktop: DesktopConfig {
                active_double_pause: settings.desktop.active_double_pause,
                done_double_reveal: settings.desktop.done_double_reveal,
                start_minimized: settings.desktop.start_minimized,
                close: settings.desktop.close,
                tray_always: settings.desktop.tray_always,
                tray_hint: settings.desktop.tray_hint,
                prevent_sleep: settings.desktop.prevent_sleep,
            },
            network: NetworkConfig {
                proxy_mode,
                proxy: manual_proxy,
                http_proxy_auth: settings.network.http_proxy_auth,
                bt_proxy: settings.network.bt_proxy,
                bt_proxy_host: settings.network.bt_proxy_host.clone(),
                bt_proxy_port: settings.network.bt_proxy_port,
                bt_proxy_auth: settings.network.bt_proxy_auth,
                bind_ip: settings.network.bind_ip.clone(),
                bt_global_limit_enabled: settings.network.bt_global_limit_enabled,
                bt_global_limit: settings.network.bt_global_limit,
                bt_peer_limit_enabled: settings.network.bt_peer_limit_enabled,
                bt_peer_limit: settings.network.bt_peer_limit,
                ip_filter_enabled: settings.network.ip_filter_enabled,
                ip_filter_path: path_to_string(&settings.network.ip_filter_path),
                ip_filter_trackers: settings.network.ip_filter_trackers,
                blocked_ips: settings.network.blocked_ips.clone(),
            },
            discovery: DiscoveryConfig {
                dht: discovery.dht,
                local_peers: discovery.local,
                subscribe: discovery.subscribe,
                // 仅将不含查询令牌的公开订阅地址写入 config.json，含 ? 参数的私有列表保持仅加密存库。
                feed: if discovery.feed.contains('?') {
                    String::new()
                } else {
                    discovery.feed.clone()
                },
            },
            seeding: settings.seeding.clone(),
            logging: LoggingConfig {
                enabled: settings.logging.enabled,
                folder: log_folder.to_string_lossy().into_owned(),
                rotate_on_size: settings.logging.rotate_on_size,
                max_kib: settings.logging.max_kib,
                prune_old: settings.logging.prune_old,
                retain_value: settings.logging.retain_value,
                retain_unit: settings.logging.retain_unit,
            },
            web: WebConfig {
                enabled: web_options.enabled,
                bind_ip: web_options.bind_ip.clone(),
                port: web_options.port,
                username: web_options.username.clone(),
                https: web_options.https,
                cert_path: path_to_string(&web_options.cert_path),
                key_path: path_to_string(&web_options.key_path),
                bypass_localhost: web_options.bypass_localhost,
                bypass_subnet_auth: web_options.bypass_subnet_auth,
                auth_subnet_whitelist: web_options.auth_subnet_whitelist.clone(),
                ban_max_failures: web_options.ban_max_failures,
                ban_minutes: web_options.ban_minutes,
                session_timeout_minutes: web_options.session_timeout_minutes,
                clickjacking_protection: web_options.clickjacking_protection,
                csrf_protection: web_options.csrf_protection,
                secure_cookie: web_options.secure_cookie,
                host_validation: web_options.host_validation,
                server_domains: web_options.server_domains.clone(),
                custom_headers_enabled: web_options.custom_headers_enabled,
                custom_headers: web_options.custom_headers.clone(),
            },
            automation: AutomationConfig {
                rss_enabled: automation.rss.enabled,
                rss_refresh_minutes: automation.rss.refresh_minutes,
                rss_max_articles_per_feed: automation.rss.max_articles_per_feed,
                rss_auto_download_enabled: automation.rss.auto_download_enabled,
                rss_smart_repack_proper: automation.rss.smart_repack_proper,
                watch_enabled: automation.watch.enabled,
            },
        }
    }

    /// 读取 `<数据目录>/config.json`；文件不存在时返回 `Ok(None)`。
    pub fn load(root: &Path) -> Result<Option<Self>> {
        let path = config_path(root);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path).map_err(io)?;
        let cfg = serde_json::from_str::<Self>(&raw)
            .map_err(|e| format!("配置文件 config.json 解析失败：{e}"))?;
        Ok(Some(cfg))
    }

    /// 原子格式化写入 `<数据目录>/config.json`，保证任意中断都不会写出半截文件。
    pub fn save_atomic(&self, root: &Path) -> Result<()> {
        fs::create_dir_all(root).map_err(io)?;
        let write = || -> std::io::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(root)?;
            serde_json::to_writer_pretty(file.as_file_mut(), self)?;
            file.write_all(b"\n")?;
            file.flush()?;
            file.as_file().sync_all()?;
            file.persist(config_path(root)).map_err(|e| e.error)?;
            Ok(())
        };
        write().map_err(|e| format!("无法保存配置文件 config.json：{e}"))
    }

    /// 将 `config.json` 校验并合并进当前状态，保留所有加密凭据与私密列表不变。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_to_state(
        &self,
        root: &Path,
        prev_settings: &Settings,
        prev_destinations: &SaveOptions,
        prev_discovery: &Discovery,
        prev_automation: &AutomationProfile,
        prev_web: &WebProfile,
        credentials: &ProxyCredentials,
    ) -> Result<ResolvedState> {
        let proxy = match self.network.proxy_mode.trim().to_ascii_lowercase().as_str() {
            "" | "system" => String::new(),
            "direct" => "direct".into(),
            "manual" => {
                let raw = self.network.proxy.trim();
                if raw.is_empty() || raw.eq_ignore_ascii_case("direct") {
                    return Err(
                        "config.json 中 proxy_mode 为 manual 时必须填写有效的 proxy 地址".into(),
                    );
                }
                raw.to_owned()
            }
            other => {
                return Err(format!(
                    "config.json 中 proxy_mode 无效（{other}），仅支持 system / direct / manual"
                ));
            }
        };

        let from_minute = parse_minute(&self.download.rate_plan.from, "备用限速开始时间")?;
        let until_minute = parse_minute(&self.download.rate_plan.until, "备用限速结束时间")?;

        let settings = Settings {
            global_kib: self.download.global_kib,
            concurrent: self.download.concurrent,
            range_limit: self.download.range_limit,
            retries: self.download.retries,
            single: self.general.single,
            categorize: self.general.categorize,
            notify: self.general.notify,
            reveal: self.general.reveal,
            queue: self.download.queue,
            rate_plan: RateOptions {
                mode: self.download.rate_plan.mode,
                alternate_kib: self.download.rate_plan.alternate_kib,
                from_minute,
                until_minute,
            },
            desktop: DesktopOptions {
                active_double_pause: self.desktop.active_double_pause,
                done_double_reveal: self.desktop.done_double_reveal,
                start_minimized: self.desktop.start_minimized,
                close: self.desktop.close,
                tray_always: self.desktop.tray_always,
                tray_hint: self.desktop.tray_hint,
                prevent_sleep: self.desktop.prevent_sleep,
                recent_folders: self.paths.recent_folders,
            },
            logging: LogOptions {
                enabled: self.logging.enabled,
                folder: normalize_log_folder(root, &self.logging.folder),
                rotate_on_size: self.logging.rotate_on_size,
                max_kib: self.logging.max_kib,
                prune_old: self.logging.prune_old,
                retain_value: self.logging.retain_value,
                retain_unit: self.logging.retain_unit,
            },
            network: NetworkOptions {
                http_proxy_auth: self.network.http_proxy_auth,
                bt_proxy: self.network.bt_proxy,
                bt_proxy_host: self.network.bt_proxy_host.trim().to_owned(),
                bt_proxy_port: self.network.bt_proxy_port,
                bt_proxy_auth: self.network.bt_proxy_auth,
                bt_global_limit_enabled: self.network.bt_global_limit_enabled,
                bt_global_limit: self.network.bt_global_limit,
                bt_peer_limit_enabled: self.network.bt_peer_limit_enabled,
                bt_peer_limit: self.network.bt_peer_limit,
                ip_filter_enabled: self.network.ip_filter_enabled,
                ip_filter_path: string_to_path(&self.network.ip_filter_path),
                ip_filter_trackers: self.network.ip_filter_trackers,
                blocked_ips: self.network.blocked_ips.clone(),
                bind_ip: self.network.bind_ip.trim().to_owned(),
            },
            seeding: self.seeding.clone(),
        }
        .validate()?;

        settings.logging.validate_changes(&prev_settings.logging)?;
        settings
            .network
            .validate_with(&prev_settings.network, credentials, &proxy)?;
        let _ = crate::engine::client_with(
            &proxy,
            settings.network.http_auth(&proxy, credentials),
            settings.network.local_bind_ip(),
        )?;

        let default_folder = string_to_path(&self.paths.default_folder)
            .or_else(|| Some(default_download_folder(root)));
        let destinations = SaveOptions {
            default_folder,
            category_group: self.paths.category_group.trim().to_owned(),
            torrent_on_add: string_to_path(&self.paths.torrent_on_add),
            torrent_on_finish: string_to_path(&self.paths.torrent_on_finish),
        };
        destinations.validate_changes(prev_destinations)?;

        let mut discovery = prev_discovery.clone();
        discovery.dht = self.discovery.dht;
        discovery.local = self.discovery.local_peers;
        discovery.subscribe = self.discovery.subscribe;
        let feed = self.discovery.feed.trim();
        if !feed.is_empty() {
            discovery.feed = feed.to_owned();
        } else if !prev_discovery.feed.contains('?') {
            discovery.feed.clear();
        }
        let discovery = discovery.validated()?;

        let mut automation = prev_automation.clone();
        automation.rss.enabled = self.automation.rss_enabled;
        automation.rss.refresh_minutes = self.automation.rss_refresh_minutes;
        automation.rss.max_articles_per_feed = self.automation.rss_max_articles_per_feed;
        automation.rss.auto_download_enabled = self.automation.rss_auto_download_enabled;
        automation.rss.smart_repack_proper = self.automation.rss_smart_repack_proper;
        automation.watch.enabled = self.automation.watch_enabled;
        let automation = automation.normalized(prev_automation)?;

        let mut web_profile = prev_web.clone();
        web_profile.options = WebOptions {
            enabled: self.web.enabled,
            bind_ip: self.web.bind_ip.trim().to_owned(),
            port: self.web.port,
            https: self.web.https,
            cert_path: string_to_path(&self.web.cert_path),
            key_path: string_to_path(&self.web.key_path),
            username: self.web.username.trim().to_owned(),
            bypass_localhost: self.web.bypass_localhost,
            bypass_subnet_auth: self.web.bypass_subnet_auth,
            auth_subnet_whitelist: self.web.auth_subnet_whitelist.clone(),
            ban_max_failures: self.web.ban_max_failures,
            ban_minutes: self.web.ban_minutes,
            session_timeout_minutes: self.web.session_timeout_minutes,
            clickjacking_protection: self.web.clickjacking_protection,
            csrf_protection: self.web.csrf_protection,
            secure_cookie: self.web.secure_cookie,
            host_validation: self.web.host_validation,
            server_domains: self.web.server_domains.trim().to_owned(),
            custom_headers_enabled: self.web.custom_headers_enabled,
            custom_headers: self.web.custom_headers.clone(),
        }
        .normalized(web_profile.has_password())?;

        Ok(ResolvedState {
            settings,
            destinations,
            proxy,
            discovery,
            automation,
            web_profile,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_json_explicitly_serializes_all_defaults_without_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cfg = AppConfig::from_state(
            root,
            &Settings::default(),
            &SaveOptions::default(),
            "",
            &Discovery::default(),
            &AutomationProfile::default(),
            &WebOptions::default(),
            false,
        );
        cfg.save_atomic(root).unwrap();
        let text = fs::read_to_string(config_path(root)).unwrap();
        let val: serde_json::Value = serde_json::from_str(&text).unwrap();

        // 确认所有核心分组均显式输出且不省略默认值
        for section in [
            "version",
            "appearance",
            "general",
            "download",
            "paths",
            "desktop",
            "network",
            "discovery",
            "seeding",
            "logging",
            "web",
            "automation",
        ] {
            assert!(val.get(section).is_some(), "缺少分组: {section}");
        }
        assert!(!val["paths"]["default_folder"].as_str().unwrap().is_empty());
        assert_eq!(
            val["logging"]["folder"].as_str().unwrap(),
            default_log_folder(root).to_string_lossy()
        );
        assert_eq!(
            val["network"]["bt_proxy_host"].as_str().unwrap(),
            "127.0.0.1"
        );
        assert_eq!(val["network"]["bt_proxy_port"].as_u64().unwrap(), 1080);
        assert_eq!(val["desktop"]["close"].as_str().unwrap(), "AlwaysTray");
        assert_eq!(
            val["download"]["rate_plan"]["from"].as_str().unwrap(),
            "23:00"
        );
        assert_eq!(
            val["download"]["rate_plan"]["until"].as_str().unwrap(),
            "07:00"
        );
        assert!(!text.contains("password"));
    }

    #[test]
    fn config_json_round_trip_and_manual_edit_apply_correctly() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        let custom_dl = dir.path().join("downloads");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&custom_dl).unwrap();

        let mut cfg = AppConfig::from_state(
            &root,
            &Settings::default(),
            &SaveOptions::default(),
            "",
            &Discovery::default(),
            &AutomationProfile::default(),
            &WebOptions::default(),
            true,
        );
        cfg.paths.default_folder = custom_dl.to_string_lossy().into_owned();
        cfg.download.global_kib = 2048;
        cfg.download.concurrent = 5;
        cfg.download.rate_plan.mode = RateMode::Schedule;
        cfg.download.rate_plan.from = "22:30".into();
        cfg.download.rate_plan.until = "06:15".into();
        cfg.desktop.close = WindowClose::Exit;
        cfg.network.proxy_mode = "direct".into();
        cfg.save_atomic(&root).unwrap();

        let loaded = AppConfig::load(&root).unwrap().unwrap();
        assert!(read_dark_theme(&root));
        let resolved = loaded
            .apply_to_state(
                &root,
                &Settings::default(),
                &SaveOptions::default(),
                &Discovery::default(),
                &AutomationProfile::default(),
                &WebProfile::default(),
                &ProxyCredentials::default(),
            )
            .unwrap();
        assert_eq!(resolved.settings.global_kib, 2048);
        assert_eq!(resolved.settings.concurrent, 5);
        assert_eq!(resolved.settings.rate_plan.from_minute, 22 * 60 + 30);
        assert_eq!(resolved.settings.rate_plan.until_minute, 6 * 60 + 15);
        assert_eq!(resolved.settings.desktop.close, WindowClose::Exit);
        assert_eq!(resolved.proxy, "direct");
        assert_eq!(resolved.destinations.default_folder, Some(custom_dl));
        // 默认日志目录自动归一化为内部 None，以兼容自动创建 logs 目录与默认相等性校验
        assert_eq!(resolved.settings.logging.folder, None);
    }
}
