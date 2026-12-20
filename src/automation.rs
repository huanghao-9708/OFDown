//! 第七阶段自动化核心：RSS/Atom 安全抓取与解析、规则引擎、智能剧集过滤、
//! 规则导入导出与监控文件夹去重扫描。
use super::{Protocol, Result, destinations::SaveOptions, intake, logging, source, valid_name};
use chrono::DateTime;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(any(feature = "bt", test))]
use std::fs;
#[cfg(feature = "bt")]
use std::io::Read;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub const MAX_RSS_FEEDS: usize = 64;
pub const MAX_RSS_RULES: usize = 128;
pub const MAX_WATCH_FOLDERS: usize = 32;
pub const MAX_RSS_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_RULES_IMPORT_BYTES: usize = 1024 * 1024;
pub const MAX_PATTERN_BYTES: usize = 512;
const MAX_REGEX_BYTES: usize = 256 * 1024;
const MAX_URL_BYTES: usize = 2048;
#[cfg(feature = "bt")]
const MAX_WATCH_SCAN_FILES: usize = 512;
#[cfg(feature = "bt")]
const MAX_TORRENT_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_SEEN_ENTRIES: usize = 4096;
pub const MAX_RULE_EPISODES: usize = 2048;
pub const MAX_WATCH_SEEN: usize = 4096;
pub const MAX_CACHED_ARTICLES: usize = 1000;

/// 有效分类列表，与 `intake::category` 输出一一对应。
pub const VALID_CATEGORIES: &[&str] =
    &["", "压缩包", "视频", "音频", "图片", "文档", "软件", "其他"];

/// 种子发布时的目录结构策略（对应 `XD-07.29`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TorrentContentLayout {
    /// 保持种子原本结构（单文件存为文件，多文件建目录）。
    #[default]
    Original,
    /// 始终放入以任务名称命名的子目录内发布。
    Subfolder,
    /// 尽量不建额外外层子目录；若包含多个独立文件仍保持安全隔离目录。
    NoSubfolder,
}

/// 单条规则命中后的加入队列方式（对应 `XD-07.28`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuleAddMode {
    /// 遵循默认设置（自动入队开始下载）。
    #[default]
    DefaultFollow,
    /// 命中后立即入队开始下载。
    StartImmediately,
    /// 仅添加到任务列表并保持暂停，等待人工确认继续。
    AlwaysPaused,
}

/// 单个 RSS / Atom 订阅源配置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RssFeedConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub auto_download: bool,
}

impl Default for RssFeedConfig {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            name: String::new(),
            url: String::new(),
            enabled: true,
            auto_download: true,
        }
    }
}

impl RssFeedConfig {
    pub fn normalized(mut self) -> Result<Self> {
        if self.id.trim().is_empty() {
            self.id = uuid::Uuid::new_v4().simple().to_string();
        }
        let clean_url = validate_feed_url(&self.url)?;
        self.url = clean_url;
        self.name = sanitize_label(&self.name, 120);
        if self.name.is_empty()
            && let Ok(parsed) = reqwest::Url::parse(&self.url)
            && let Some(host) = parsed.host_str()
        {
            self.name = host.to_owned();
        }
        Ok(self)
    }
}

/// RSS 阅读器与智能剧集自动下载全局配置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RssOptions {
    pub enabled: bool,
    pub refresh_minutes: u32,
    pub max_articles_per_feed: usize,
    pub auto_download_enabled: bool,
    pub smart_repack_proper: bool,
    pub smart_filter_hint: String,
    pub feeds: Vec<RssFeedConfig>,
}

impl Default for RssOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            refresh_minutes: 30,
            max_articles_per_feed: 100,
            auto_download_enabled: false,
            smart_repack_proper: true,
            smart_filter_hint: "识别 SxxExx / 1x01 / E01 等季集编号与 REPACK/PROPER 修正版".into(),
            feeds: Vec::new(),
        }
    }
}

impl RssOptions {
    pub fn normalized(mut self) -> Result<Self> {
        if !(5..=1440).contains(&self.refresh_minutes) {
            return Err("RSS 更新间隔应在 5 至 1440 分钟之间".into());
        }
        if !(10..=500).contains(&self.max_articles_per_feed) {
            return Err("每个订阅源文章上限应在 10 至 500 之间".into());
        }
        if self.feeds.len() > MAX_RSS_FEEDS {
            return Err(format!("RSS 订阅源最多支持 {MAX_RSS_FEEDS} 个"));
        }
        self.smart_filter_hint = sanitize_label(&self.smart_filter_hint, 256);
        let mut seen_urls = HashSet::new();
        let mut out = Vec::with_capacity(self.feeds.len());
        for feed in self.feeds {
            let norm = feed.normalized()?;
            if !seen_urls.insert(norm.url.clone()) {
                return Err("RSS 订阅源列表存在重复地址".into());
            }
            out.push(norm);
        }
        self.feeds = out;
        Ok(self)
    }
}

/// 单条 RSS 自动下载匹配规则。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RssRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub use_regex: bool,
    pub must_contain: String,
    pub must_not: String,
    pub episode_filter: String,
    pub smart_filter: bool,
    pub category: String,
    pub save_to_other: bool,
    pub save_folder: Option<PathBuf>,
    pub ignore_days: u16,
    pub add_mode: RuleAddMode,
    pub content_layout: TorrentContentLayout,
    pub feed_urls: Vec<String>,
    /// 导入自脱敏导出文件时保留的无凭据订阅绑定标识（不包含 query 或令牌）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feed_bindings: Vec<String>,
    /// 当导入规则曾绑定订阅源但尚未重新关联本地订阅时为真，禁止静默扩大到全部订阅源。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_feed_rebind: bool,
}

impl Default for RssRule {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            name: "新规则".into(),
            enabled: true,
            use_regex: false,
            must_contain: String::new(),
            must_not: String::new(),
            episode_filter: String::new(),
            smart_filter: false,
            category: String::new(),
            save_to_other: false,
            save_folder: None,
            ignore_days: 0,
            add_mode: RuleAddMode::DefaultFollow,
            content_layout: TorrentContentLayout::Original,
            feed_urls: Vec::new(),
            feed_bindings: Vec::new(),
            needs_feed_rebind: false,
        }
    }
}

impl RssRule {
    /// 校验规则字段与目录合法性；当 `check_folder` 为真时验证自定保存目录必须存在且非符号链接。
    pub fn normalized(&self, check_folder: bool) -> Result<Self> {
        let mut out = self.clone();
        if out.id.trim().is_empty() {
            out.id = uuid::Uuid::new_v4().simple().to_string();
        }
        out.name = sanitize_label(&out.name, 120);
        if out.name.is_empty() {
            return Err("下载规则名称不能为空".into());
        }
        out.must_contain = out.must_contain.trim().to_owned();
        out.must_not = out.must_not.trim().to_owned();
        out.episode_filter = out.episode_filter.trim().to_owned();
        for (pat, label) in [
            (&out.must_contain, "必须包含"),
            (&out.must_not, "必须不含"),
            (&out.episode_filter, "剧集过滤器"),
        ] {
            if pat.len() > MAX_PATTERN_BYTES || pat.chars().any(|c| c.is_control()) {
                return Err(format!("规则「{}」的{label}过长或包含非法字符", out.name));
            }
        }
        if out.use_regex {
            if !out.must_contain.is_empty() {
                compile_regex(&out.must_contain)
                    .map_err(|_| format!("规则「{}」的包含正则语法无效或复杂度过高", out.name))?;
            }
            if !out.must_not.is_empty() {
                compile_regex(&out.must_not)
                    .map_err(|_| format!("规则「{}」的排除正则语法无效或复杂度过高", out.name))?;
            }
        }
        if !out.episode_filter.is_empty() {
            parse_episode_filter(&out.episode_filter)
                .map_err(|e| format!("规则「{}」{e}", out.name))?;
        }
        if !VALID_CATEGORIES.contains(&out.category.as_str()) {
            return Err(format!("规则「{}」指定了不支持的分类", out.name));
        }
        if out.ignore_days > 365 {
            return Err("忽略重复匹配天数应在 0 至 365 天之间".into());
        }
        if out.save_to_other {
            let folder = out
                .save_folder
                .as_ref()
                .ok_or_else(|| format!("规则「{}」已开启保存到其他目录，请填写路径", out.name))?;
            if check_folder {
                validate_plain_dir(folder, "规则保存目录")?;
            } else if !folder.is_absolute() {
                return Err(format!("规则「{}」的保存目录必须是绝对路径", out.name));
            }
        } else if let Some(folder) = &out.save_folder
            && !folder.as_os_str().is_empty()
            && !folder.is_absolute()
        {
            return Err(format!("规则「{}」的保存目录必须是绝对路径", out.name));
        }
        let mut clean_feeds = Vec::new();
        let mut seen = HashSet::new();
        for raw in &out.feed_urls {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let u = validate_feed_url(trimmed)?;
            if seen.insert(u.clone()) {
                clean_feeds.push(u);
            }
        }
        out.feed_urls = clean_feeds;
        if !out.feed_urls.is_empty() {
            out.needs_feed_rebind = false;
            out.feed_bindings.clear();
        }
        Ok(out)
    }
}

/// 单个本地 `.torrent` 监控文件夹配置（对应 `XD-03.22..03.25`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchFolder {
    pub id: String,
    pub folder: PathBuf,
    pub save_folder: Option<PathBuf>,
    pub enabled: bool,
    pub auto_start: bool,
}

impl Default for WatchFolder {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            folder: PathBuf::new(),
            save_folder: None,
            enabled: true,
            auto_start: false,
        }
    }
}

impl WatchFolder {
    pub fn normalized(&self, check_dirs: bool) -> Result<Self> {
        let mut out = self.clone();
        if out.id.trim().is_empty() {
            out.id = uuid::Uuid::new_v4().simple().to_string();
        }
        if check_dirs {
            validate_plain_dir(&out.folder, "监控文件夹")?;
        } else if !out.folder.is_absolute() {
            return Err("监控文件夹必须是绝对路径".into());
        }
        if let Some(save) = &out.save_folder {
            if save.as_os_str().is_empty() {
                out.save_folder = None;
            } else if check_dirs {
                validate_plain_dir(save, "覆盖保存位置")?;
            } else if !save.is_absolute() {
                return Err("覆盖保存位置必须是绝对路径".into());
            }
        }
        Ok(out)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchOptions {
    pub enabled: bool,
    pub folders: Vec<WatchFolder>,
}

impl WatchOptions {
    pub fn normalized(&self, previous: &Self) -> Result<Self> {
        if self.folders.len() > MAX_WATCH_FOLDERS {
            return Err(format!("监控文件夹最多支持 {MAX_WATCH_FOLDERS} 条"));
        }
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(self.folders.len());
        for entry in &self.folders {
            let check = self.enabled
                || !previous
                    .folders
                    .iter()
                    .any(|old| old.folder == entry.folder && old.save_folder == entry.save_folder);
            let norm = entry.normalized(check)?;
            let key = norm.folder.to_string_lossy().to_lowercase();
            if !seen.insert(key) {
                return Err("监控文件夹列表包含重复目录".into());
            }
            out.push(norm);
        }
        Ok(Self {
            enabled: self.enabled,
            folders: out,
        })
    }
}

/// 整体持久化在 `settings id=6`（加密存储）的自动化配置。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationProfile {
    pub rss: RssOptions,
    pub rules: Vec<RssRule>,
    pub watch: WatchOptions,
}

impl AutomationProfile {
    pub fn normalized(&self, previous: &Self) -> Result<Self> {
        let rss = self.rss.clone().normalized()?;
        if self.rules.len() > MAX_RSS_RULES {
            return Err(format!("下载规则最多支持 {MAX_RSS_RULES} 条"));
        }
        let mut rules = Vec::with_capacity(self.rules.len());
        for rule in &self.rules {
            let changed = !previous
                .rules
                .iter()
                .any(|old| old.id == rule.id && old.save_folder == rule.save_folder);
            rules.push(rule.normalized(changed || rule.enabled)?);
        }
        let watch = self.watch.normalized(&previous.watch)?;
        Ok(Self { rss, rules, watch })
    }
}

/// 解析后的一条 RSS / Atom 文章记录（内部用于匹配与提交，导出时使用脱敏投影）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RssArticle {
    pub entry_key: String,
    pub feed_id: String,
    pub feed_name: String,
    pub title: String,
    pub download_url: String,
    pub source_label: String,
    pub protocol_label: String,
    pub published_at: Option<i64>,
    pub guid: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedRuntime {
    pub last_fetched_at: Option<i64>,
    pub last_error: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchedEpisode {
    pub season: u32,
    pub episode: u32,
    pub is_repack: bool,
}

/// 自动化状态缓存与去重历史（加密持久化在 `settings id=7`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationState {
    pub feed_states: HashMap<String, FeedRuntime>,
    pub articles: Vec<RssArticle>,
    pub seen_entries: Vec<String>,
    pub rule_last_match: HashMap<String, i64>,
    pub rule_episodes: HashMap<String, Vec<MatchedEpisode>>,
    pub watch_seen: Vec<String>,
    /// 各监控文件夹上一批有界扫描推进到的 `.torrent` 文件名游标。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub watch_cursors: HashMap<String, String>,
}

impl AutomationState {
    pub fn record_seen_entry(&mut self, key: &str) {
        if !self.seen_entries.iter().any(|k| k == key) {
            self.seen_entries.push(key.to_owned());
            if self.seen_entries.len() > MAX_SEEN_ENTRIES {
                let extra = self.seen_entries.len() - MAX_SEEN_ENTRIES;
                self.seen_entries.drain(0..extra);
            }
        }
    }

    pub fn record_watch_seen(&mut self, fingerprint: &str) {
        if !self.watch_seen.iter().any(|k| k == fingerprint) {
            self.watch_seen.push(fingerprint.to_owned());
            if self.watch_seen.len() > MAX_WATCH_SEEN {
                let extra = self.watch_seen.len() - MAX_WATCH_SEEN;
                self.watch_seen.drain(0..extra);
            }
        }
    }

    pub fn is_entry_seen(&self, key: &str) -> bool {
        self.seen_entries.iter().any(|k| k == key)
    }

    pub fn is_watch_seen(&self, fingerprint: &str) -> bool {
        self.watch_seen.iter().any(|k| k == fingerprint)
    }

    pub fn merge_feed_articles(
        &mut self,
        feed_id: &str,
        max_total: usize,
        fresh: Vec<RssArticle>,
        fetched_at: i64,
    ) {
        let cap = max_total.clamp(10, MAX_CACHED_ARTICLES);
        self.articles.retain(|a| a.feed_id != feed_id);
        let mut combined = fresh;
        combined.append(&mut self.articles);
        if combined.len() > cap {
            // 按订阅源公平配额保留预览，避免单个大订阅源将其他源挤为 0 条。
            let mut order: Vec<String> = Vec::new();
            let mut groups: HashMap<String, Vec<RssArticle>> = HashMap::new();
            for art in combined {
                if !groups.contains_key(&art.feed_id) {
                    order.push(art.feed_id.clone());
                }
                groups.entry(art.feed_id.clone()).or_default().push(art);
            }
            let quota = (cap / order.len().max(1)).max(1);
            let mut kept: Vec<RssArticle> = Vec::with_capacity(cap);
            let mut overflow: Vec<RssArticle> = Vec::new();
            for fid in &order {
                if let Some(mut list) = groups.remove(fid) {
                    if list.len() > quota {
                        overflow.extend(list.drain(quota..));
                    }
                    kept.extend(list);
                }
            }
            if kept.len() < cap {
                let remain = cap - kept.len();
                kept.extend(overflow.into_iter().take(remain));
            } else if kept.len() > cap {
                kept.truncate(cap);
            }
            combined = kept;
        }
        self.articles = combined;
        self.feed_states.insert(
            feed_id.to_owned(),
            FeedRuntime {
                last_fetched_at: Some(fetched_at),
                last_error: String::new(),
            },
        );
    }

    pub fn mark_feed_error(&mut self, feed_id: &str, err: String, attempted_at: i64) {
        self.feed_states.insert(
            feed_id.to_owned(),
            FeedRuntime {
                last_fetched_at: Some(attempted_at),
                last_error: sanitize_label(&err, 240),
            },
        );
    }

    pub fn prune_missing_feeds(&mut self, active_ids: &HashSet<&str>) {
        self.articles
            .retain(|a| active_ids.contains(a.feed_id.as_str()));
        self.feed_states
            .retain(|id, _| active_ids.contains(id.as_str()));
    }

    pub fn public_articles(&self) -> Vec<PublicRssArticle> {
        self.articles
            .iter()
            .map(|a| PublicRssArticle {
                entry_key: a.entry_key.clone(),
                feed_id: a.feed_id.clone(),
                feed_name: a.feed_name.clone(),
                title: a.title.clone(),
                source_label: a.source_label.clone(),
                protocol_label: a.protocol_label.clone(),
                published_at: a.published_at,
                downloaded: self.is_entry_seen(&a.entry_key),
            })
            .collect()
    }

    pub fn build_report(
        &self,
        profile: &AutomationProfile,
        watch_candidates: Vec<WatchCandidate>,
    ) -> AutomationReport {
        let feeds = profile
            .rss
            .feeds
            .iter()
            .map(|f| {
                let rt = self.feed_states.get(&f.id);
                PublicFeedStatus {
                    id: f.id.clone(),
                    name: f.name.clone(),
                    host: logging::sanitize_source(&f.url),
                    enabled: f.enabled,
                    auto_download: f.auto_download,
                    last_fetched_at: rt.and_then(|r| r.last_fetched_at),
                    last_error: rt.map_or_else(String::new, |r| r.last_error.clone()),
                }
            })
            .collect();
        AutomationReport {
            rss_enabled: profile.rss.enabled,
            refresh_minutes: profile.rss.refresh_minutes,
            max_articles_per_feed: profile.rss.max_articles_per_feed,
            auto_download_enabled: profile.rss.auto_download_enabled,
            smart_repack_proper: profile.rss.smart_repack_proper,
            feeds,
            rules_count: profile.rules.len(),
            articles: self.public_articles(),
            watch_enabled: profile.watch.enabled,
            watch_folders: profile.watch.folders.len(),
            watch_candidates,
        }
    }
}

/// 脱敏后的订阅源运行状态（不含 query/token 等敏感字段，适合 CLI 与快照投影）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PublicFeedStatus {
    pub id: String,
    pub name: String,
    pub host: String,
    pub enabled: bool,
    pub auto_download: bool,
    pub last_fetched_at: Option<i64>,
    pub last_error: String,
}

/// 自动化子系统总览投影（供 `ofdown-cli rss/watch --json` 安全输出）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AutomationReport {
    pub rss_enabled: bool,
    pub refresh_minutes: u32,
    pub max_articles_per_feed: usize,
    pub auto_download_enabled: bool,
    pub smart_repack_proper: bool,
    pub feeds: Vec<PublicFeedStatus>,
    pub rules_count: usize,
    pub articles: Vec<PublicRssArticle>,
    pub watch_enabled: bool,
    pub watch_folders: usize,
    pub watch_candidates: Vec<WatchCandidate>,
}

/// 供桌面窗口与管理线程 `Arc` 共享的自动化状态快照。
#[derive(Clone, Debug, Default)]
pub struct AutomationSnapshot {
    pub profile: AutomationProfile,
    pub state: AutomationState,
    pub watch_candidates: Vec<WatchCandidate>,
    pub fetching: bool,
    pub last_notice: String,
}

/// CLI / 桌面端通过本地加密通道发往服务端的自动化控制指令。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AutomationControl {
    Status,
    RefreshRss { run_rules: bool },
    ExportRules,
    ImportRules { raw_json: String },
    ScanWatch { import: bool },
}

/// 自动化控制指令响应。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AutomationReply {
    Report(AutomationReport),
    RulesJson(String),
    Imported { imported: usize, total: usize },
}

/// 供桌面与 CLI `--json` 安全展示的脱敏文章投影（不含完整路径/token 原地址）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicRssArticle {
    pub entry_key: String,
    pub feed_id: String,
    pub feed_name: String,
    pub title: String,
    pub source_label: String,
    pub protocol_label: String,
    pub published_at: Option<i64>,
    pub downloaded: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RulePreviewItem {
    pub entry_key: String,
    pub feed_name: String,
    pub title: String,
    pub source_label: String,
    pub protocol_label: String,
    pub matched: bool,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WatchCandidate {
    pub fingerprint: String,
    pub file_path: PathBuf,
    pub file_name: String,
    pub info_hash: String,
    pub torrent_name: String,
    pub total_bytes: u64,
    pub files_count: usize,
    pub save_folder: Option<PathBuf>,
    pub auto_start: bool,
    pub already_seen: bool,
}

#[derive(Clone, Debug)]
pub struct PlannedAutomationJob {
    pub source_url: String,
    pub name: String,
    pub base_folder: PathBuf,
    pub category: String,
    pub paused: bool,
    pub content_layout: TorrentContentLayout,
    pub entry_key: Option<String>,
    pub watch_fingerprint: Option<String>,
    pub rule_id: Option<String>,
    pub episode: Option<EpisodeHit>,
}

fn sanitize_label(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|&c| !c.is_control() && !('\u{202a}'..='\u{202e}').contains(&c))
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(crate) fn validate_plain_dir(path: &Path, label: &str) -> Result<()> {
    if !path.is_absolute() || !path.is_dir() || !intake::plain_folder(path).unwrap_or(false) {
        return Err(format!("{label}必须是已存在的普通绝对目录"));
    }
    Ok(())
}

/// 校验 RSS 订阅源 URL：生产只允许 HTTPS，仅本机回环地址可用于 HTTP 本地验收测试。
pub fn validate_feed_url(raw: &str) -> Result<String> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > MAX_URL_BYTES
        || s.contains(['\\', '#'])
        || s.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("请填写有效的 HTTPS 订阅地址（仅本机回环可使用 HTTP）".into());
    }
    let url = reqwest::Url::parse(s)
        .map_err(|_| "请填写有效的 HTTPS 订阅地址（仅本机回环可使用 HTTP）")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none_or(str::is_empty)
        || url.port() == Some(0)
    {
        return Err("订阅地址不支持内嵌账号或无效端口".into());
    }
    let is_local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if url.scheme() == "https" || (url.scheme() == "http" && is_local) {
        Ok(url.into())
    } else {
        Err("请填写 HTTPS 订阅地址（仅本机回环可使用 HTTP）".into())
    }
}

/// 仅接受 HTTP(S) 与磁力链接，严禁订阅条目下发 `file://` 或其他本地协议。
fn validate_feed_item_url(raw: &str) -> Result<(String, &'static str)> {
    let norm = source::normalized(raw.trim())?;
    let (proto, url) = super::parse_source(&norm)?;
    match proto {
        Protocol::Http | Protocol::Hls => {
            let label = if url.path().to_ascii_lowercase().ends_with(".torrent") {
                "种子附件"
            } else if proto == Protocol::Hls {
                "HLS"
            } else {
                "HTTP"
            };
            Ok((norm, label))
        }
        Protocol::Magnet => Ok((norm, "磁力")),
        _ => Err("订阅仅允许 HTTP(S) 或磁力链接".into()),
    }
}

/// 根据文章标题生成仅含合法文件名字符的安全建议名；如不合格回退源地址。
pub fn safe_article_filename(title: &str, url: &str) -> String {
    let fallback = super::suggested_name(url);
    let sanitized: String = title
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) || ('\u{202a}'..='\u{202e}').contains(&c)
            {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = sanitized.trim_end_matches([' ', '.']);
    if trimmed.is_empty() || trimmed.encode_utf16().count() > 200 {
        return fallback;
    }
    let ext = Path::new(&fallback)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 16);
    let candidate = if Path::new(trimmed).extension().is_none()
        && let Some(ext) = ext
    {
        format!("{trimmed}.{ext}")
    } else {
        trimmed.to_owned()
    };
    if valid_name(&candidate) && candidate.encode_utf16().count() <= 240 {
        candidate
    } else if valid_name(&fallback) {
        fallback
    } else {
        "rss-item.bin".into()
    }
}

fn compile_regex(pattern: &str) -> Result<Regex> {
    if pattern.len() > MAX_PATTERN_BYTES {
        return Err("正则表达式长度不能超过 512 字节".into());
    }
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(MAX_REGEX_BYTES)
        .dfa_size_limit(MAX_REGEX_BYTES)
        .build()
        .map_err(|e| format!("正则表达式无效：{e}"))
}

fn glob_match_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn wildcard_expr_matches(text: &str, expr: &str) -> bool {
    let expr = expr.trim();
    if expr.is_empty() {
        return true;
    }
    let lower_text = text.to_lowercase();
    for group in expr.split_whitespace() {
        let mut any_branch = false;
        for branch in group.split('|').filter(|s| !s.is_empty()) {
            let matched = if branch.contains('*') || branch.contains('?') {
                let wrapped = format!("*{branch}*");
                glob_match_ci(&wrapped, text)
            } else {
                lower_text.contains(&branch.to_lowercase())
            };
            if matched {
                any_branch = true;
                break;
            }
        }
        if !any_branch {
            return false;
        }
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpisodeHit {
    pub season: u32,
    pub episode_start: u32,
    pub episode_end: u32,
    pub is_repack: bool,
}

static RE_SXXEXX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bS(\d{1,3})E(\d{1,4})(?:\s*[-–~]\s*E?(\d{1,4}))?\b").unwrap()
});
static RE_SXE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(\d{1,3})x(\d{1,4})(?:\s*[-–~]\s*(\d{1,4}))?\b").unwrap());
static RE_EP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s\[\(._-])(?:EP?|第)\s*(\d{1,4})(?:\s*[-–~]\s*(\d{1,4}))?(?:集|话|話|\b|[\s\]\)._-])").unwrap()
});
static RE_REPACK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z0-9])(REPACK|PROPER)(?:[^a-z0-9]|$)").unwrap());

/// 从标题提取季/集编号与 `REPACK`/`PROPER` 修正标记。
pub fn extract_episode(title: &str) -> Option<EpisodeHit> {
    let is_repack = RE_REPACK.is_match(title);
    for (re, has_season) in [(&*RE_SXXEXX, true), (&*RE_SXE, true), (&*RE_EP, false)] {
        if let Some(cap) = re.captures(title) {
            let (season, s_idx) = if has_season {
                (cap[1].parse::<u32>().ok()?, 2)
            } else {
                (1, 1)
            };
            let ep1 = cap[s_idx].parse::<u32>().ok()?;
            let ep2 = cap
                .get(s_idx + 1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .filter(|&e| e >= ep1)
                .unwrap_or(ep1);
            return Some(EpisodeHit {
                season,
                episode_start: ep1,
                episode_end: ep2,
                is_repack,
            });
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EpisodeToken {
    season: u32,
    episode: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EpisodeClause {
    season: u32,
    start: u32,
    end: Option<u32>,
}

fn parse_ep_token(raw: &str, default_season: Option<u32>) -> Result<EpisodeToken> {
    let s = raw.trim();
    if let Some((a, b)) = s.split_once(['x', 'X']) {
        let season = a
            .trim()
            .parse::<u32>()
            .map_err(|_| "剧集过滤器中的季编号无效")?;
        let episode = b
            .trim()
            .parse::<u32>()
            .map_err(|_| "剧集过滤器中的集编号无效")?;
        return Ok(EpisodeToken { season, episode });
    }
    if let Some(cap) = Regex::new(r"(?i)^S(\d{1,3})E(\d{1,4})$")
        .unwrap()
        .captures(s)
    {
        return Ok(EpisodeToken {
            season: cap[1].parse().map_err(|_| "季编号无效")?,
            episode: cap[2].parse().map_err(|_| "集编号无效")?,
        });
    }
    let clean = s.strip_prefix(['E', 'e']).unwrap_or(s);
    let ep = clean
        .parse::<u32>()
        .map_err(|_| "剧集过滤器格式有误，示例：1x01-1x10;1x12; 或 S01E01-E10")?;
    Ok(EpisodeToken {
        season: default_season.unwrap_or(1),
        episode: ep,
    })
}

fn parse_episode_filter(expr: &str) -> Result<Vec<EpisodeClause>> {
    let mut clauses = Vec::new();
    for raw in expr.split([';', ',']) {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((left, right)) = part.split_once('-') {
            let start = parse_ep_token(left, None)?;
            if right.trim().is_empty() {
                clauses.push(EpisodeClause {
                    season: start.season,
                    start: start.episode,
                    end: None,
                });
            } else {
                let end = parse_ep_token(right, Some(start.season))?;
                if end.season != start.season || end.episode < start.episode {
                    return Err("剧集区间必须在同一季内且结束集不小于起始集".into());
                }
                clauses.push(EpisodeClause {
                    season: start.season,
                    start: start.episode,
                    end: Some(end.episode),
                });
            }
        } else {
            let single = parse_ep_token(part, None)?;
            clauses.push(EpisodeClause {
                season: single.season,
                start: single.episode,
                end: Some(single.episode),
            });
        }
    }
    Ok(clauses)
}

fn episode_clauses_match(clauses: &[EpisodeClause], hit: EpisodeHit) -> bool {
    clauses.iter().any(|c| {
        c.season == hit.season
            && hit.episode_end >= c.start
            && c.end.is_none_or(|end| hit.episode_start <= end)
    })
}

/// 解析 RFC 2822 / RFC 3339 时间戳为秒级 Unix 时间。
fn parse_pub_time(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc2822(s)
        .or_else(|_| DateTime::parse_from_rfc3339(s))
        .ok()
        .map(|dt| dt.timestamp())
}

fn child_text<'a>(node: roxmltree::Node<'a, 'a>, names: &[&str]) -> Option<String> {
    node.children()
        .find(|n| n.is_element() && names.iter().any(|&tag| n.has_tag_name(tag)))
        .and_then(|n| {
            let joined: String = n
                .children()
                .filter(|c| c.is_text())
                .filter_map(|c| c.text())
                .collect();
            let t = joined.trim();
            (!t.is_empty()).then(|| t.to_owned())
        })
}

fn extract_entry_link(
    node: roxmltree::Node<'_, '_>,
    is_atom: bool,
) -> Option<(String, &'static str)> {
    let mut candidates = Vec::new();
    for child in node.children().filter(|c| c.is_element()) {
        if child.has_tag_name("enclosure")
            && let Some(url) = child.attribute("url")
        {
            let is_bt_hint = child
                .attribute("type")
                .is_some_and(|t| t.to_ascii_lowercase().contains("bittorrent"))
                || url.to_ascii_lowercase().starts_with("magnet:")
                || url.to_ascii_lowercase().ends_with(".torrent");
            candidates.push((if is_bt_hint { 0 } else { 1 }, url.to_owned()));
        } else if is_atom
            && child.has_tag_name("link")
            && let Some(href) = child.attribute("href")
        {
            let priority = match child.attribute("rel") {
                Some("enclosure") => 0,
                Some("alternate") | None => 2,
                _ => 3,
            };
            candidates.push((priority, href.to_owned()));
        } else if !is_atom
            && child.has_tag_name("link")
            && let Some(text) = child.text()
        {
            candidates.push((2, text.trim().to_owned()));
        }
    }
    candidates.sort_by_key(|(prio, _)| *prio);
    for (_, raw) in candidates {
        if let Ok(ok) = validate_feed_item_url(&raw) {
            return Some(ok);
        }
    }
    None
}

/// 解析 RSS 2.0 / RSS 1.0 / Atom XML 文档为脱敏可验证的 `RssArticle` 列表（最多 `max_articles` 条）。
pub fn parse_feed_xml(
    feed: &RssFeedConfig,
    xml: &str,
    max_articles: usize,
) -> Result<Vec<RssArticle>> {
    let doc = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}'))
        .map_err(|_| "订阅内容不是合法的 RSS/Atom XML 格式")?;
    let root = doc.root_element();
    let is_atom = root.has_tag_name("feed");
    let item_tag = if is_atom { "entry" } else { "item" };

    let mut out = Vec::new();
    let mut seen_keys = HashSet::new();
    for node in doc
        .descendants()
        .filter(|n| n.is_element() && n.has_tag_name(item_tag))
    {
        if out.len() >= max_articles {
            break;
        }
        let Some((download_url, protocol_label)) = extract_entry_link(node, is_atom) else {
            continue;
        };
        let raw_title = child_text(node, &["title"]).unwrap_or_default();
        let title = {
            let clean = sanitize_label(&raw_title, 300);
            if clean.is_empty() {
                safe_article_filename("", &download_url)
            } else {
                clean
            }
        };
        let explicit_guid = child_text(node, if is_atom { &["id"] } else { &["guid", "id"] });
        let is_repack = extract_episode(&title).is_some_and(|e| e.is_repack);
        let guid = explicit_guid
            .clone()
            .unwrap_or_else(|| download_url.clone());
        let published_at = child_text(node, &["pubDate", "published", "updated", "date"])
            .and_then(|s| parse_pub_time(&s));
        // 显式提供 GUID/ID 时忽略易变的临时签名 query 参数；但保留明确 REPACK/PROPER 升级识别。
        let key_material = if let Some(ref g) = explicit_guid {
            if is_repack {
                format!("{}|guid:{}|repack", feed.id, g)
            } else {
                format!("{}|guid:{}", feed.id, g)
            }
        } else {
            let base_url = download_url
                .split(['?', '#'])
                .next()
                .unwrap_or(&download_url);
            if is_repack {
                format!("{}|url:{}|repack", feed.id, base_url)
            } else {
                format!("{}|url:{}", feed.id, base_url)
            }
        };
        let entry_key = format!("{:x}", Sha256::new_with_prefix(key_material).finalize());
        if !seen_keys.insert(entry_key.clone()) {
            continue;
        }
        out.push(RssArticle {
            entry_key,
            feed_id: feed.id.clone(),
            feed_name: feed.name.clone(),
            title,
            source_label: logging::sanitize_source(&download_url),
            protocol_label: protocol_label.to_owned(),
            download_url,
            published_at,
            guid,
        });
    }
    Ok(out)
}

/// 复用全局代理/绑定 `Client` 抓取单个 RSS 订阅源并按上限解析。
pub async fn fetch_rss_feed(
    client: &reqwest::Client,
    feed: &RssFeedConfig,
    max_articles: usize,
) -> Result<Vec<RssArticle>> {
    let url = validate_feed_url(&feed.url)?;
    let mut response = client
        .get(&url)
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .header(
            reqwest::header::ACCEPT,
            "application/rss+xml, application/atom+xml, application/xml, text/xml;q=0.9",
        )
        .send()
        .await
        .map_err(|_| "无法获取 RSS 订阅源，请检查网络与代理设置")?;
    validate_feed_url(response.url().as_str()).map_err(|_| "RSS 订阅重定向到了不受信任的地址")?;
    if !response.status().is_success() {
        return Err(format!("RSS 订阅返回 HTTP {}", response.status().as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RSS_BYTES as u64)
    {
        return Err("RSS 订阅响应超过 2 MiB 上限".into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "读取 RSS 订阅内容中断")?
    {
        if chunk.len() > MAX_RSS_BYTES - body.len() {
            return Err("RSS 订阅响应超过 2 MiB 上限".into());
        }
        body.extend_from_slice(&chunk);
    }
    let text = std::str::from_utf8(&body).map_err(|_| "RSS 订阅内容需要使用 UTF-8 编码")?;
    parse_feed_xml(feed, text, max_articles)
}

#[derive(Clone, Debug)]
pub struct RuleEval {
    pub matched: bool,
    pub reason: String,
    pub episode: Option<EpisodeHit>,
}

/// 预编译单条规则（规范化、正则和剧集过滤器仅编译一次，避免大批量评估重复计算）。
pub struct CompiledRule {
    rule: RssRule,
    must_contain_re: Option<regex::Regex>,
    must_not_re: Option<regex::Regex>,
    episode_clauses: Option<Vec<EpisodeClause>>,
}

impl CompiledRule {
    pub fn compile(rule: &RssRule) -> Result<Self> {
        let clean = rule.normalized(false)?;
        let must_contain_re = if clean.use_regex && !clean.must_contain.is_empty() {
            Some(compile_regex(&clean.must_contain)?)
        } else {
            None
        };
        let must_not_re = if clean.use_regex && !clean.must_not.is_empty() {
            Some(compile_regex(&clean.must_not)?)
        } else {
            None
        };
        let episode_clauses = if !clean.episode_filter.is_empty() {
            Some(parse_episode_filter(&clean.episode_filter)?)
        } else {
            None
        };
        Ok(Self {
            rule: clean,
            must_contain_re,
            must_not_re,
            episode_clauses,
        })
    }

    pub fn evaluate(
        &self,
        article: &RssArticle,
        feed_url: Option<&str>,
        rss_options: &RssOptions,
        state: &AutomationState,
        now_secs: i64,
    ) -> RuleEval {
        let clean_rule = &self.rule;
        if clean_rule.needs_feed_rebind {
            return RuleEval {
                matched: false,
                reason: "需重新关联订阅源（导入自脱敏规则文件）".into(),
                episode: None,
            };
        }
        if !clean_rule.feed_urls.is_empty() {
            let applies = feed_url.is_some_and(|u| clean_rule.feed_urls.iter().any(|f| f == u));
            if !applies {
                return RuleEval {
                    matched: false,
                    reason: "订阅源未勾选".into(),
                    episode: None,
                };
            }
        }
        if !clean_rule.must_contain.is_empty() {
            let ok = if let Some(re) = &self.must_contain_re {
                re.is_match(&article.title)
            } else {
                wildcard_expr_matches(&article.title, &clean_rule.must_contain)
            };
            if !ok {
                return RuleEval {
                    matched: false,
                    reason: "未包含必需关键字".into(),
                    episode: None,
                };
            }
        }
        if !clean_rule.must_not.is_empty() {
            let excluded = if let Some(re) = &self.must_not_re {
                re.is_match(&article.title)
            } else {
                wildcard_expr_matches(&article.title, &clean_rule.must_not)
            };
            if excluded {
                return RuleEval {
                    matched: false,
                    reason: "命中排除关键字".into(),
                    episode: None,
                };
            }
        }
        let episode = extract_episode(&article.title);
        if let Some(clauses) = &self.episode_clauses {
            let Some(hit) = episode else {
                return RuleEval {
                    matched: false,
                    reason: "未能识别剧集编号".into(),
                    episode: None,
                };
            };
            if !episode_clauses_match(clauses, hit) {
                return RuleEval {
                    matched: false,
                    reason: format!("剧集 {}x{:02} 不在范围内", hit.season, hit.episode_start),
                    episode: Some(hit),
                };
            }
        }
        if state.is_entry_seen(&article.entry_key) {
            return RuleEval {
                matched: false,
                reason: "已下载（条目去重）".into(),
                episode,
            };
        }
        if clean_rule.ignore_days > 0
            && let Some(&last) = state.rule_last_match.get(&clean_rule.id)
        {
            let window = i64::from(clean_rule.ignore_days) * 86_400;
            if now_secs < last.saturating_add(window) {
                return RuleEval {
                    matched: false,
                    reason: format!("处于 {} 天忽略冷却期内", clean_rule.ignore_days),
                    episode,
                };
            }
        }
        if clean_rule.smart_filter
            && let Some(hit) = episode
        {
            let history = state.rule_episodes.get(&clean_rule.id);
            for ep in hit.episode_start..=hit.episode_end {
                if let Some(prev) = history.and_then(|list| {
                    list.iter()
                        .rev()
                        .find(|m| m.season == hit.season && m.episode == ep)
                }) {
                    let upgrade =
                        rss_options.smart_repack_proper && hit.is_repack && !prev.is_repack;
                    if !upgrade {
                        return RuleEval {
                            matched: false,
                            reason: format!("智能过滤去重（{}x{:02} 已存在）", hit.season, ep),
                            episode: Some(hit),
                        };
                    }
                }
            }
        }
        RuleEval {
            matched: true,
            reason: if let Some(hit) = episode {
                if hit.is_repack {
                    format!("命中（{}x{:02} 修正版）", hit.season, hit.episode_start)
                } else {
                    format!("命中（{}x{:02}）", hit.season, hit.episode_start)
                }
            } else {
                "命中规则".into()
            },
            episode,
        }
    }
}

/// 评估单篇文章是否命中指定规则（纯只读函数，同时驱动实时预览与自动规划）。
pub fn evaluate_rule_article(
    rule: &RssRule,
    article: &RssArticle,
    feed_url: Option<&str>,
    rss_options: &RssOptions,
    state: &AutomationState,
    now_secs: i64,
) -> Result<RuleEval> {
    Ok(CompiledRule::compile(rule)?.evaluate(article, feed_url, rss_options, state, now_secs))
}

/// 生成单条规则对当前文章缓存的实时预览明细（对应 `XD-07.31`）。
pub fn preview_rule_matches(
    rule: &RssRule,
    rss_options: &RssOptions,
    state: &AutomationState,
    now_secs: i64,
) -> Result<Vec<RulePreviewItem>> {
    let compiled = CompiledRule::compile(rule)?;
    let feed_url_by_id: HashMap<&str, &str> = rss_options
        .feeds
        .iter()
        .map(|f| (f.id.as_str(), f.url.as_str()))
        .collect();
    let mut items = Vec::with_capacity(state.articles.len());
    for article in &state.articles {
        let feed_url = feed_url_by_id.get(article.feed_id.as_str()).copied();
        let eval = compiled.evaluate(article, feed_url, rss_options, state, now_secs);
        items.push(RulePreviewItem {
            entry_key: article.entry_key.clone(),
            feed_name: article.feed_name.clone(),
            title: article.title.clone(),
            source_label: article.source_label.clone(),
            protocol_label: article.protocol_label.clone(),
            matched: eval.matched,
            reason: eval.reason,
        });
    }
    Ok(items)
}

/// 严格区分「未配置默认目录」和「明确配置但已失效」，后者直接报错绝不静默改存其他盘。
pub fn resolve_base_folder(destinations: &SaveOptions, fallback_dir: &Path) -> Result<PathBuf> {
    match &destinations.default_folder {
        Some(dir) => {
            validate_plain_dir(dir, "默认下载目录")?;
            Ok(dir.clone())
        }
        None => Ok(fallback_dir.to_path_buf()),
    }
}

pub fn effective_base_folder<'a>(
    destinations: &'a SaveOptions,
    fallback_dir: &'a Path,
) -> &'a Path {
    destinations
        .default_folder
        .as_deref()
        .filter(|p| p.is_dir())
        .unwrap_or(fallback_dir)
}

pub fn job_from_article(
    article: &RssArticle,
    destinations: &SaveOptions,
    fallback_dir: &Path,
) -> Result<PlannedAutomationJob> {
    let base_folder = resolve_base_folder(destinations, fallback_dir)?;
    Ok(PlannedAutomationJob {
        source_url: article.download_url.clone(),
        name: safe_article_filename(&article.title, &article.download_url),
        base_folder,
        category: String::new(),
        paused: false,
        content_layout: TorrentContentLayout::Original,
        entry_key: Some(article.entry_key.clone()),
        watch_fingerprint: None,
        rule_id: None,
        episode: None,
    })
}

pub fn job_from_watch(
    cand: &WatchCandidate,
    destinations: &SaveOptions,
    fallback_dir: &Path,
) -> Result<PlannedAutomationJob> {
    let base = match &cand.save_folder {
        Some(dir) => {
            validate_plain_dir(dir, "覆盖保存位置")?;
            dir.clone()
        }
        None => resolve_base_folder(destinations, fallback_dir)?,
    };
    Ok(PlannedAutomationJob {
        source_url: cand.file_path.to_string_lossy().into_owned(),
        name: cand.torrent_name.clone(),
        base_folder: base,
        category: String::new(),
        paused: !cand.auto_start,
        content_layout: TorrentContentLayout::Original,
        entry_key: None,
        watch_fingerprint: Some(cand.fingerprint.clone()),
        rule_id: None,
        episode: None,
    })
}

/// 对指定文章切片执行规则评估（支持先评估本轮完整未裁切文章，再裁切界面预览缓存），
/// 并严格拒绝失效的自定义目录或默认目录，返回规划结果与错误明细。
pub fn plan_rule_downloads_for_articles(
    profile: &AutomationProfile,
    articles: &[RssArticle],
    state: &mut AutomationState,
    destinations: &SaveOptions,
    fallback_dir: &Path,
    now_secs: i64,
) -> (Vec<PlannedAutomationJob>, Vec<String>) {
    if !profile.rss.enabled || !profile.rss.auto_download_enabled {
        return (Vec::new(), Vec::new());
    }
    let feed_by_id: HashMap<&str, &RssFeedConfig> = profile
        .rss
        .feeds
        .iter()
        .map(|f| (f.id.as_str(), f))
        .collect();
    let default_base = resolve_base_folder(destinations, fallback_dir);

    let mut planned = Vec::new();
    let mut errors = Vec::new();
    for rule in &profile.rules {
        if !rule.enabled {
            continue;
        }
        if rule.needs_feed_rebind {
            errors.push(format!(
                "规则「{}」需重新关联订阅源，已跳过自动入队",
                rule.name
            ));
            continue;
        }
        let target_base = if rule.save_to_other {
            match &rule.save_folder {
                Some(dir) => match validate_plain_dir(dir, "规则保存目录") {
                    Ok(()) => dir.clone(),
                    Err(err) => {
                        errors.push(format!(
                            "规则「{}」指定的保存目录不可用，已跳过：{err}",
                            rule.name
                        ));
                        continue;
                    }
                },
                None => {
                    errors.push(format!(
                        "规则「{}」已开启保存到其他目录但未填写路径，已跳过",
                        rule.name
                    ));
                    continue;
                }
            }
        } else {
            match &default_base {
                Ok(dir) => dir.clone(),
                Err(err) => {
                    errors.push(format!(
                        "规则「{}」使用的默认下载目录不可用，已跳过：{err}",
                        rule.name
                    ));
                    continue;
                }
            }
        };
        let compiled = match CompiledRule::compile(rule) {
            Ok(c) => c,
            Err(err) => {
                errors.push(format!("规则「{}」配置无效，已跳过：{err}", rule.name));
                continue;
            }
        };
        let mut rule_triggered = false;
        for article in articles {
            let Some(feed) = feed_by_id.get(article.feed_id.as_str()) else {
                continue;
            };
            if !feed.enabled || !feed.auto_download {
                continue;
            }
            let eval = compiled.evaluate(
                article,
                Some(feed.url.as_str()),
                &profile.rss,
                state,
                now_secs,
            );
            if !eval.matched {
                continue;
            }
            state.record_seen_entry(&article.entry_key);
            if let Some(hit) = eval.episode {
                let eps = state.rule_episodes.entry(rule.id.clone()).or_default();
                for ep in hit.episode_start..=hit.episode_end {
                    eps.push(MatchedEpisode {
                        season: hit.season,
                        episode: ep,
                        is_repack: hit.is_repack,
                    });
                }
                if eps.len() > MAX_RULE_EPISODES {
                    let extra = eps.len() - MAX_RULE_EPISODES;
                    eps.drain(0..extra);
                }
            }
            planned.push(PlannedAutomationJob {
                source_url: article.download_url.clone(),
                name: safe_article_filename(&article.title, &article.download_url),
                base_folder: target_base.clone(),
                category: rule.category.clone(),
                paused: matches!(rule.add_mode, RuleAddMode::AlwaysPaused),
                content_layout: rule.content_layout,
                entry_key: Some(article.entry_key.clone()),
                watch_fingerprint: None,
                rule_id: Some(rule.id.clone()),
                episode: eval.episode,
            });
            rule_triggered = true;
            if rule.ignore_days > 0 {
                break;
            }
        }
        if rule_triggered {
            state.rule_last_match.insert(rule.id.clone(), now_secs);
        }
    }
    (planned, errors)
}

/// 规划当前启用规则命中的待提交任务，同时原地更新去重状态（供服务批创建）。
pub fn plan_rule_downloads(
    profile: &AutomationProfile,
    state: &mut AutomationState,
    destinations: &SaveOptions,
    fallback_dir: &Path,
    now_secs: i64,
) -> Vec<PlannedAutomationJob> {
    let articles = state.articles.clone();
    plan_rule_downloads_for_articles(
        profile,
        &articles,
        state,
        destinations,
        fallback_dir,
        now_secs,
    )
    .0
}

/// 将完整订阅 URL 脱敏为不含凭据、路径密钥、查询参数和令牌的安全绑定标识。
pub fn sanitize_feed_binding(raw_url: &str) -> String {
    let hash = format!("{:x}", Sha256::new_with_prefix(raw_url.trim()).finalize());
    let short = &hash[..10];
    if let Ok(u) = reqwest::Url::parse(raw_url.trim()) {
        let origin = u.origin().ascii_serialization();
        if origin != "null" {
            return format!("{origin}#{short}");
        }
    }
    format!("feed#{short}")
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesEnvelope {
    version: u8,
    rules: Vec<RssRule>,
}

/// 将规则导出为不含订阅令牌/凭据的规范 JSON 字符串（剥离原始订阅 URL，仅留脱敏绑定标识）。
pub fn export_rules_json(rules: &[RssRule]) -> Result<String> {
    let sanitized: Vec<RssRule> = rules
        .iter()
        .map(|rule| {
            let mut copy = rule.clone();
            if !copy.feed_urls.is_empty() {
                let mut bindings: Vec<String> = copy
                    .feed_urls
                    .iter()
                    .map(|u| sanitize_feed_binding(u))
                    .collect();
                bindings.sort();
                bindings.dedup();
                copy.feed_urls.clear();
                copy.feed_bindings = bindings;
                copy.needs_feed_rebind = true;
            } else if !copy.feed_bindings.is_empty() {
                copy.needs_feed_rebind = true;
            }
            copy
        })
        .collect();
    let envelope = RulesEnvelope {
        version: 2,
        rules: sanitized,
    };
    serde_json::to_string_pretty(&envelope).map_err(|_| "无法序列化下载规则".into())
}

/// 从 JSON 导入规则（兼容 v1/v2），确保脱敏导出的绑定不会被静默扩大为匹配所有订阅源。
pub fn import_rules_json(raw: &str) -> Result<Vec<RssRule>> {
    if raw.len() > MAX_RULES_IMPORT_BYTES {
        return Err("规则文件不能超过 1 MiB".into());
    }
    let clean = raw.trim_start_matches('\u{feff}');
    let envelope: RulesEnvelope =
        serde_json::from_str(clean).map_err(|_| "规则文件格式有误，需要 OFDown v1/v2 规则 JSON")?;
    if !matches!(envelope.version, 1 | 2) {
        return Err("不支持的规则文件版本".into());
    }
    if envelope.rules.len() > MAX_RSS_RULES {
        return Err(format!("导入的规则数超过上限（{MAX_RSS_RULES} 条）"));
    }
    let mut out = Vec::with_capacity(envelope.rules.len());
    for rule in &envelope.rules {
        let mut normalized = rule.normalized(rule.save_to_other)?;
        if normalized.feed_urls.is_empty() && !normalized.feed_bindings.is_empty() {
            normalized.needs_feed_rebind = true;
        }
        out.push(normalized);
    }
    Ok(out)
}

/// 按有界字典序游标分批扫描监控文件夹中的 `.torrent` 文件（避免普通文件占满前 512 项或超过 512 份种子时长期漏扫）。
pub fn scan_watch_folders_cursor(
    watch: &WatchOptions,
    state: &mut AutomationState,
    active_hashes: &HashSet<String>,
) -> Vec<WatchCandidate> {
    #[cfg(not(feature = "bt"))]
    {
        let _ = (watch, state, active_hashes);
        Vec::new()
    }
    #[cfg(feature = "bt")]
    {
        const MAX_DIR_ENUM_ENTRIES: usize = 65_536;
        let mut out = Vec::new();
        let mut seen_hashes = HashSet::new();
        for entry in &watch.folders {
            if !entry.enabled || validate_plain_dir(&entry.folder, "监控文件夹").is_err() {
                continue;
            }
            if let Some(save) = &entry.save_folder
                && validate_plain_dir(save, "覆盖保存位置").is_err()
            {
                continue;
            }
            let Ok(read_dir) = fs::read_dir(&entry.folder) else {
                continue;
            };
            // 先轻量收集 `.torrent` 文件名（不打开或 stat 普通文件），确保普通文件再多也不会挤占批次额度。
            let mut torrent_names: Vec<String> = Vec::new();
            for item in read_dir.flatten().take(MAX_DIR_ENUM_ENTRIES) {
                let name = item.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if Path::new(name_str)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
                {
                    torrent_names.push(name_str.to_owned());
                }
            }
            torrent_names.sort();
            let cursor_key = entry.id.clone();
            let cursor = state.watch_cursors.get(&cursor_key).map(String::as_str);
            let start = match cursor {
                Some(cur) => torrent_names
                    .iter()
                    .position(|n| n.as_str() > cur)
                    .unwrap_or(0),
                None => 0,
            };
            let end = (start + MAX_WATCH_SCAN_FILES).min(torrent_names.len());
            if end < torrent_names.len() {
                if let Some(last) = torrent_names.get(end.saturating_sub(1)) {
                    state.watch_cursors.insert(cursor_key, last.clone());
                }
            } else {
                state.watch_cursors.remove(&cursor_key);
            }
            for name in &torrent_names[start..end] {
                let path = entry.folder.join(name);
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_TORRENT_BYTES {
                    continue;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        continue;
                    }
                }
                #[cfg(unix)]
                if meta.file_type().is_symlink() {
                    continue;
                }
                let Ok(mut f) = fs::File::open(&path) else {
                    continue;
                };
                let mut data = Vec::new();
                if f.by_ref()
                    .take(MAX_TORRENT_BYTES + 1)
                    .read_to_end(&mut data)
                    .is_err()
                    || data.len() as u64 > MAX_TORRENT_BYTES
                {
                    continue;
                }
                let Ok(parsed) = librqbit::torrent_from_bytes(&data) else {
                    continue;
                };
                let info_hash = parsed.info_hash.as_string().to_ascii_lowercase();
                if !seen_hashes.insert(info_hash.clone()) {
                    continue;
                }
                let raw_name = parsed
                    .info
                    .data
                    .name
                    .as_ref()
                    .and_then(|n| std::str::from_utf8(n.as_ref()).ok())
                    .map(|n| safe_article_filename(n, &format!("{info_hash}.torrent")))
                    .unwrap_or_else(|| format!("{info_hash}.torrent"));
                let mut total_bytes = parsed.info.data.length.unwrap_or(0);
                let mut files_count = usize::from(parsed.info.data.length.is_some());
                if let Some(files) = &parsed.info.data.files {
                    total_bytes = files.iter().map(|fi| fi.length).sum();
                    files_count = files.len();
                }
                let file_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| raw_name.clone());
                let fingerprint = format!("btih:{info_hash}");
                let already_seen =
                    state.is_watch_seen(&fingerprint) || active_hashes.contains(&info_hash);
                out.push(WatchCandidate {
                    fingerprint,
                    file_path: path,
                    file_name,
                    info_hash,
                    torrent_name: raw_name,
                    total_bytes,
                    files_count,
                    save_folder: entry.save_folder.clone(),
                    auto_start: entry.auto_start,
                    already_seen,
                });
            }
        }
        out
    }
}

/// 扫描配置的本地监控目录中符合大小的常规 `.torrent` 文件并去重列出（只读不推进游标）。
pub fn scan_watch_folders(
    watch: &WatchOptions,
    state: &AutomationState,
    active_hashes: &HashSet<String>,
) -> Vec<WatchCandidate> {
    let mut temp_state = state.clone();
    scan_watch_folders_cursor(watch, &mut temp_state, active_hashes)
}

/// 规划监控文件夹的自动入队任务（仅当 `watch.enabled` 开启时生效，并自动去重标记）。
pub fn plan_watch_downloads(
    profile: &AutomationProfile,
    state: &mut AutomationState,
    active_hashes: &HashSet<String>,
    destinations: &SaveOptions,
    fallback_dir: &Path,
) -> Vec<PlannedAutomationJob> {
    if !profile.watch.enabled {
        return Vec::new();
    }
    let candidates = scan_watch_folders_cursor(&profile.watch, state, active_hashes);
    let mut planned = Vec::new();
    for cand in candidates {
        if cand.already_seen {
            continue;
        }
        if let Ok(job) = job_from_watch(&cand, destinations, fallback_dir) {
            state.record_watch_seen(&cand.fingerprint);
            planned.push(job);
        }
    }
    planned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rss_and_atom_safely_rejecting_file_urls_and_xxe() {
        let feed = RssFeedConfig {
            id: "f1".into(),
            name: "测试订阅".into(),
            url: "https://example.org/rss.xml?token=secret_123".into(),
            enabled: true,
            auto_download: true,
        }
        .normalized()
        .unwrap();

        let rss_xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <rss version="2.0"><channel><title>Feed</title>
        <item>
            <title>Ubuntu.24.04.S01E02.1080p</title>
            <enclosure url="https://cdn.example.org/file.torrent?auth=tok999" type="application/x-bittorrent" />
            <pubDate>Fri, 18 Dec 2026 08:00:00 +0000</pubDate>
        </item>
        <item>
            <title>Evil Local File</title>
            <link>file:///C:/Windows/System32/calc.exe</link>
        </item>
        </channel></rss>"#;

        let items = parse_feed_xml(&feed, rss_xml, 50).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Ubuntu.24.04.S01E02.1080p");
        assert_eq!(items[0].source_label, "https://cdn.example.org");
        assert!(!items[0].source_label.contains("tok999"));
        assert!(items[0].published_at.is_some());

        let atom_xml = r#"<feed xmlns="http://www.w3.org/2005/Atom">
            <entry>
                <id>tag:1</id>
                <title>Linux-ISO-PROPER</title>
                <link rel="enclosure" href="magnet:?xt=urn:btih:00112233445566778899aabbccddeeff00112233" />
                <updated>2026-12-18T08:05:00Z</updated>
            </entry>
        </feed>"#;
        let atom_items = parse_feed_xml(&feed, atom_xml, 50).unwrap();
        assert_eq!(atom_items.len(), 1);
        assert_eq!(atom_items[0].protocol_label, "磁力");

        // XXE/DTD 实体声明必须被 roxmltree 拒绝
        let dtd = r#"<!DOCTYPE rss [<!ENTITY a "lol">]><rss><channel></channel></rss>"#;
        assert!(parse_feed_xml(&feed, dtd, 10).is_err());
    }

    #[test]
    fn rule_matching_smart_episodes_cooldown_and_import_export_work() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("shows");
        fs::create_dir(&save_dir).unwrap();

        let feed = RssFeedConfig {
            id: "f1".into(),
            name: "动漫测试".into(),
            url: "https://example.org/rss.xml".into(),
            enabled: true,
            auto_download: true,
        };
        let rss_opts = RssOptions {
            enabled: true,
            auto_download_enabled: true,
            smart_repack_proper: true,
            feeds: vec![feed.clone()],
            ..Default::default()
        };
        let rule = RssRule {
            id: "r1".into(),
            name: "追番".into(),
            enabled: true,
            use_regex: false,
            must_contain: "ShowName 1080p|2160p".into(),
            must_not: "CAM".into(),
            episode_filter: "1x01-1x05;1x08;".into(),
            smart_filter: true,
            category: "视频".into(),
            save_to_other: true,
            save_folder: Some(save_dir.clone()),
            ignore_days: 0,
            add_mode: RuleAddMode::AlwaysPaused,
            content_layout: TorrentContentLayout::Subfolder,
            feed_urls: vec![feed.url.clone()],
            feed_bindings: Vec::new(),
            needs_feed_rebind: false,
        };

        let json = export_rules_json(std::slice::from_ref(&rule)).unwrap();
        assert!(!json.contains("https://example.org/rss.xml"));
        let imported = import_rules_json(&json).unwrap();
        assert_eq!(imported.len(), 1);
        assert!(imported[0].feed_urls.is_empty());
        assert!(imported[0].needs_feed_rebind);
        assert_eq!(imported[0].feed_bindings.len(), 1);
        let rebound_eval = evaluate_rule_article(
            &imported[0],
            &RssArticle {
                entry_key: "rebind".into(),
                feed_id: "f1".into(),
                feed_name: "动漫测试".into(),
                title: "ShowName.S01E03.1080p.WEB".into(),
                download_url: "https://cdn.example.org/rebind.torrent".into(),
                source_label: "https://cdn.example.org".into(),
                protocol_label: "种子附件".into(),
                published_at: None,
                guid: "rebind".into(),
            },
            Some(&feed.url),
            &rss_opts,
            &AutomationState::default(),
            1_000_000,
        )
        .unwrap();
        assert!(!rebound_eval.matched);
        assert!(rebound_eval.reason.contains("重新关联"));

        let make_art = |key: &str, title: &str| RssArticle {
            entry_key: key.into(),
            feed_id: "f1".into(),
            feed_name: "动漫测试".into(),
            title: title.into(),
            download_url: format!("https://cdn.example.org/{key}.torrent"),
            source_label: "https://cdn.example.org".into(),
            protocol_label: "BT".into(),
            published_at: None,
            guid: key.into(),
        };

        let mut state = AutomationState {
            articles: vec![
                make_art("k1", "ShowName.S01E03.1080p.WEB"),
                make_art("k2", "ShowName.S01E03.2160p.Duplicate"),
                make_art("k3", "ShowName.S01E03.1080p.REPACK"),
                make_art("k4", "ShowName.S01E06.1080p.OutOfRange"),
                make_art("k5", "ShowName.S01E08.1080p.CAM"),
            ],
            ..Default::default()
        };

        let profile = AutomationProfile {
            rss: rss_opts.clone(),
            rules: vec![rule.clone()],
            watch: WatchOptions::default(),
        };
        let planned = plan_rule_downloads(
            &profile,
            &mut state,
            &SaveOptions::default(),
            dir.path(),
            1_000_000,
        );
        // k1 命中，k2 被智能过滤去重跳过，k3 因 REPACK 升级放行，k4 超出集数范围，k5 被必须不含排除
        assert_eq!(planned.len(), 2);
        assert_eq!(planned[0].base_folder, save_dir);
        assert_eq!(planned[0].category, "视频");
        assert!(planned[0].paused);
        assert_eq!(planned[0].content_layout, TorrentContentLayout::Subfolder);

        // 冷却期验证：设 ignore_days = 3 后立即可触发处于冷却
        let mut cooldown_rule = rule;
        cooldown_rule.ignore_days = 3;
        let eval = evaluate_rule_article(
            &cooldown_rule,
            &make_art("k9", "ShowName.S01E04.1080p"),
            Some(&feed.url),
            &rss_opts,
            &state,
            1_000_100,
        )
        .unwrap();
        assert!(!eval.matched);
        assert!(eval.reason.contains("冷却期"));

        // 拒绝相对路径与非法正则注入
        assert!(import_rules_json(r#"{"version":1,"rules":[{"name":"bad","save_to_other":true,"save_folder":"rel/path"}]}"#).is_err());
        assert!(import_rules_json(r#"{"version":1,"rules":[{"name":"badre","use_regex":true,"must_contain":"[unclosed"}]}"#).is_err());
    }
}
