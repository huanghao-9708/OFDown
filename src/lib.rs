//! OFDown's portable download engine. No Slint types cross this boundary.
pub mod automation;
pub mod bridge;
pub mod config;
pub mod control;
mod destinations;
pub mod discovery;
mod engine;
#[cfg(windows)]
#[path = "platform/windows.rs"]
mod platform;
#[cfg(unix)]
#[path = "platform/unix.rs"]
mod platform;
#[cfg(windows)]
mod volume;
use platform::file_id;
mod intake;
mod limits;
pub mod logging;
pub mod manager;
pub mod network;
mod publication;
mod queue;
pub mod sample;
pub mod seeding;
mod source;
mod store;
pub mod web;
pub use source::{Protocol, parse_source, suggested_name};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub use automation::{
    AutomationControl, AutomationProfile, AutomationReply, AutomationReport, AutomationSnapshot,
    AutomationState, PlannedAutomationJob, PublicFeedStatus, PublicRssArticle, RssFeedConfig,
    RssOptions, RssRule, RuleAddMode, RulePreviewItem, TorrentContentLayout, WatchCandidate,
    WatchFolder, WatchOptions,
};
pub use destinations::{DesktopOptions, SaveOptions, WindowClose};
pub use intake::{Intake, category, extract_links};
pub use logging::{LogOptions, LogRetainUnit, Logger};
pub use manager::{Bulk, Command, Service, Snapshot};
pub use network::{
    BtProxyMode, IpFilterSet, NetworkOptions, ProxyCredentials, local_interface_hints,
};
#[cfg(unix)]
pub use platform::available;
pub use queue::{QueueOptions, RateMode, RateOptions};
pub use seeding::{SeedingControl, SeedingLimitAction, SeedingOptions};
pub use store::{History, HistoryFilter, PAGE_SIZE};
#[cfg(windows)]
pub use volume::available;
pub use web::{WebControl, WebOptions, WebProfile, WebStatus};
pub type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BtFile {
    pub index: usize,
    pub path: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BtPreview {
    pub info_hash: String,
    pub name: String,
    pub files: Vec<BtFile>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BtSelection {
    pub info_hash: String,
    pub files: Vec<usize>,
}

pub async fn preview_bt(root: &Path, raw: &str, public: bool) -> Result<BtPreview> {
    #[cfg(feature = "bt")]
    {
        engine::bt::preview(root, raw, public).await
    }
    #[cfg(not(feature = "bt"))]
    {
        let _ = (root, raw, public);
        Err("当前构建未包含 BT 引擎".into())
    }
}

pub fn data_folder() -> PathBuf {
    std::env::var_os("OFDOWN_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::data_local_dir().unwrap_or_default().join("OFDown"))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub global_kib: u32,
    pub concurrent: u8,
    pub range_limit: u8,
    pub retries: u8,
    pub single: bool,
    pub categorize: bool,
    pub notify: bool,
    pub reveal: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub queue: QueueOptions,
    #[serde(skip_serializing_if = "is_default")]
    pub rate_plan: RateOptions,
    #[serde(skip_serializing_if = "is_default")]
    pub desktop: DesktopOptions,
    #[serde(skip_serializing_if = "is_default")]
    pub logging: LogOptions,
    #[serde(skip_serializing_if = "is_default")]
    pub network: NetworkOptions,
    #[serde(skip_serializing_if = "is_default")]
    pub seeding: SeedingOptions,
}
fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    value == &T::default()
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            global_kib: 0,
            concurrent: 3,
            range_limit: 4,
            retries: 2,
            single: false,
            categorize: false,
            notify: true,
            reveal: false,
            queue: QueueOptions::default(),
            rate_plan: RateOptions::default(),
            desktop: DesktopOptions::default(),
            logging: LogOptions::default(),
            network: NetworkOptions::default(),
            seeding: SeedingOptions::default(),
        }
    }
}
impl Settings {
    pub fn active_download_limit(&self) -> (u32, bool) {
        use chrono::Timelike;
        let minute = if self.rate_plan.mode == RateMode::Schedule {
            let now = chrono::Local::now();
            (now.hour() * 60 + now.minute()) as u16
        } else {
            0
        };
        let alternate = self.rate_plan.uses_alternate(minute);
        let kib = if alternate {
            self.rate_plan.alternate_kib
        } else {
            self.global_kib
        };
        (kib, alternate)
    }

    pub fn active_upload_limit(&self) -> (u32, bool) {
        use chrono::Timelike;
        let minute = if self.rate_plan.mode == RateMode::Schedule {
            let now = chrono::Local::now();
            (now.hour() * 60 + now.minute()) as u16
        } else {
            0
        };
        let alternate = self.rate_plan.uses_alternate(minute);
        let kib = if alternate {
            self.seeding.alternate_upload_kib
        } else {
            self.seeding.global_upload_kib
        };
        (kib, alternate)
    }

    pub fn validate(self) -> Result<Self> {
        self.queue.validate()?;
        self.rate_plan.validate()?;
        self.logging.validate()?;
        self.network.validate()?;
        self.seeding.validate()?;
        if self.desktop.recent_folders > 20 {
            return Err("最近保存目录可保留 0–20 条".into());
        }
        if !(2..=32).contains(&self.range_limit) {
            return Err("HTTP 分段上限应为 2 至 32 路。只用一路可选择单流".into());
        }
        if self.global_kib > 1_048_576 || !(1..=10).contains(&self.concurrent) || self.retries > 5 {
            Err("限速范围 0–1048576 KiB/s，并行任务 1–10，重试次数 0–5".into())
        } else {
            Ok(self)
        }
    }
}
/// Parse a local civil time once. Reject ambiguous DST transitions.
pub fn parse_schedule(text: &str) -> Result<i64> {
    use chrono::TimeZone;
    let local = chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M:%S"))
        .map_err(|_| "请填写本地时间，格式为 YYYY-MM-DD HH:MM")?;
    let at = chrono::Local
        .from_local_datetime(&local)
        .single()
        .ok_or("该时间不存在或有歧义，请换一个时间")?
        .timestamp();
    if at <= chrono::Utc::now().timestamp() {
        return Err("请选择未来的开始时间".into());
    }
    Ok(at)
}

pub fn batch_urls(text: &str) -> Result<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    let mut urls = vec![];
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let url = source::normalized(line)
            .map_err(|_| format!("第 {} 行链接无效，请修改后再提交", idx + 1))?
            .to_string();
        if seen.insert(url.clone()) {
            urls.push(url);
        }
        if urls.len() > 100 {
            return Err("每批最多 100 条不同的链接".into());
        }
    }
    if urls.is_empty() {
        return Err("请输入下载链接，每行一条".into());
    }
    Ok(urls)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Scheduled,
    Queued,
    RetryWait,
    Connecting,
    Running,
    Pausing,
    Paused,
    Checking,
    Publishing,
    Seeding,
    Problem,
    Done,
}
impl Phase {
    pub fn group(self) -> i32 {
        match self {
            Self::Paused => 2,
            Self::Problem => 3,
            Self::Done => 4,
            _ => 1,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Scheduled => "定时等待",
            Self::Queued => "排队中",
            Self::RetryWait => "等待重试",
            Self::Connecting => "连接中",
            Self::Running => "下载中",
            Self::Pausing => "正在暂停",
            Self::Paused => "已暂停",
            Self::Checking => "校验中",
            Self::Publishing => "正在保存",
            Self::Seeding => "做种中",
            Self::Problem => "需处理",
            Self::Done => "已完成",
        }
    }
}

/// Observable symptoms only. These cannot tell why a particular peer is idle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BtActivity {
    #[default]
    Searching,
    Connecting,
    Waiting,
    Receiving,
    Seeding,
}
impl BtActivity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Searching => "寻找节点",
            Self::Connecting => "正在连接节点",
            Self::Waiting => "已连接，等待数据",
            Self::Receiving => "正在接收",
            Self::Seeding => "正在做种",
        }
    }
}

/// Runtime-only BT measurements. No peer addresses or transfer counters go to disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BtStats {
    /// Bytes received in this run, excluding pieces rechecked from the previous run.
    pub received_bytes: u64,
    pub connected_peers: u32,
    pub active_peers: u32,
    pub connecting_peers: u32,
    pub activity: BtActivity,
    /// Time since the most recent payload, or since the live phase began.
    pub idle_seconds: u32,
    pub private: bool,
    pub dht: bool,
    pub local_discovery: bool,
    pub original_trackers: u32,
    pub extra_trackers: u32,
    pub update_failed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub proxied: bool,
    /// Windowed receive rate sampled in two-second slots, newest on the right.
    pub recent_bps: [u32; 30],
    pub sample_count: u8,
    #[serde(default)]
    pub uploaded_bytes: u64,
    #[serde(default)]
    pub upload_bps: u64,
    #[serde(default)]
    pub listen_port: Option<u16>,
    #[serde(default)]
    pub upload_enabled: bool,
}

impl BtStats {
    pub fn last_payload(&self) -> String {
        match (self.received_bytes, self.idle_seconds) {
            (0, n) => format!("等待首笔数据 {n} 秒"),
            (_, 0) => "刚刚收到数据".into(),
            (_, n) => format!("上次接收在 {n} 秒前"),
        }
    }
    pub fn sources(&self) -> String {
        if self.private {
            return "私有种子 · 仅使用原始来源".into();
        }
        if self.proxied {
            return format!(
                "BT 代理已开启（已禁用 UDP/DHT/局域网）· 原有 {} · 补充 {}",
                self.original_trackers, self.extra_trackers
            );
        }
        let mut text = format!(
            "Tracker 原有 {} · 补充 {} · DHT {} · 局域网 {}",
            self.original_trackers,
            self.extra_trackers,
            if self.dht { "开" } else { "关" },
            if self.local_discovery { "开" } else { "关" }
        );
        if self.update_failed {
            text.push_str(" · 更新失败");
        }
        text
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    #[serde(skip)]
    order: i64,
    #[serde(default)]
    pub start_at: Option<i64>,
    pub id: String,
    pub name: String,
    pub folder: PathBuf,
    #[serde(default)]
    categorized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_folder: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finish_torrent_in: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub archive_notice: String,
    /// 仅用于读取旧版任务库中的明文来源页，写入时统一迁入 referrer_sealed 并清空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    referrer: String,
    /// 来源页地址（与原下载链接同等级本地加密保护，完成后清除）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    referrer_sealed: Vec<u8>,
    /// 用户是否明确授权发送完整来源页路径和查询参数（默认仅发送 Origin）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full_referrer: bool,
    /// 浏览器接管时报告的预期 MIME 类型（用于检测登录页 HTML 等异常响应）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expected_mime: String,
    /// 浏览器接管时报告的预期文件体积（用于提示显著体积差异）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_size: Option<u64>,
    pub host: String,
    #[serde(default)]
    pub protocol: Protocol,
    /// Permission applies only to the specific magnet submitted in the form.
    #[serde(default)]
    pub public_magnet: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bt_files: Option<Vec<usize>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bt_staging: Option<(u64, String)>,
    // A private flag learned from authenticated metadata survives retries.
    #[serde(default)]
    private_magnet: bool,
    #[serde(default)]
    pub directory: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub content_layout: TorrentContentLayout,
    #[serde(default)]
    pub automatic_name: bool,
    #[serde(default)]
    pub units_done: u32,
    #[serde(default)]
    pub units_total: u32,
    pub phase: Phase,
    pub bytes: u64,
    pub total: Option<u64>,
    pub expected: String,
    pub digest: String,
    pub message: String,
    #[serde(default)]
    pub completed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_upload: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub seed_ready: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub uploaded_bytes: u64,
    #[serde(default, skip_serializing_if = "is_default")]
    pub seeding_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_listen_port: Option<u16>,
    #[serde(skip)]
    pub upload_rate: f64,
    #[serde(skip)]
    pub upload_limit_kib: u32,
    #[serde(skip)]
    pub rate: f64,
    #[serde(skip)]
    pub(crate) bt_can_yield: bool,
    #[serde(skip)]
    pub(crate) upload_revoked: bool,
    #[serde(skip)]
    pub yielded: bool,
    #[serde(skip)]
    pub(crate) yield_count: u8,
    #[serde(skip)]
    pub bt: Option<BtStats>,
    #[serde(skip)]
    pub limit_kib: u32,
    #[serde(default)]
    pub attempts: u8,
    #[serde(skip)]
    pub remaining: u64,
    #[serde(skip)]
    retry_after: Option<u64>,
    #[serde(default)]
    pub single: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub range_limit: u8,
    #[serde(default)]
    pub peak: u8,
    #[serde(skip)]
    pub lanes: u8,
    #[serde(skip)]
    pub queue_position: usize,
    #[serde(default)]
    pub strategy: String,
    // The address is stored encrypted for the current user.
    #[serde(skip)]
    key_dir: PathBuf,
    source: Vec<u8>,
    resource: String,
    tag: Option<String>,
    ranges: bool,
    file_id: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    tree_digest: String,
    eof: bool,
}

pub fn address(raw: &str) -> Result<Url> {
    let s = raw.trim();
    let invalid = "请输入一条有效的 HTTP 或 HTTPS 直链";
    if s.len() > 16384
        || s.chars().any(|c| c.is_whitespace() || c.is_control())
        || !s.to_ascii_lowercase().starts_with("https://")
            && !s.to_ascii_lowercase().starts_with("http://")
    {
        return Err(invalid.into());
    }
    let mut url = Url::parse(s).map_err(|_| invalid)?;
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err(invalid.into());
    }
    url.set_fragment(None);
    Ok(url)
}

pub fn valid_browser_filename(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.encode_utf16().count() > 240 || !valid_name(trimmed) {
        return Err("文件名不可用，请去掉路径、保留名或特殊字符".into());
    }
    Ok(trimmed.to_owned())
}

fn valid_name(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").trim().to_uppercase();
    !s.is_empty()
        && s.encode_utf16().count() <= 255
        && !s.ends_with([' ', '.'])
        && !s.chars().any(|c| {
            c.is_control() || "<>:\"/\\|?*".contains(c) || ('\u{202a}'..='\u{202e}').contains(&c)
        })
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !(stem.len() >= 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem[3..].chars().count() == 1
            && stem.ends_with(|c: char| "0123456789¹²³".contains(c)))
}

fn candidate(dir: &Path, name: &str, used: impl Fn(&Path) -> bool) -> Result<String> {
    let path = Path::new(name);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path
        .extension()
        .map(|x| format!(".{}", x.to_string_lossy()))
        .unwrap_or_default();
    for n in 0..10000 {
        let file = if n == 0 {
            name.to_owned()
        } else {
            format!("{stem} ({n}){ext}")
        };
        let p = dir.join(&file);
        if !used(&p) && !p.try_exists().map_err(io)? {
            if !valid_name(&file) {
                return Err("文件名过长，请缩短后重试".into());
            }
            return Ok(file);
        }
    }
    Err("无法分配文件名，请检查保存目录".into())
}
impl Job {
    pub fn create(raw: &str, name: &str, dir: &Path, expected: &str) -> Result<Self> {
        Self::prepare(raw, name, dir, expected, false, &data_folder(), |_| false)
    }
    fn prepare(
        raw: &str,
        name: &str,
        dir: &Path,
        expected: &str,
        categorize: bool,
        key_dir: &Path,
        used: impl Fn(&Path) -> bool,
    ) -> Result<Self> {
        Self::prepare_with_layout(
            raw,
            name,
            dir,
            expected,
            categorize.then_some(""),
            key_dir,
            used,
        )
    }
    fn prepare_with_layout(
        raw: &str,
        name: &str,
        dir: &Path,
        expected: &str,
        group: Option<&str>,
        key_dir: &Path,
        used: impl Fn(&Path) -> bool,
    ) -> Result<Self> {
        Self::prepare_core(
            raw,
            name,
            dir,
            expected,
            None,
            group,
            TorrentContentLayout::Original,
            key_dir,
            used,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_with_automation(
        raw: &str,
        name: &str,
        dir: &Path,
        explicit_category: Option<&str>,
        fallback_group: Option<&str>,
        content_layout: TorrentContentLayout,
        key_dir: &Path,
        used: impl Fn(&Path) -> bool,
    ) -> Result<Self> {
        Self::prepare_core(
            raw,
            name,
            dir,
            "",
            explicit_category,
            fallback_group,
            content_layout,
            key_dir,
            used,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_core(
        raw: &str,
        name: &str,
        dir: &Path,
        expected: &str,
        explicit_category: Option<&str>,
        group: Option<&str>,
        content_layout: TorrentContentLayout,
        key_dir: &Path,
        used: impl Fn(&Path) -> bool,
    ) -> Result<Self> {
        let (protocol, url) = parse_source(raw)?;
        #[cfg(not(feature = "bt"))]
        if protocol.p2p() {
            return Err("当前构建未包含 BT 引擎".into());
        }
        let automatic_name = name.trim().is_empty() || name == suggested_name(raw);
        let name = if name.trim().is_empty() {
            suggested_name(raw)
        } else {
            name.trim().into()
        };
        if !valid_name(&name) || name.encode_utf16().count() > 240 {
            return Err("文件名不可用，请去掉路径、保留名或特殊字符".into());
        }
        let expected = expected.trim().to_ascii_lowercase();
        if !expected.is_empty()
            && (expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("SHA-256 必须是 64 位十六进制字符".into());
        }
        if !dir.is_absolute() || !dir.is_dir() {
            return Err("请选择已存在的绝对目录".into());
        }
        #[cfg(windows)]
        volume::check(dir)?;
        let explicit = explicit_category.filter(|c| !c.is_empty());
        let (folder, categorized, base_folder) = if let Some(cat) = explicit {
            (intake::fixed_category_folder(dir, cat)?, false, None)
        } else if let Some(group) = group {
            (
                intake::category_folder(dir, &name, group)?,
                true,
                Some(dir.to_owned()),
            )
        } else {
            (dir.to_path_buf(), false, None)
        };
        Ok(Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            order: 0,
            start_at: None,
            host: url.host_str().unwrap_or(protocol.label()).into(),
            protocol,
            public_magnet: false,
            bt_files: None,
            bt_staging: None,
            private_magnet: false,
            directory: false,
            content_layout,
            automatic_name,
            units_done: 0,
            units_total: 0,
            name: candidate(&folder, &name, used)?,
            folder,
            categorized,
            base_folder,
            finish_torrent_in: None,
            archive_notice: String::new(),
            referrer: String::new(),
            referrer_sealed: Vec::new(),
            full_referrer: false,
            expected_mime: String::new(),
            expected_size: None,
            phase: Phase::Queued,
            bytes: 0,
            total: None,
            expected,
            message: String::new(),
            completed_at: None,
            allow_upload: false,
            seed_ready: false,
            uploaded_bytes: 0,
            seeding_seconds: 0,
            last_listen_port: None,
            upload_rate: 0.,
            upload_limit_kib: 0,
            rate: 0.,
            bt_can_yield: false,
            upload_revoked: false,
            yielded: false,
            yield_count: 0,
            bt: None,
            limit_kib: 0,
            attempts: 0,
            retry_after: None,
            remaining: 0,
            single: false,
            range_limit: 0,
            peak: 0,
            lanes: 0,
            queue_position: 0,
            strategy: String::new(),
            key_dir: key_dir.into(),
            source: store::crypt(key_dir, url.as_str().as_bytes(), true)?,
            tag: None,
            resource: String::new(),
            ranges: false,
            digest: String::new(),
            file_id: None,
            tree_digest: String::new(),
            eof: false,
        })
    }
    fn schedule(&mut self, at: Option<i64>) {
        if at.is_some() {
            self.phase = Phase::Scheduled;
            self.start_at = at;
        }
    }
    pub fn target(&self) -> PathBuf {
        self.folder.join(&self.name)
    }
    pub fn part(&self) -> PathBuf {
        self.folder.join(format!(".ofdown-{}.part", self.id))
    }
    pub fn resumable(&self) -> bool {
        match self.protocol {
            Protocol::Http => self.tag.is_some() && self.ranges && self.total.is_some(),
            Protocol::Hls | Protocol::Magnet | Protocol::Torrent => true,
            Protocol::Ftp => true,
        }
    }
    pub fn is_seeding_task(&self) -> bool {
        self.protocol.p2p() && self.completed_at.is_some() && self.seed_ready
    }
    pub fn can_change_magnet_sources(&self) -> bool {
        self.protocol == Protocol::Magnet
            && !self.private_magnet
            && !self.needs_restart()
            && matches!(self.phase, Phase::Paused | Phase::Problem)
    }
    pub fn needs_restart(&self) -> bool {
        if self.completed_at.is_some() {
            return false;
        }
        if self.eof {
            self.phase == Phase::Problem
                && !self.expected.is_empty()
                && self.digest != self.expected
        } else {
            self.bytes > 0
                && !self.resumable()
                && !(self.total == Some(self.bytes)
                    && !self.expected.is_empty()
                    && self.digest == self.expected)
        }
    }
    pub fn restart_folder(&self, categorize: bool) -> &Path {
        if categorize && self.categorized {
            self.base_folder
                .as_deref()
                .or_else(|| self.folder.parent())
                .unwrap_or(&self.folder)
        } else {
            &self.folder
        }
    }
    /// Prefill a new form only after an explicit user action. Finished tasks have no source.
    pub fn restart_source(&self) -> Result<String> {
        if self.source.is_empty() {
            return Err("原始链接已清除".into());
        }
        let raw = self.url()?;
        match self.protocol {
            Protocol::Hls
                if !raw
                    .to_lowercase()
                    .split('?')
                    .next()
                    .unwrap_or_default()
                    .ends_with(".m3u8") =>
            {
                Ok(format!("hls+{raw}"))
            }
            Protocol::Torrent => Url::parse(&raw)
                .ok()
                .and_then(|u| u.to_file_path().ok())
                .map(|p| p.to_string_lossy().into_owned())
                .ok_or_else(|| "无法读取种子文件路径".into()),
            _ => Ok(raw),
        }
    }
    /// 设置经过格式校验并本地加密保存的来源页 Referer。
    pub fn set_referrer(&mut self, raw: &str, allow_full: bool) -> Result<()> {
        let trimmed = raw.trim();
        self.referrer.clear();
        if trimmed.is_empty() {
            self.referrer_sealed.clear();
            self.full_referrer = false;
            return Ok(());
        }
        let clean = address(trimmed)?;
        self.referrer_sealed = store::crypt(&self.key_dir, clean.as_str().as_bytes(), true)?;
        self.full_referrer = allow_full;
        Ok(())
    }
    /// 解密当前任务的来源页 Referer（仅在内存中使用，严禁写入日志）。
    pub fn referrer_url(&self) -> Option<String> {
        if !self.referrer_sealed.is_empty() {
            return store::crypt(&self.key_dir, &self.referrer_sealed, false)
                .ok()
                .and_then(|plain| String::from_utf8(plain).ok());
        }
        if !self.referrer.is_empty() {
            return Some(self.referrer.clone());
        }
        None
    }
    /// 将旧版明文 referrer 迁移为加密存储或随完成状态清除；返回是否发生了变更。
    pub(crate) fn migrate_legacy_referrer(&mut self) -> bool {
        if self.referrer.is_empty() {
            return false;
        }
        let raw = std::mem::take(&mut self.referrer);
        if self.phase == Phase::Done || self.completed_at.is_some() {
            self.referrer_sealed.clear();
            self.full_referrer = false;
            return true;
        }
        if self.referrer_sealed.is_empty()
            && let Ok(clean) = address(&raw)
            && let Ok(sealed) = store::crypt(&self.key_dir, clean.as_str().as_bytes(), true)
        {
            self.referrer_sealed = sealed;
        }
        true
    }
    /// 判断任务当前是否允许暂停（供管理器与 Web 界面统一复用）。
    pub fn can_pause(&self) -> bool {
        matches!(
            self.phase,
            Phase::Running
                | Phase::Seeding
                | Phase::Queued
                | Phase::Connecting
                | Phase::RetryWait
                | Phase::Scheduled
        ) && !self.needs_restart()
    }
    /// 当任务处于活跃阶段但不可安全暂停时，返回面向用户的说明原因。
    pub fn pause_disabled_reason(&self) -> Option<&'static str> {
        if matches!(
            self.phase,
            Phase::Running
                | Phase::Seeding
                | Phase::Queued
                | Phase::Connecting
                | Phase::RetryWait
                | Phase::Scheduled
        ) && self.needs_restart()
        {
            if self.protocol == Protocol::Http && self.tag.is_none() {
                Some("缺少强 ETag，中断需重下")
            } else {
                Some("当前源不支持安全续传")
            }
        } else {
            None
        }
    }
    /// 判断任务当前是否允许继续/重试（供管理器与 Web 界面统一复用）。
    pub fn can_resume(&self) -> bool {
        matches!(self.phase, Phase::Paused | Phase::Problem) && !self.needs_restart()
    }
    fn url(&self) -> Result<String> {
        String::from_utf8(store::crypt(&self.key_dir, &self.source, false)?)
            .map_err(|_| "无法读取原链接，请新建下载".into())
    }
    fn complete(&mut self) {
        self.phase = Phase::Done;
        self.completed_at = Some(chrono::Utc::now().timestamp());
        self.rate = 0.;
        self.bt = None;
        self.message.clear();
        self.source.clear();
        self.referrer.clear();
        self.referrer_sealed.clear();
        self.full_referrer = false;
        self.expected_mime.clear();
        self.expected_size = None;
        self.bt_files = None;
        self.bt_staging = None;
        self.tag = None;
        self.resource.clear();
        self.tree_digest.clear();
        self.file_id = None;
    }
}

fn hex(hash: Sha256) -> String {
    format!("{:x}", hash.finalize())
}
fn io(e: std::io::Error) -> String {
    if e.raw_os_error() == Some(112) {
        "保存盘空间不足，请释放空间后重试".into()
    } else {
        format!("文件操作失败 · {e}")
    }
}
