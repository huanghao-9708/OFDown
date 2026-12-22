//! Resolve magnet metadata without silently advertising an unknown info hash
//! to newly configured trackers. A session belongs to one job only.
use super::*;
use crate::{
    IpFilterSet,
    discovery::{self, Dht, Discovery},
};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};

/// 全球主流公共 DHT 引导节点，显著加快无缓存冷启动与公网磁链节点发现速度。
const DHT_BOOTSTRAP_NODES: &[&str] = &[
    "router.bittorrent.com:6881",
    "router.utorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "dht.libtorrent.org:25401",
    "dht.aelitis.com:6881",
];

static DHT_PERSIST_OWNERS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
static DHT_COPY_SEQ: AtomicU64 = AtomicU64::new(1);

/// 协调同一数据目录下多个并行 BT 会话安全共享持久化 DHT 路由表（`dht.json`）：
/// 同一时刻仅有一个主会话定期回写 `dht.json`，其他并行会话从热快照只读预热并自动清理副本。
pub(super) struct DhtCacheGuard {
    primary_root: Option<PathBuf>,
    temp_copy: Option<PathBuf>,
}

impl DhtCacheGuard {
    fn acquire(root: &Path) -> (Self, Option<librqbit::dht::DhtPersistenceConfig>) {
        if !root.is_dir() {
            return (
                Self {
                    primary_root: None,
                    temp_copy: None,
                },
                None,
            );
        }
        let key = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        let primary_file = key.join("dht.json");
        let mut owners = DHT_PERSIST_OWNERS
            .get_or_init(|| Mutex::new(HashSet::new()))
            .lock()
            .unwrap();
        if owners.insert(key.clone()) {
            return (
                Self {
                    primary_root: Some(key),
                    temp_copy: None,
                },
                Some(librqbit::dht::DhtPersistenceConfig {
                    dump_interval: Some(Duration::from_secs(20)),
                    config_filename: Some(primary_file),
                }),
            );
        }
        drop(owners);
        // 并行任务复用已有热路由表副本快速热启动，不与主写入者竞争同一临时文件。
        if primary_file.is_file() {
            let seq = DHT_COPY_SEQ.fetch_add(1, Ordering::Relaxed);
            let copy_path = key.join(format!("dht-warm-{}-{seq}.json", std::process::id()));
            if fs::copy(&primary_file, &copy_path).is_ok() {
                return (
                    Self {
                        primary_root: None,
                        temp_copy: Some(copy_path.clone()),
                    },
                    Some(librqbit::dht::DhtPersistenceConfig {
                        dump_interval: Some(Duration::from_secs(3600)),
                        config_filename: Some(copy_path),
                    }),
                );
            }
        }
        (
            Self {
                primary_root: None,
                temp_copy: None,
            },
            None,
        )
    }
}

impl Drop for DhtCacheGuard {
    fn drop(&mut self) {
        if let Some(root) = self.primary_root.take()
            && let Some(owners) = DHT_PERSIST_OWNERS.get()
            && let Ok(mut guard) = owners.lock()
        {
            guard.remove(&root);
        }
        if let Some(copy) = self.temp_copy.take() {
            let _ = fs::remove_file(copy);
        }
    }
}

#[derive(Clone)]
pub(crate) struct BtPolicy {
    pub peer_limit: usize,
    pub proxy_url: Option<String>,
    pub blocklist_url: Option<String>,
    pub ip_filter: IpFilterSet,
    pub filter_trackers: bool,
    pub socks5h: bool,
    pub upload_enabled: bool,
    pub listen_port: Option<u16>,
    pub seeding: crate::SeedingOptions,
}

impl Default for BtPolicy {
    fn default() -> Self {
        Self {
            peer_limit: 120,
            proxy_url: None,
            blocklist_url: None,
            ip_filter: IpFilterSet::default(),
            filter_trackers: false,
            socks5h: false,
            upload_enabled: false,
            listen_port: None,
            seeding: crate::SeedingOptions::default(),
        }
    }
}

impl BtPolicy {
    pub fn from_root(root: &Path, active_bt: usize) -> Result<Self> {
        if !root.join("tasks.sqlite3").is_file() {
            return Ok(Self::default());
        }
        let db = Db::open(root)?;
        let settings = db.settings()?;
        let creds = db.credentials()?;
        Self::from_parts(root, &settings.network, &creds, active_bt)
    }

    pub fn from_parts(
        root: &Path,
        net: &crate::NetworkOptions,
        creds: &crate::ProxyCredentials,
        active_bt: usize,
    ) -> Result<Self> {
        let proxy_url = net.bt_proxy_url(creds)?;
        let (blocklist_url, ip_filter) = crate::network::compile_blocklist(root, net)?;
        Ok(Self {
            peer_limit: net.effective_bt_peer_limit(active_bt),
            proxy_url,
            blocklist_url,
            ip_filter,
            filter_trackers: net.ip_filter_enabled && net.ip_filter_trackers,
            socks5h: net.bt_proxy == crate::BtProxyMode::Socks5h,
            upload_enabled: false,
            listen_port: None,
            seeding: crate::SeedingOptions::default(),
        })
    }

    pub fn with_seeding(
        mut self,
        seeding: &crate::SeedingOptions,
        upload_enabled: bool,
        last_listen_port: Option<u16>,
    ) -> Self {
        let proxied = self.proxy_url.is_some();
        let active = seeding.enabled && upload_enabled;
        self.upload_enabled = active;
        self.listen_port = seeding.effective_listen_port(proxied, active, last_listen_port);
        self.seeding = seeding.clone();
        self
    }

    pub async fn allows_tracker(&self, raw: &str) -> bool {
        if self.proxy_url.is_some() && raw.starts_with("udp://") {
            return false;
        }
        if !self.filter_trackers || self.ip_filter.is_empty() {
            return true;
        }
        if self.ip_filter.matches_host_literal(raw) {
            return false;
        }
        if self.socks5h {
            return true;
        }
        if let Ok(url) = Url::parse(raw)
            && let Some(host) = url.host_str()
            && !host.ends_with(".invalid")
            && !host.ends_with(".local")
        {
            let clean = host.trim_matches(['[', ']']);
            let port = url.port_or_known_default().unwrap_or(80);
            if let Ok(Ok(addrs)) = tokio::time::timeout(
                Duration::from_millis(1200),
                tokio::net::lookup_host((clean, port)),
            )
            .await
            {
                for addr in addrs {
                    if self.ip_filter.matches(addr.ip()) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

fn skip_bencode(data: &[u8], pos: usize) -> Option<usize> {
    match *data.get(pos)? {
        b'i' => {
            let end = data[pos + 1..].iter().position(|&b| b == b'e')?;
            Some(pos + 1 + end + 1)
        }
        b'l' | b'd' => {
            let mut cur = pos + 1;
            while *data.get(cur)? != b'e' {
                cur = skip_bencode(data, cur)?;
            }
            Some(cur + 1)
        }
        b'0'..=b'9' => {
            let colon = data[pos..].iter().position(|&b| b == b':')?;
            let len: usize = std::str::from_utf8(&data[pos..pos + colon])
                .ok()?
                .parse()
                .ok()?;
            let end = pos + colon + 1 + len;
            (end <= data.len()).then_some(end)
        }
        _ => None,
    }
}

fn bencode_str(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(s.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(s);
}

/// 保留原始 info 字典字节（确保 info_hash 绝对不变），仅替换或清除其中的 Tracker 列表。
pub(super) fn rewrite_torrent_trackers(bytes: &[u8], allowed: &[String]) -> Result<Vec<u8>> {
    if !bytes.starts_with(b"d") {
        return Err("种子文件结构无效".into());
    }
    let mut entries: Vec<(&[u8], &[u8])> = Vec::new();
    let mut cur = 1usize;
    while cur < bytes.len() && bytes[cur] != b'e' {
        let key_end = skip_bencode(bytes, cur).ok_or("种子字典键无效")?;
        let colon = bytes[cur..key_end]
            .iter()
            .position(|&b| b == b':')
            .ok_or("种子键格式无效")?;
        let key = &bytes[cur + colon + 1..key_end];
        let val_end = skip_bencode(bytes, key_end).ok_or("种子字典值无效")?;
        if key != b"announce" && key != b"announce-list" && key != b"url-list" {
            entries.push((key, &bytes[key_end..val_end]));
        }
        cur = val_end;
    }
    let mut announce_val = Vec::new();
    let mut announce_list_val = Vec::new();
    if let Some(first) = allowed.first() {
        bencode_str(&mut announce_val, first.as_bytes());
        entries.push((b"announce", &announce_val));
        announce_list_val.push(b'l');
        for item in allowed {
            announce_list_val.push(b'l');
            bencode_str(&mut announce_list_val, item.as_bytes());
            announce_list_val.push(b'e');
        }
        announce_list_val.push(b'e');
        entries.push((b"announce-list", &announce_list_val));
    }
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = Vec::with_capacity(bytes.len());
    out.push(b'd');
    for (k, v) in entries {
        bencode_str(&mut out, k);
        out.extend_from_slice(v);
    }
    out.push(b'e');
    Ok(out)
}

pub(super) struct Source {
    pub magnet_url: Option<Url>,
    pub raw_torrent: Option<Vec<u8>>,
    pub peers: Vec<SocketAddr>,
    pub trackers: HashSet<String>,
    /// None until the magnet's authenticated info dictionary is available.
    pub private: Option<bool>,
}

impl Source {
    pub fn magnet(mut url: Url) -> Self {
        let mut peers = Vec::new();
        let mut trackers = HashSet::new();
        // Discard malformed tr parameters both for the DHT decision and for
        // the metadata resolver. The encrypted original URL remains untouched.
        let pairs = url
            .query_pairs()
            .filter_map(|(key, value)| match key.as_ref() {
                "x.pe" => {
                    if peers.len() < 32
                        && let Ok(addr) = value.parse::<SocketAddr>()
                        && addr.port() != 0
                    {
                        peers.push(addr);
                    }
                    None
                }
                "tr" => {
                    let tr = discovery::tracker(&value)?;
                    trackers.insert(tr.clone()).then(|| (key.into_owned(), tr))
                }
                _ => Some((key.into_owned(), value.into_owned())),
            })
            .collect::<Vec<_>>();
        url.query_pairs_mut().clear().extend_pairs(pairs);
        Self {
            magnet_url: Some(url),
            raw_torrent: None,
            peers,
            trackers,
            private: None,
        }
    }

    pub fn torrent(data: Vec<u8>) -> Result<Self> {
        let meta = librqbit::torrent_from_bytes(&data).map_err(|_| "种子文件格式无效")?;
        let trackers = meta
            .iter_announce()
            .filter_map(|url| discovery::tracker(std::str::from_utf8(url.as_ref()).ok()?))
            .collect();
        let private = Some(meta.info.data.private);
        Ok(Self {
            magnet_url: None,
            raw_torrent: Some(data),
            peers: Vec::new(),
            trackers,
            private,
        })
    }

    async fn filtered_trackers(&self, policy: &BtPolicy) -> Vec<String> {
        let mut kept = Vec::new();
        for tr in &self.trackers {
            if policy.allows_tracker(tr).await {
                kept.push(tr.clone());
            }
        }
        kept.sort();
        kept
    }

    async fn to_add(&self, policy: &BtPolicy) -> Result<(AddTorrent<'static>, Vec<String>)> {
        let kept = self.filtered_trackers(policy).await;
        let needs_rewrite = kept.len() != self.trackers.len() || policy.proxy_url.is_some();
        if let Some(url) = &self.magnet_url {
            if !needs_rewrite {
                return Ok((AddTorrent::from_url(url.to_string()), kept));
            }
            let mut clean = url.clone();
            let kept_set: HashSet<&str> = kept.iter().map(String::as_str).collect();
            let pairs: Vec<(String, String)> = clean
                .query_pairs()
                .filter(|(k, v)| k != "tr" || kept_set.contains(v.as_ref()))
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            clean.query_pairs_mut().clear().extend_pairs(pairs);
            return Ok((AddTorrent::from_url(clean.to_string()), kept));
        }
        let raw = self.raw_torrent.as_ref().ok_or("缺少种子数据")?;
        if !needs_rewrite {
            return Ok((AddTorrent::from_bytes(raw.clone()), kept));
        }
        let stripped = rewrite_torrent_trackers(raw, &kept)?;
        Ok((AddTorrent::from_bytes(stripped), kept))
    }
}

fn dht(mode: Dht, private: Option<bool>, confirmed: bool, fallback: bool) -> bool {
    if private == Some(true) {
        return false;
    }
    match mode {
        Dht::Off => false,
        Dht::Auto => fallback,
        Dht::Public => fallback || confirmed || private == Some(false),
    }
}

#[allow(clippy::too_many_arguments)]
async fn session(
    root: &Path,
    folder: &Path,
    limits: &Limits,
    dht: bool,
    local: bool,
    extra: &[String],
    policy: &BtPolicy,
    upload_active: bool,
    listen_port: Option<u16>,
) -> Result<(Arc<Session>, Option<DhtCacheGuard>)> {
    let force_proxied = policy.proxy_url.is_some();
    // 启用 BT 代理时强制禁用直连监听与 uTP（UDP），防止本机真实 IP 泄露；
    // 非代理模式下启用 TCP + uTP 双协议套接字以支持 uTP 出站穿透与入站连接，始终禁用 UPnP。
    let listen = if force_proxied {
        None
    } else {
        let bind_port = if upload_active {
            listen_port.unwrap_or(0)
        } else {
            0
        };
        Some(librqbit::ListenerOptions {
            mode: librqbit::ListenerMode::TcpAndUtp,
            listen_addr: SocketAddr::from(([0, 0, 0, 0], bind_port)),
            enable_upnp_port_forwarding: false,
            ..Default::default()
        })
    };
    let (dht_guard, dht_config) = if !force_proxied && dht {
        let (guard, persistence) = DhtCacheGuard::acquire(root);
        let cfg = DhtSessionConfig {
            bootstrap_addrs: Some(
                DHT_BOOTSTRAP_NODES
                    .iter()
                    .map(|addr| (*addr).to_owned())
                    .collect(),
            ),
            // 始终由系统分配空闲 UDP 端口，避免多任务并行共享 dht.json 时发生端口冲突。
            port: Some(0),
            persistence,
        };
        (Some(guard), Some(cfg))
    } else {
        (None, None)
    };
    let created = Session::new_with_opts(
        folder.to_owned(),
        SessionOptions {
            dht: dht_config,
            disable_upload: !upload_active,
            disable_local_service_discovery: force_proxied || !local,
            persistence: None,
            peer_limit: Some(policy.peer_limit),
            listen,
            blocklist_url: policy.blocklist_url.clone(),
            connect: policy
                .proxy_url
                .clone()
                .map(|url| librqbit::ConnectionOptions {
                    proxy_url: Some(url),
                    enable_tcp: true,
                    peer_opts: None,
                }),
            trackers: extra.iter().filter_map(|t| Url::parse(t).ok()).collect(),
            ratelimits: librqbit::limits::LimitsConfig {
                download_bps: limits.peer_rate(),
                upload_bps: upload_active.then(|| limits.peer_upload_rate()).flatten(),
            },
            ..Default::default()
        },
    )
    .await
    .map_err(|_| "无法初始化 BT 引擎（请检查监听端口占用、BT 代理或 IP 过滤配置）".to_owned())?;
    Ok((created, dht_guard))
}

async fn update(
    db: &Db,
    j: &mut Job,
    notify: &dyn Fn(&Job),
    mut p: Discovery,
) -> Result<Discovery> {
    let now = || chrono::Utc::now().timestamp_millis();
    if !p.due(now()) && !p.fetching(now()) {
        return Ok(p);
    }
    j.strategy = "BT · 正在更新 Tracker 列表".into();
    notify(j);
    // Wait only for another task's first fetch. A usable cache need not wait.
    let started = Instant::now();
    loop {
        let (current, claimed) = db.claim_refresh(now())?;
        if claimed {
            let result = current.clone().refresh().await;
            return db.finish_refresh(&current, result);
        }
        p = current;
        if !p.fetching(now())
            || !p.cached().is_empty()
            || started.elapsed() >= Duration::from_secs(10)
        {
            return Ok(p);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub(super) struct Ready {
    pub session: Arc<Session>,
    pub list: ListOnlyResponse,
    pub transfer_bytes: bytes::Bytes,
    pub peers: Vec<SocketAddr>,
    pub extra: Vec<String>,
    pub stats: BtStats,
    pub _dht_guard: Option<DhtCacheGuard>,
}

pub(super) struct SeedReady {
    pub session: Arc<Session>,
    pub transfer_bytes: bytes::Bytes,
    pub extra: Vec<String>,
    pub stats: BtStats,
    pub _dht_guard: Option<DhtCacheGuard>,
}

pub(super) async fn seed_session(
    j: &mut Job,
    raw_torrent: &[u8],
    db: &Db,
    limits: &Limits,
    policy: &BtPolicy,
    notify: &dyn Fn(&Job),
) -> Result<SeedReady> {
    if !policy.upload_enabled
        || !j.allow_upload
        || limits
            .upload_allowed
            .as_ref()
            .is_some_and(|rx| !*rx.borrow())
    {
        return Err("尚未授予全局或当前任务做种上传权限".into());
    }
    let source = Source::torrent(raw_torrent.to_vec())?;
    let is_private = source.private.unwrap_or(false);
    let proxied = policy.proxy_url.is_some();
    let kept_original = source.filtered_trackers(policy).await;
    let mut p = db.discovery()?;
    let extra = if is_private {
        Vec::new()
    } else {
        p = update(db, j, notify, p).await?;
        filter_extras(&p, &source.trackers, policy).await
    };
    let use_dht = !proxied && !is_private && p.dht != discovery::Dht::Off;
    let use_local = !proxied && !is_private && p.local;

    let mut allowed = kept_original.clone();
    allowed.extend(extra.iter().cloned());
    if proxied && allowed.is_empty() {
        return Err("已启用 BT 代理，做种任务缺少可用的 HTTP(S) Tracker".into());
    }
    let transfer_bytes = if proxied || (policy.filter_trackers && !policy.ip_filter.is_empty()) {
        bytes::Bytes::from(rewrite_torrent_trackers(raw_torrent, &allowed)?)
    } else {
        bytes::Bytes::from(raw_torrent.to_vec())
    };
    let (client, dht_guard) = session(
        db.root(),
        &j.folder,
        limits,
        use_dht,
        use_local,
        &[],
        policy,
        true,
        policy.listen_port,
    )
    .await?;
    let actual_port = if policy.listen_port.is_some() {
        client.listen_addr().map(|a| a.port())
    } else {
        None
    };
    if let Some(port) = actual_port {
        j.last_listen_port = Some(port);
    }
    let stats = BtStats {
        private: is_private,
        dht: client.get_dht().is_some(),
        local_discovery: use_local,
        original_trackers: kept_original.len() as u32,
        extra_trackers: extra.len() as u32,
        update_failed: !is_private && p.subscribe && p.update_failed(),
        proxied,
        upload_enabled: true,
        listen_port: actual_port,
        uploaded_bytes: j.uploaded_bytes,
        ..Default::default()
    };
    Ok(SeedReady {
        session: client,
        transfer_bytes,
        extra,
        stats,
        _dht_guard: dht_guard,
    })
}

async fn filter_extras(
    p: &Discovery,
    trackers: &HashSet<String>,
    policy: &BtPolicy,
) -> Vec<String> {
    let mut out = Vec::new();
    for tr in p.extra(trackers) {
        if policy.allows_tracker(&tr).await {
            out.push(tr);
        }
    }
    out
}

pub(super) async fn resolve(
    j: &mut Job,
    source: Source,
    db: &Db,
    limits: &Limits,
    policy: &BtPolicy,
    notify: &dyn Fn(&Job),
) -> Result<Ready> {
    let mut p = db.discovery()?;
    let confirmed = source.private.is_none() && j.public_magnet && !j.private_magnet;
    let early = source.private == Some(false) || confirmed;
    if early {
        p = update(db, j, notify, p).await?;
    }
    let (add, kept_original) = source.to_add(policy).await?;
    let mut peers = source.peers.clone();
    let proxied = policy.proxy_url.is_some();
    let fallback = kept_original.is_empty() && peers.is_empty();
    let use_dht = !proxied && !j.private_magnet && dht(p.dht, source.private, confirmed, fallback);
    let local = !proxied && early && p.local;
    let initial = if confirmed {
        filter_extras(&p, &source.trackers, policy).await
    } else {
        Vec::new()
    };
    if source.private.is_none() && fallback && !use_dht && !local && initial.is_empty() {
        if proxied {
            return Err("已启用 BT 代理（已禁用直连 UDP Tracker、DHT 与局域网发现），当前磁链缺少可用的 HTTP(S) Tracker 或节点".into());
        }
        if j.private_magnet {
            return Err("私有磁链缺少原始来源，请改用原始种子文件".into());
        }
        return Err("磁链缺少可用节点来源。请启用 DHT 或为公开磁链添加 Tracker".into());
    }
    if source.private.is_some() && proxied && fallback && initial.is_empty() {
        return Err("已启用 BT 代理（已禁用直连 UDP Tracker、DHT 与局域网发现），当前种子缺少可用的 HTTP(S) Tracker".into());
    }
    j.strategy = if source.private.is_some() {
        "BT · 正在读取种子信息"
    } else if confirmed {
        "BT · 通过公开来源获取元数据"
    } else {
        "BT · 正在获取磁链元数据"
    }
    .into();
    notify(j);
    let (mut client, mut dht_guard) = session(
        db.root(),
        &j.folder,
        limits,
        use_dht,
        local,
        &initial,
        policy,
        false,
        None,
    )
    .await?;
    // A cancelled metadata request has no storage handles to flush.
    let guard = client.cancellation_token().clone().drop_guard();
    let list = metadata(&client, add, &peers, &j.folder).await?;
    let is_private = list.info.info().private;
    if is_private && source.private.is_none() {
        j.private_magnet = true;
        j.public_magnet = false;
        db.save_progress(j)?;
    }
    if confirmed && is_private {
        return Err("元数据显示这是私有种子，已停止。请使用原始种子文件重新添加".into());
    }
    if !j.resource.is_empty() && j.resource != list.info_hash.as_string() {
        return Err("种子信息哈希已变化，已保留原进度".into());
    }
    if !is_private && !early {
        p = update(db, j, notify, p).await?;
    }
    let actual_dht = !proxied && dht(p.dht, Some(is_private), confirmed, fallback);
    let actual_local = !proxied && !is_private && p.local;
    let upload_now = policy.upload_enabled
        && j.allow_upload
        && limits.upload_allowed.as_ref().is_none_or(|rx| *rx.borrow());
    let mut rebuilt = false;
    if actual_dht != use_dht || actual_local != local || upload_now {
        // 确定隐私标记后按策略切换正式传输会话（默认禁用上传，仅明确授权时开启边下边传与可选监听）
        drop(guard);
        drop(dht_guard);
        let (next_client, next_dht_guard) = session(
            db.root(),
            &j.folder,
            limits,
            actual_dht,
            actual_local,
            &[],
            policy,
            upload_now,
            upload_now.then_some(policy.listen_port).flatten(),
        )
        .await?;
        client = next_client;
        dht_guard = next_dht_guard;
        rebuilt = true;
    } else {
        guard.disarm();
    }
    if !is_private {
        peers.extend(list.seen_peers.iter().copied());
    }
    peers.sort_unstable();
    peers.dedup();
    let extra = if is_private || (confirmed && !rebuilt) {
        Vec::new()
    } else {
        filter_extras(&p, &source.trackers, policy).await
    };
    let transfer_bytes = if proxied || (policy.filter_trackers && !policy.ip_filter.is_empty()) {
        // 从元数据构建的合法追踪器列表仅包含经过代理与 IP 过滤规则校验的 Tracker。
        let mut allowed_for_transfer = kept_original.clone();
        if !is_private {
            allowed_for_transfer.extend(extra.iter().cloned());
        }
        if proxied && allowed_for_transfer.is_empty() && peers.is_empty() {
            return Err("已启用 BT 代理（已禁用直连 UDP Tracker、DHT 与局域网发现），此资源缺少可用的 HTTP(S) Tracker".into());
        }
        bytes::Bytes::from(rewrite_torrent_trackers(
            &list.torrent_bytes,
            &allowed_for_transfer,
        )?)
    } else {
        list.torrent_bytes.clone()
    };
    let actual_port = if upload_now && policy.listen_port.is_some() {
        client.listen_addr().map(|a| a.port())
    } else {
        None
    };
    if let Some(port) = actual_port {
        j.last_listen_port = Some(port);
    }
    let stats = BtStats {
        private: is_private,
        dht: client.get_dht().is_some(),
        local_discovery: actual_local,
        original_trackers: kept_original.len() as u32,
        extra_trackers: if rebuilt {
            extra.len() as u32
        } else {
            (initial.len() + extra.len()) as u32
        },
        update_failed: !is_private && p.subscribe && p.update_failed(),
        proxied,
        upload_enabled: upload_now,
        listen_port: actual_port,
        uploaded_bytes: j.uploaded_bytes,
        ..Default::default()
    };
    Ok(Ready {
        session: client,
        list,
        transfer_bytes,
        peers,
        extra,
        stats,
        _dht_guard: dht_guard,
    })
}

async fn metadata(
    client: &Arc<Session>,
    add: AddTorrent<'static>,
    peers: &[SocketAddr],
    folder: &Path,
) -> Result<ListOnlyResponse> {
    let result = timeout(
        Duration::from_secs(90),
        client.add_torrent(
            add,
            Some(AddTorrentOptions {
                list_only: true,
                initial_peers: Some(peers.to_vec()),
                output_folder: Some(folder.to_string_lossy().into_owned()),
                ..Default::default()
            }),
        ),
    )
    .await
    .map_err(|_| "获取元数据超时，请检查磁链来源与网络设置")?
    .map_err(|_| "种子文件无效或无法获取磁力链接元数据")?;
    let AddTorrentResponse::ListOnly(list) = result else {
        return Err("未获取到种子信息".into());
    };
    Ok(list)
}

pub(super) async fn preview(root: &Path, source: Source, public: bool) -> Result<ListOnlyResponse> {
    let policy = BtPolicy::from_root(root, 1)?;
    let proxied = policy.proxy_url.is_some();
    let magnet = source.private.is_none();
    let mut prefs = if magnet && root.join("tasks.sqlite3").is_file() {
        Db::open(root)?.discovery()?
    } else {
        Discovery::default()
    };
    if public
        && prefs.due(chrono::Utc::now().timestamp_millis())
        && let Ok(updated) = prefs.clone().refresh().await
    {
        prefs = updated;
    }
    let extra = if public {
        filter_extras(&prefs, &source.trackers, &policy).await
    } else {
        Vec::new()
    };
    let (add, kept_original) = source.to_add(&policy).await?;
    let fallback = kept_original.is_empty() && source.peers.is_empty();
    let dht = !proxied && magnet && dht(prefs.dht, None, public, fallback);
    let local = !proxied && public && prefs.local;
    if magnet && fallback && !dht && !local && extra.is_empty() {
        if proxied {
            return Err("已启用 BT 代理（已禁用直连 UDP Tracker、DHT 与局域网发现），该磁链缺少可用的 HTTP(S) Tracker".into());
        }
        return Err("磁链缺少可用节点来源，请检查 BT 设置".into());
    }
    let folder = std::env::temp_dir();
    let limits = Limits {
        global: crate::limits::Bucket::new(0),
        local: crate::limits::Bucket::new(0),
        upload_global: crate::limits::Bucket::new(0),
        upload_local: crate::limits::Bucket::new(0),
        bt_queue: None,
        bt_policy: Some(policy.clone()),
        upload_allowed: None,
        logger: None,
    };
    let (client, _dht_guard) = session(
        root, &folder, &limits, dht, local, &extra, &policy, false, None,
    )
    .await?;
    let _cancel = client.cancellation_token().clone().drop_guard();
    let list = metadata(&client, add, &source.peers, &folder).await?;
    if public && list.info.info().private {
        return Err("元数据显示这是私有种子，请使用原始种子文件".into());
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_usable_originals_affect_automatic_discovery() {
        let magnet = |params: &str| {
            Source::magnet(
                Url::parse(&format!(
                    "magnet:?xt=urn:btih:0011223344556677889900112233445566778899&{params}"
                ))
                .unwrap(),
            )
        };
        let invalid = magnet("tr=&tr=garbage&tr=udp://missing-port&x.pe=127.0.0.1:0");
        assert!(invalid.peers.is_empty() && invalid.trackers.is_empty());
        let valid =
            magnet("tr=http%3A%2F%2Fexample.org%2Fa&tr=http://example.org/a&x.pe=127.0.0.1:3000");
        assert_eq!((valid.trackers.len(), valid.peers.len()), (1, 1));
        assert!(dht(Dht::Auto, None, false, true));
        assert!(!dht(Dht::Auto, Some(false), false, false));
        assert!(!dht(Dht::Public, None, false, false));
        assert!(dht(Dht::Public, None, true, false));
        assert!(dht(Dht::Public, Some(false), false, false));
        for mode in [Dht::Public, Dht::Auto, Dht::Off] {
            assert!(!dht(mode, Some(true), true, true));
        }
        assert!(!dht(Dht::Off, None, true, true));
    }

    #[tokio::test]
    async fn proxy_strips_udp_trackers_without_changing_info_hash() {
        let sample_info =
            b"d6:lengthi123e4:name4:demo12:piece lengthi65536e6:pieces20:01234567890123456789e";
        let raw_torrent = [
            b"d8:announce28:udp://tracker.example:6969/a13:announce-listll28:udp://tracker.example:6969/ael27:https://ok.example/announceee4:info".as_slice(),
            sample_info.as_slice(),
            b"e".as_slice(),
        ]
        .concat();
        let orig = librqbit::torrent_from_bytes(&raw_torrent).unwrap();
        let stripped =
            rewrite_torrent_trackers(&raw_torrent, &["https://ok.example/announce".into()])
                .unwrap();
        let after = librqbit::torrent_from_bytes(&stripped).unwrap();
        assert_eq!(orig.info_hash, after.info_hash);
        let urls: Vec<_> = after
            .iter_announce()
            .filter_map(|u| std::str::from_utf8(u.as_ref()).ok().map(str::to_owned))
            .collect();
        assert_eq!(urls, vec!["https://ok.example/announce"]);

        let policy = BtPolicy {
            proxy_url: Some("socks5h://127.0.0.1:1080".into()),
            ..Default::default()
        };
        assert!(!policy.allows_tracker("udp://tracker.example:6969/a").await);
        assert!(policy.allows_tracker("https://ok.example/announce").await);
    }

    #[test]
    fn dht_cache_guard_prevents_concurrent_write_collision_and_cleans_warm_copy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let primary_path = root.join("dht.json");
        fs::write(&primary_path, b"{}").unwrap();

        let (g1, p1) = DhtCacheGuard::acquire(root);
        let p1_path = p1.unwrap().config_filename.unwrap();
        assert_eq!(p1_path, std::path::absolute(&primary_path).unwrap());

        let (g2, p2) = DhtCacheGuard::acquire(root);
        let p2_path = p2.unwrap().config_filename.unwrap();
        assert_ne!(p2_path, p1_path);
        assert!(p2_path.is_file());

        drop(g2);
        assert!(!p2_path.exists());
        drop(g1);

        // 主租约释放后，新会话可重新获得 dht.json 的持久化写权
        let (_g3, p3) = DhtCacheGuard::acquire(root);
        assert_eq!(
            p3.unwrap().config_filename.unwrap(),
            std::path::absolute(&primary_path).unwrap()
        );
    }
}
