//! BT discovery policy. URLs may contain passkeys. Keep the whole preference
//! record in protected storage and never copy URLs into a task or an error.
use crate::{Result, Url};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, net::IpAddr, time::Duration};

const MAX_BODY: usize = 256 * 1024;
const MAX_MANUAL: usize = 32;
const MAX_ONLINE: usize = 128;
const MAX_URL: usize = 2048;
/// 默认推荐的公网高质量在线 Tracker 列表（HTTPS 直连，仅用于公开 BT 任务，私有种子始终禁用）。
pub const DEFAULT_TRACKER_FEED: &str = "https://cf.trackerslist.com/best.txt";
#[cfg(feature = "bt")]
const DAY: i64 = 86_400_000;
#[cfg(feature = "bt")]
const BACKOFF: i64 = 900_000;
#[cfg(feature = "bt")]
const LEASE: i64 = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dht {
    /// 仅在缺少可用原始 Tracker 与直连节点时启用 DHT。
    Auto,
    /// 对所有公开任务始终启用 DHT（私有种子仍强制禁用）。
    #[default]
    Public,
    Off,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Discovery {
    pub dht: Dht,
    pub local: bool,
    pub manual: Vec<String>,
    pub subscribe: bool,
    pub feed: String,
    cache: Cache,
}

impl Default for Discovery {
    fn default() -> Self {
        Self {
            dht: Dht::Public,
            local: true,
            manual: Vec::new(),
            subscribe: false,
            feed: String::new(),
            cache: Cache::default(),
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Cache {
    source: String,
    entries: Vec<String>,
    updated: i64,
    attempted: i64,
    failed: bool,
}

fn parse_url(s: &str) -> Option<Url> {
    if s.len() > MAX_URL
        || s.contains(['\\', '#'])
        || s.chars().any(|c| c.is_control() || c.is_whitespace())
        || !s
            .split_once("://")
            .is_some_and(|(_, rest)| !rest.is_empty() && !rest.starts_with('/'))
    {
        return None;
    }
    let url = Url::parse(s).ok()?;
    if url.host_str().is_none_or(|h| h.is_empty())
        || url.port() == Some(0)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str().len() > MAX_URL
    {
        return None;
    }
    Some(url)
}

pub(crate) fn tracker(s: &str) -> Option<String> {
    let mut url = parse_url(s)?;
    match url.scheme() {
        "udp" if url.port().is_some() => {
            // URL treats UDP as non-special, so DNS names retain their case.
            let host = url.host_str()?.to_ascii_lowercase();
            url.set_host(Some(&host)).ok()?;
            Some(url.into())
        }
        "http" | "https" => Some(url.into()),
        _ => None,
    }
}

fn local_host(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
}

fn subscription(s: &str) -> Result<Url> {
    parse_url(s)
        .filter(|u| u.scheme() == "https" || (u.scheme() == "http" && local_host(u)))
        .ok_or_else(|| "请填写 HTTPS 列表地址，仅本机可使用 HTTP".into())
}

// A remote list is less trusted than a manually specified tracker. Never
// import credentials, loopback or private literals from a remote publisher.
fn public_host(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    match host.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(IpAddr::V4(ip)) => {
            !ip.is_private()
                && !ip.is_link_local()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && ip.octets()[0] != 0
        }
        Ok(IpAddr::V6(ip)) => {
            !ip.is_unique_local()
                && !ip.is_unicast_link_local()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && !ip.is_unspecified()
        }
        Err(_) => {
            host.contains('.')
                && !host.ends_with(".local")
                && !host.ends_with(".localhost")
                && host.bytes().any(|c| c.is_ascii_alphabetic())
                && host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        }
    }
}

fn parse_list(text: &str, source: Option<&Url>) -> Result<Vec<String>> {
    let max = if source.is_some() {
        MAX_ONLINE
    } else {
        MAX_MANUAL
    };
    if text.len() > MAX_BODY {
        return Err("Tracker 列表超过 256 KiB".into());
    }
    let mut entries = Vec::new();
    let mut unique = HashSet::new();
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        // 在线公共列表中常附带浏览器 WebTorrent 专用的 ws/wss 地址，桌面端解析在线列表时自动忽略。
        if source.is_some()
            && (line.len() >= 5 && line[..5].eq_ignore_ascii_case("ws://")
                || line.len() >= 6 && line[..6].eq_ignore_ascii_case("wss://"))
        {
            continue;
        }
        let Some(url) = tracker(line) else {
            return Err(format!(
                "第 {} 行无效，请使用 HTTP、HTTPS 或带端口的 UDP 地址",
                i + 1
            ));
        };
        if source.is_some_and(|s| !local_host(s))
            && !Url::parse(&url).is_ok_and(|t| public_host(&t))
        {
            return Err(format!("在线列表第 {} 行含非公开地址", i + 1));
        }
        if unique.insert(url.clone()) {
            if entries.len() == max {
                return Err(format!("Tracker 列表最多 {max} 条，已保留原列表"));
            }
            entries.push(url);
        }
    }
    if source.is_some() && entries.is_empty() {
        return Err("在线列表为空，已保留原列表".into());
    }
    Ok(entries)
}

pub fn manual_list(text: &str) -> Result<Vec<String>> {
    parse_list(text, None)
}

impl Discovery {
    pub fn validated(mut self) -> Result<Self> {
        self.manual = manual_list(&self.manual.join("\n"))?;
        self.feed = self.feed.trim().to_owned();
        if self.subscribe || !self.feed.is_empty() {
            let url = subscription(&self.feed)?;
            self.feed = url.into();
        }
        if self.feed != self.cache.source {
            self.cache = Cache {
                source: self.feed.clone(),
                ..Default::default()
            };
        }
        Ok(self)
    }

    pub fn cached(&self) -> &[String] {
        &self.cache.entries
    }

    pub fn updated_at(&self) -> Option<i64> {
        (self.cache.updated > 0).then_some(self.cache.updated / 1000)
    }

    pub fn update_failed(&self) -> bool {
        self.cache.failed
    }

    pub(crate) fn preserve_fresher(&mut self, stored: &Self) {
        if self.feed == stored.feed
            && (stored.cache.attempted > self.cache.attempted
                || (stored.cache.attempted == self.cache.attempted
                    && (stored.cache.updated > self.cache.updated || stored.cache.failed)))
        {
            self.cache = stored.cache.clone();
        }
    }

    /// Fetch an explicit preview. Callers commit this draft only on Save.
    pub async fn refresh(mut self) -> Result<Self> {
        self = self.validated()?;
        let url = subscription(&self.feed)?;
        let started = chrono::Utc::now().timestamp_millis();
        let builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none());
        let builder = if local_host(&url) {
            builder.no_proxy()
        } else {
            builder
        };
        let client = builder.build().map_err(|_| "无法初始化列表请求")?;
        let mut response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|_| "无法下载 Tracker 列表，请检查网络或地址")?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(format!(
                "Tracker 列表返回 HTTP {}，请检查地址",
                response.status().as_u16()
            ));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_BODY as u64)
        {
            return Err("Tracker 列表超过 256 KiB".into());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "读取 Tracker 列表中断")?
        {
            if chunk.len() > MAX_BODY - body.len() {
                return Err("Tracker 列表超过 256 KiB".into());
            }
            body.extend_from_slice(&chunk);
        }
        let text = std::str::from_utf8(&body).map_err(|_| "Tracker 列表需要 UTF-8 文本")?;
        self.cache = Cache {
            source: self.feed.clone(),
            entries: parse_list(text, Some(&url))?,
            updated: chrono::Utc::now().timestamp_millis(),
            attempted: started,
            failed: false,
        };
        Ok(self)
    }

    #[cfg(feature = "bt")]
    pub(crate) fn extra(&self, original: &HashSet<String>) -> Vec<String> {
        let mut seen = original.clone();
        self.manual
            .iter()
            .chain(self.cached().iter().filter(|_| self.subscribe))
            .filter(|url| seen.insert((*url).clone()))
            .cloned()
            .collect()
    }

    #[cfg(feature = "bt")]
    pub(crate) fn due(&self, now: i64) -> bool {
        let wait = if self.cache.failed { BACKOFF } else { LEASE };
        self.subscribe
            && (self.cache.updated == 0
                || !(0..DAY).contains(&now.saturating_sub(self.cache.updated)))
            && (self.cache.attempted == 0
                || !(0..wait).contains(&now.saturating_sub(self.cache.attempted)))
    }

    #[cfg(feature = "bt")]
    pub(crate) fn fetching(&self, now: i64) -> bool {
        self.subscribe
            && !self.cache.failed
            && self.cache.attempted > self.cache.updated
            && (0..LEASE).contains(&now.saturating_sub(self.cache.attempted))
    }

    #[cfg(feature = "bt")]
    pub(crate) fn claim(&mut self, now: i64) {
        self.cache.attempted = now;
        self.cache.failed = false;
    }

    #[cfg(feature = "bt")]
    pub(crate) fn finish(&mut self, claim: &Self, refreshed: Result<Self>) {
        if !self.subscribe
            || self.feed != claim.feed
            || self.cache.attempted != claim.cache.attempted
        {
            return;
        }
        match refreshed {
            Ok(p) => self.cache = p.cache,
            Err(_) => self.cache.failed = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bounded_unique_supported_trackers_without_exposing_passkeys() {
        let list=manual_list("\u{feff}# comment\nHTTPS://Example.org:443/announce\r\nhttps://example.org/announce\n\nudp://tracker.example.org:6969/announce").unwrap();
        assert_eq!(
            list,
            [
                "https://example.org/announce",
                "udp://tracker.example.org:6969/announce"
            ]
        );
        for bad in [
            "http://user:secret@host/",
            "udp://host/announce",
            "udp://host:0",
            "wss://host/",
            "http:///",
            "https://a/b#secret",
            "http://a/\tsecret",
        ] {
            let reason = manual_list(&format!("# ok\n{bad}")).unwrap_err();
            assert!(reason.contains("第 2 行") && !reason.contains("secret"));
        }
        let list = (0..33)
            .map(|i| format!("http://example.org/{i}"))
            .collect::<Vec<_>>();
        assert!(manual_list(&list.join("\n")).is_err());
        assert!(manual_list(&"A".repeat(MAX_BODY + 1)).is_err());
        assert!(tracker(&format!("https://example.org/{}", "x".repeat(MAX_URL))).is_none());
    }

    #[test]
    fn subscription_rejects_downgrades_and_local_literals_from_remote_lists() {
        let remote = subscription("https://lists.example.org/trackers.txt").unwrap();
        for url in [
            "http://example.org/l",
            "file:///tmp/secret",
            "http://localhost.invalid/l",
            "https://user:secret@example.org/",
        ] {
            assert!(subscription(url).is_err());
        }
        for data in [
            "# Empty\n",
            "not a list",
            "udp://localhost:51",
            "https://[::ffff:127.0.0.1]/",
            "http://169.254.169.254/",
            "http://192.168.0.1:123",
            "http://[fe80::1]/",
            "udp://10.0.0.1:6969/",
        ] {
            assert!(parse_list(data, Some(&remote)).is_err(), "{data}");
        }
        assert!(parse_list("udp://tracker.example.org:6969/announce", Some(&remote)).is_ok());
        // 在线公共列表应自动跳过浏览器 WebTorrent 的 wss:// 行，保留其余有效条目
        assert_eq!(
            parse_list(
                "https://tracker.example.org/announce\nwss://tracker.openwebtorrent.com:443/announce\nudp://tracker.example.org:6969/announce\n",
                Some(&remote),
            )
            .unwrap(),
            [
                "https://tracker.example.org/announce",
                "udp://tracker.example.org:6969/announce"
            ]
        );
        let local = subscription("http://127.0.0.1:80/list").unwrap();
        assert!(parse_list("http://127.0.0.1:50100/announce", Some(&local)).is_ok());
    }

    #[cfg(feature = "bt")]
    #[test]
    fn cache_keeps_last_good_entries_after_failure_and_expires_by_source() {
        let url = "https://lists.example.org/trackers.txt";
        let start = DAY * 50;
        let mut settings = Discovery {
            subscribe: true,
            manual: vec!["https://a.example.org/".into()],
            feed: url.into(),
            cache: Cache {
                source: url.into(),
                attempted: start,
                updated: start,
                entries: vec![
                    "https://a.example.org/".into(),
                    "https://b.example.org/".into(),
                ],
                failed: false,
            },
            ..Default::default()
        }
        .validated()
        .unwrap();
        let original = HashSet::from(["https://a.example.org/".to_owned()]);
        assert_eq!(settings.extra(&original), ["https://b.example.org/"]);
        assert!(!settings.due(start + DAY - 1));
        assert!(settings.due(start + DAY));
        let previous = settings.clone();
        settings.claim(start + DAY);
        let claim = settings.clone();
        assert!(settings.fetching(start + DAY + 1));
        assert!(!settings.due(start + DAY + LEASE - 1));
        settings.finish(&claim, Err("offline".into()));
        assert!(settings.update_failed());
        assert_eq!(settings.cached(), previous.cached());
        assert_eq!(settings.updated_at(), previous.updated_at());
        assert!(!settings.due(start + DAY + BACKOFF - 1));
        assert!(settings.due(start + DAY + BACKOFF));
        settings.subscribe = false;
        assert!(settings.extra(&original).is_empty());
        assert!(!settings.due(start + DAY * 3));
        settings.feed = "https://other.example.org/list".into();
        settings.subscribe = true;
        let mut fresh = settings.validated().unwrap();
        fresh.finish(&claim, Ok(previous));
        assert!(fresh.cached().is_empty() && fresh.updated_at().is_none());
        assert!(fresh.due(start + DAY * 3));
    }

    #[cfg(feature = "bt")]
    #[test]
    fn protected_config_is_atomic_and_parallel_tasks_share_one_refresh() {
        use crate::{Settings, store::Db};
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().join("data");
        #[cfg(unix)]
        crate::platform::private_folder(&home).unwrap();
        #[cfg(windows)]
        std::fs::create_dir_all(&home).unwrap();
        let mut writer = Db::open(&home).unwrap();
        let worker = Db::open(&home).unwrap();
        assert!(writer.discovery().unwrap() == Discovery::default());
        let secret = "LOCAL-TEST-TOKEN";
        let p = Discovery {
            dht: Dht::Off,
            subscribe: true,
            local: true,
            manual: vec![format!("https://tracker.example.org/{secret}")],
            feed: format!("https://lists.example.org/{secret}"),
            ..Default::default()
        }
        .validated()
        .unwrap();
        writer
            .configure_all(Settings::default(), "direct", Some(p.clone()))
            .unwrap();
        assert!(worker.discovery().unwrap() == p);
        let mut invalid = p.clone();
        invalid.feed = "http://public.example.org/".into();
        assert!(
            writer
                .configure_all(
                    Settings {
                        global_kib: 66,
                        ..Default::default()
                    },
                    "",
                    Some(invalid)
                )
                .is_err()
        );
        assert_eq!(worker.settings().unwrap().global_kib, 0);
        assert_eq!(worker.proxy().unwrap(), "direct");
        let (claim, taken) = worker.claim_refresh(DAY * 3).unwrap();
        assert!(taken);
        assert!(!writer.claim_refresh(DAY * 3 + 1).unwrap().1);
        let mut user = p.clone();
        user.local = false;
        writer
            .configure_all(Settings::default(), "direct", Some(user))
            .unwrap();
        let after = worker
            .finish_refresh(&claim, Err("timeout".into()))
            .unwrap();
        assert!(!after.local && after.update_failed());
        writer.configure(Settings::default(), "").unwrap();
        assert!(worker.discovery().unwrap() == after);
        drop(writer);
        drop(worker);
        let db = Db::open(&home).unwrap();
        assert!(db.discovery().unwrap() == after);
        for item in std::fs::read_dir(&home).unwrap().flatten() {
            let data = std::fs::read(item.path()).unwrap();
            assert!(!data.windows(secret.len()).any(|w| w == secret.as_bytes()));
        }
    }
}
