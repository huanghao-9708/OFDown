//! Resolve magnet metadata without silently advertising an unknown info hash
//! to newly configured trackers. A session belongs to one job only.
use super::*;
use crate::discovery::{self, Dht, Discovery};

pub(super) struct Source {
    pub add: AddTorrent<'static>,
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
            add: AddTorrent::from_url(url.to_string()),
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
            add: AddTorrent::from_bytes(data),
            peers: Vec::new(),
            trackers,
            private,
        })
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

async fn session(
    folder: &Path,
    limits: &Limits,
    dht: bool,
    local: bool,
    extra: &[String],
) -> Result<Arc<Session>> {
    Session::new_with_opts(
        folder.to_owned(),
        SessionOptions {
            dht: dht.then(|| DhtSessionConfig {
                persistence: None,
                ..Default::default()
            }),
            disable_upload: true,
            disable_local_service_discovery: !local,
            persistence: None,
            peer_limit: Some(40),
            listen: None,
            trackers: extra.iter().filter_map(|t| Url::parse(t).ok()).collect(),
            ratelimits: librqbit::limits::LimitsConfig {
                download_bps: limits.peer_rate(),
                upload_bps: None,
            },
            ..Default::default()
        },
    )
    .await
    .map_err(|_| "无法初始化 BT 引擎".into())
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
    pub peers: Vec<SocketAddr>,
    pub extra: Vec<String>,
    pub stats: BtStats,
}

pub(super) async fn resolve(
    j: &mut Job,
    source: Source,
    db: &Db,
    limits: &Limits,
    notify: &dyn Fn(&Job),
) -> Result<Ready> {
    let Source {
        add,
        mut peers,
        trackers,
        private,
    } = source;
    let mut p = db.discovery()?;
    let confirmed = private.is_none() && j.public_magnet && !j.private_magnet;
    let early = private == Some(false) || confirmed;
    if early {
        p = update(db, j, notify, p).await?;
    }
    let fallback = trackers.is_empty() && peers.is_empty();
    let use_dht = !j.private_magnet && dht(p.dht, private, confirmed, fallback);
    let local = early && p.local;
    // librqbit ignores AddTorrentOptions.trackers for magnet URLs. Only an
    // explicitly confirmed public magnet gets session-level extras. Its
    // metadata is checked again before this session can start a transfer.
    let initial = if confirmed {
        p.extra(&trackers)
    } else {
        Vec::new()
    };
    if private.is_none() && fallback && !use_dht && !local && initial.is_empty() {
        if j.private_magnet {
            return Err("私有磁链缺少原始来源，请改用原始种子文件".into());
        }
        return Err("磁链缺少可用节点来源。请启用 DHT 或为公开磁链添加 Tracker".into());
    }
    j.strategy = if private.is_some() {
        "BT · 正在读取种子信息"
    } else if confirmed {
        "BT · 通过公开来源获取元数据"
    } else {
        "BT · 正在获取磁链元数据"
    }
    .into();
    notify(j);
    let mut client = session(&j.folder, limits, use_dht, local, &initial).await?;
    // A cancelled metadata request has no storage handles to flush.
    let guard = client.cancellation_token().clone().drop_guard();
    let list = metadata(&client, add, &peers, &j.folder).await?;
    let is_private = list.info.info().private;
    if is_private && private.is_none() {
        j.private_magnet = true;
        j.public_magnet = false;
        db.save(j)?;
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
    let actual_dht = dht(p.dht, Some(is_private), confirmed, fallback);
    let actual_local = !is_private && p.local;
    if actual_dht != use_dht || actual_local != local {
        // Once privacy is known a previously restricted magnet may opt in
        // to public-only DHT and passive local discovery.
        drop(guard);
        client = session(&j.folder, limits, actual_dht, actual_local, &[]).await?;
    } else {
        guard.disarm();
    }
    if !is_private {
        peers.extend(list.seen_peers.iter().copied());
    }
    peers.sort_unstable();
    peers.dedup();
    let extra = if is_private || confirmed {
        Vec::new()
    } else {
        p.extra(&trackers)
    };
    let stats = BtStats {
        private: is_private,
        dht: client.get_dht().is_some(),
        local_discovery: actual_local,
        original_trackers: trackers.len() as u32,
        extra_trackers: (initial.len() + extra.len()) as u32,
        update_failed: !is_private && p.subscribe && p.update_failed(),
        ..Default::default()
    };
    Ok(Ready {
        session: client,
        list,
        peers,
        extra,
        stats,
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
    .map_err(|_| "获取元数据超时，请检查磁链来源与 DHT 设置")?
    .map_err(|_| "种子文件无效或无法获取磁力链接元数据")?;
    let AddTorrentResponse::ListOnly(list) = result else {
        return Err("未获取到种子信息".into());
    };
    Ok(list)
}

pub(super) async fn preview(root: &Path, source: Source, public: bool) -> Result<ListOnlyResponse> {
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
        prefs.extra(&source.trackers)
    } else {
        Vec::new()
    };
    let fallback = source.trackers.is_empty() && source.peers.is_empty();
    let dht = magnet && dht(prefs.dht, None, public, fallback);
    let local = public && prefs.local;
    if magnet && fallback && !dht && !local && extra.is_empty() {
        return Err("磁链缺少可用节点来源，请检查 BT 设置".into());
    }
    let folder = std::env::temp_dir();
    let limits = Limits {
        global: crate::limits::Bucket::new(0),
        local: crate::limits::Bucket::new(0),
        bt_queue: None,
    };
    let client = session(&folder, &limits, dht, local, &extra).await?;
    let _cancel = client.cancellation_token().clone().drop_guard();
    let list = metadata(&client, source.add, &source.peers, &folder).await?;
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
}
