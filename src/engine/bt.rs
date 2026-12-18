//! Lazy BitTorrent v1. Each job has an isolated, download-only session.
//! The torrent's filenames are never passed to a filesystem storage backend.
use super::*;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, ListOnlyResponse, Session,
    SessionOptions, TorrentStatsState, storage::StorageFactoryExt,
};
use std::{
    collections::HashSet,
    net::SocketAddr,
    path::Component,
    sync::{Arc, RwLock},
};
use tokio::time::{sleep_until, timeout, timeout_at};
pub(crate) mod metrics;
mod selection;
pub(crate) mod sources;
mod storage;
mod tree;

const TORRENT_MAX: u64 = 16 * 1024 * 1024;

struct Entry {
    index: usize,
    name: PathBuf,
    start: u64,
    len: u64,
    pad: bool,
}
struct Layout {
    entries: Vec<Entry>,
    total: u64,
    piece_len: u32,
    hashes: bytes::Bytes,
}

fn layout(list: &ListOnlyResponse) -> Result<Layout> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for (index, item) in list.info.iter_file_details_ext().enumerate() {
        let attr = item.details.attrs();
        let name = item.details.filename.to_pathbuf();
        if attr.symlink
            || item.details.symlink_path.is_some()
            || name.as_os_str().is_empty()
            || name.components().count() > 64
            || name
                .components()
                .any(|c| !matches!(c,Component::Normal(n) if n.to_str().is_some_and(valid_name)))
            || (!attr.padding && !seen.insert(name.to_string_lossy().to_lowercase()))
        {
            return Err("种子中包含无效、冲突或不安全的文件路径".into());
        }
        if entries.len() >= 20000 {
            return Err("单个种子最多包含 20000 个文件".into());
        }
        if item.offset != total {
            return Err("种子文件偏移异常".into());
        }
        entries.push(Entry {
            index,
            name,
            start: total,
            len: item.details.len,
            pad: attr.padding,
        });
        total = total.checked_add(item.details.len).ok_or("种子大小溢出")?;
    }
    let info = list.info.info();
    let piece_len = info.piece_length;
    let hashes = info.pieces.0.clone();
    if entries.iter().filter(|entry| !entry.pad).any(|entry| {
        entry.name.ancestors().skip(1).any(|parent| {
            !parent.as_os_str().is_empty()
                && seen.contains(&parent.to_string_lossy().to_lowercase())
        })
    }) {
        return Err("种子中存在同名文件和目录".into());
    }
    if total == 0
        || seen.is_empty()
        || piece_len == 0
        || total.div_ceil(u64::from(piece_len)).checked_mul(20) != Some(hashes.len() as u64)
    {
        return Err("种子大小或分块信息无效".into());
    }
    Ok(Layout {
        entries,
        total,
        piece_len,
        hashes,
    })
}

fn input(protocol: Protocol, url: Url) -> Result<sources::Source> {
    if protocol == Protocol::Magnet {
        return Ok(sources::Source::magnet(url));
    }
    sources::Source::torrent(read_torrent(&url)?)
}

fn read_torrent(url: &Url) -> Result<Vec<u8>> {
    let path = url.to_file_path().map_err(|_| "需要本机 .torrent 文件")?;
    if !path.is_file() {
        return Err("找不到种子文件，请检查路径".into());
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .map_err(io)?
        .take(TORRENT_MAX + 1)
        .read_to_end(&mut data)
        .map_err(io)?;
    if data.is_empty() || data.len() as u64 > TORRENT_MAX {
        return Err("种子文件为空或超过 16 MiB".into());
    }
    Ok(data)
}

pub(crate) fn archive_input(job: &Job, to: &Path) -> Result<()> {
    let url = Url::parse(&job.url()?).map_err(|_| "无法识别种子来源")?;
    let data = read_torrent(&url)?;
    let meta = librqbit::torrent_from_bytes(&data).map_err(|_| "种子文件格式无效")?;
    if !job.resource.is_empty()
        && !job
            .resource
            .eq_ignore_ascii_case(&meta.info_hash.as_string())
    {
        return Err("种子内容已变化，副本未生成".into());
    }
    destinations::archive_torrent(to, &job.id, &data)
}

pub(crate) async fn preview(root: &Path, raw: &str, public: bool) -> Result<BtPreview> {
    let (protocol, url) = parse_source(raw)?;
    if !protocol.p2p() || (public && protocol != Protocol::Magnet) {
        return Err("请选择 BT 种子或磁力链接".into());
    }
    let source = input(protocol, url)?;
    let list = sources::preview(root, source, public).await?;
    let plan = layout(&list)?;
    Ok(BtPreview {
        info_hash: list.info_hash.as_string(),
        name: list
            .info
            .name()
            .filter(|name| valid_name(name))
            .map(|s| s.into_owned())
            .unwrap_or_else(|| suggested_name(raw)),
        files: plan
            .entries
            .iter()
            .filter(|entry| !entry.pad)
            .map(|entry| BtFile {
                index: entry.index,
                path: entry
                    .name
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/"),
                bytes: entry.len,
            })
            .collect(),
    })
}

struct Transfer<'a> {
    db: &'a Db,
    limits: &'a Limits,
    notify: &'a dyn Fn(&Job),
    ready: &'a sources::Ready,
    file: Arc<RwLock<Option<fs::File>>>,
}
impl Transfer<'_> {
    async fn download(
        &self,
        j: &mut Job,
        plan: &Layout,
        selected: &selection::Selection,
    ) -> Result<()> {
        let sources::Ready {
            list,
            transfer_bytes,
            peers,
            session,
            extra,
            stats,
        } = self.ready;
        let folder = j.folder.to_string_lossy().into_owned();
        let id = list.info_hash.as_string();
        j.resource = id.clone();
        let selected_count = plan.entries.iter().filter(|e| selected.includes(e)).count();
        j.directory = match j.content_layout {
            TorrentContentLayout::Original => plan.entries.len() != 1 || selected.partial(),
            TorrentContentLayout::Subfolder => true,
            TorrentContentLayout::NoSubfolder => selected_count != 1,
        };
        let only_selected = (selected_count == 1)
            .then(|| plan.entries.iter().find(|entry| selected.includes(entry)))
            .flatten();
        if j.automatic_name {
            let suggested = if j.directory {
                let raw = list.info.name().map(|s| s.into_owned());
                if j.content_layout == TorrentContentLayout::Subfolder && plan.entries.len() == 1 {
                    raw.map(|name| {
                        Path::new(&name)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .filter(|s| !s.is_empty() && valid_name(s))
                            .unwrap_or(&name)
                            .to_owned()
                    })
                } else {
                    raw
                }
            } else {
                only_selected
                    .unwrap_or(&plan.entries[0])
                    .name
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            };
            if let Some(name) =
                suggested.filter(|n| valid_name(n) && n.encode_utf16().count() <= 240)
            {
                j.name = candidate(&j.folder, &name, |_| false)?;
            }
        }
        let old_size = self
            .file
            .read()
            .unwrap()
            .as_ref()
            .unwrap()
            .metadata()
            .map_err(io)?
            .len();
        let required = selected
            .staging_bytes
            .saturating_sub(old_size)
            .saturating_add(if j.directory {
                selected.output_bytes
            } else {
                0
            });
        if required > available(&j.folder)? {
            return Err("BT 暂存或展开文件所需空间不足".into());
        }
        if old_size != 0 && old_size != selected.staging_bytes {
            return Err("BT 临时文件长度变化，已停止写入".into());
        }
        j.total = Some(selected.output_bytes);
        j.phase = Phase::Checking;
        j.strategy = "BT · 正在复核已有分块".into();
        self.db.save(j)?;
        (self.notify)(j);
        self.file
            .write()
            .unwrap()
            .as_ref()
            .unwrap()
            .set_len(selected.staging_bytes)
            .map_err(io)?;
        let storage = storage::Factory {
            file: self.file.clone(),
            info_hash: id,
            selection: selected.map.clone(),
        };
        let result = session
            .add_torrent(
                AddTorrent::from_bytes(transfer_bytes.clone()),
                Some(AddTorrentOptions {
                    output_folder: Some(folder),
                    initial_peers: Some(peers.clone()),
                    only_files: selected.files.clone(),
                    trackers: Some(extra.clone()),
                    storage_factory: Some(storage.boxed()),
                    overwrite: true, // only re-check the locked .part via our own bounded storage
                    ..Default::default()
                }),
            )
            .await
            .map_err(|_| "无法初始化 BT 分块存储")?;
        let handle = result.into_handle().ok_or("未创建 BT 传输")?;
        let mut saved = Instant::now();
        let mut synced_verified = j.bytes;
        let mut synced_received = 0u64;
        let mut meter = metrics::Throughput::new(saved);
        let mut peers = metrics::Peers::default();
        let mut trend = metrics::Trend::new(saved);
        let mut slow = crate::queue::SlowTransfer::new(saved);
        let mut unpaid = 0.;
        let mut peer_sample = None;
        let mut cap = self.limits.peer_rate();
        loop {
            let state = handle.stats();
            if state.error.is_some() || matches!(state.state, TorrentStatsState::Error) {
                return Err("BT 传输失败，已保留可复核的分块".into());
            }
            let new_cap = self.limits.peer_rate();
            if new_cap != cap {
                session.ratelimits.set_download_bps(new_cap);
                cap = new_cap;
            }
            let now = Instant::now();
            let signal = self
                .limits
                .bt_queue
                .as_ref()
                .map(|rx| *rx.borrow())
                .unwrap_or_default();
            let next_tick = tokio::time::Instant::now() + metrics::POLL;
            if matches!(state.state, TorrentStatsState::Initializing { .. }) {
                meter = metrics::Throughput::new(now);
                trend = metrics::Trend::new(now);
                slow = crate::queue::SlowTransfer::new(now);
                j.bt_can_yield = false;
            } else {
                j.phase = Phase::Running;
                j.strategy = "BT · 按节点获取分块并校验".into();
                // Verified pieces determine progress, restart and publication.
                // Fetched bytes arrive at chunk granularity even with large pieces.
                j.bytes = selected.progress(&state);
                if let Some(live) = &state.live {
                    let received = live.snapshot.fetched_bytes;
                    let (delta, rate) = meter.observe(now, received);
                    j.rate = rate;
                    unpaid += delta as f64;
                    let bt = j.bt.get_or_insert(*stats);
                    bt.received_bytes = received;
                    bt.connecting_peers = live.snapshot.peer_stats.connecting;
                    if (peer_sample
                        .is_none_or(|at| now.duration_since(at) >= Duration::from_secs(1))
                        || bt.connected_peers != live.snapshot.peer_stats.live
                        || (bt.active_peers == 0 && delta > 0))
                        && let Some(session) = handle.live()
                    {
                        let snapshot = session.per_peer_stats_snapshot(Default::default());
                        (bt.connected_peers, bt.active_peers) = peers.observe(
                            now,
                            snapshot
                                .peers
                                .into_iter()
                                .map(|(id, peer)| (id, peer.counters.fetched_bytes)),
                        );
                        peer_sample = Some(now);
                    }
                    if rate == 0. {
                        bt.active_peers = 0;
                    }
                    trend.sample(bt, now, meter.last_received, rate);
                    j.bt_can_yield = !state.finished
                        && slow.observe(now, signal.options, self.limits.enabled(), rate, delta);
                    if j.bt_can_yield && signal.allow_yield {
                        j.yielded = true;
                        return Ok(());
                    }
                } else {
                    j.bt_can_yield = false;
                }
                let received_now = j.bt.map_or(0, |b| b.received_bytes);
                if saved.elapsed() >= Duration::from_secs(3)
                    && (j.bytes != synced_verified || received_now != synced_received)
                {
                    self.file
                        .read()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .sync_all()
                        .map_err(io)?;
                    self.db.save(j)?;
                    saved = Instant::now();
                    synced_verified = j.bytes;
                    synced_received = received_now;
                }
                if state.finished {
                    // A buffered burst can leave budget to repay. Stop showing a
                    // stale receive rate as soon as the last piece has arrived.
                    if unpaid > 0. && self.limits.enabled() {
                        j.bt = None;
                        j.rate = 0.;
                        j.phase = Phase::Checking;
                        j.strategy = "BT · 分块已收齐，正在按限速设置收尾".into();
                        (self.notify)(j);
                        self.limits.charge_pending(&mut unpaid).await;
                    }
                    return Ok(());
                }
                let timeout = if signal.options.yield_slow {
                    300.max(u64::from(signal.options.slow_secs) + 5)
                } else {
                    300
                };
                if meter.last_received.elapsed() >= Duration::from_secs(timeout) {
                    return Err(format!("{timeout} 秒未收到数据，请检查节点后继续"));
                }
            }
            (self.notify)(j);
            // Drain only until the next measurement. A whole 4 MiB piece must
            // never hold back updates or changes to the peer rate limit.
            if unpaid > 0. {
                let _ = timeout_at(next_tick, self.limits.charge_pending(&mut unpaid)).await;
            }
            sleep_until(next_tick).await;
        }
    }
}

struct Verified {
    digest: String,
    staging_digest: Option<String>,
}

fn verify(
    file: &mut fs::File,
    plan: &Layout,
    selected: &selection::Selection,
    stop: &watch::Receiver<bool>,
) -> Result<Option<Verified>> {
    use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY};
    file.seek(SeekFrom::Start(0)).map_err(io)?;
    let mut full = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    for (index, expected) in plan.hashes.as_chunks::<20>().0.iter().enumerate() {
        let start = index as u64 * u64::from(plan.piece_len);
        let mut todo = (plan.total - start).min(u64::from(plan.piece_len));
        if *stop.borrow() {
            return Ok(None);
        }
        if selected.partial() && selected.map.position(start, todo).is_none() {
            continue;
        }
        let mut piece = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
        while todo != 0 {
            if *stop.borrow() {
                return Ok(None);
            }
            let n = todo.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n]).map_err(io)?;
            piece.update(&buf[..n]);
            full.update(&buf[..n]);
            todo -= n as u64;
        }
        if piece.finish().as_ref() != expected {
            return Err("BT 分块复核失败，继续时会重新检查受损分块".into());
        }
    }
    let full_digest = hex(full);
    if selected.partial() {
        let mut selected_digest = Sha256::new();
        for entry in plan
            .entries
            .iter()
            .filter(|entry| selected.includes(entry) && entry.len != 0)
        {
            let start = selected
                .map
                .position(entry.start, entry.len)
                .ok_or("BT 文件偏移异常")?;
            file.seek(SeekFrom::Start(start)).map_err(io)?;
            let mut left = entry.len;
            while left != 0 {
                if *stop.borrow() {
                    return Ok(None);
                }
                let n = left.min(buf.len() as u64) as usize;
                file.read_exact(&mut buf[..n]).map_err(io)?;
                selected_digest.update(&buf[..n]);
                left -= n as u64;
            }
        }
        Ok(Some(Verified {
            digest: hex(selected_digest),
            staging_digest: Some(full_digest),
        }))
    } else {
        Ok(Some(Verified {
            digest: full_digest,
            staging_digest: None,
        }))
    }
}

pub(super) async fn run(
    j: &mut Job,
    db: &Db,
    limits: &Limits,
    stop: &mut watch::Receiver<bool>,
    notify: &dyn Fn(&Job),
) -> Result<()> {
    let url = Url::parse(&j.url()?).map_err(|_| "无法识别种子来源")?;
    let source = input(j.protocol, url)?;
    j.phase = Phase::Connecting;
    j.strategy = "BT · 正在读取种子信息".into();
    j.eof = false;
    j.digest.clear();
    j.tree_digest.clear();
    j.bt_staging = None;
    notify(j);
    let default_policy = sources::BtPolicy::default();
    let policy = limits.bt_policy.as_ref().unwrap_or(&default_policy);
    let ready = tokio::select! {
        biased;
        _=stop.changed()=>return Ok(()),
        res=sources::resolve(j,source,db,limits,policy,notify)=>res?
    };
    if let Some(logger) = &limits.logger {
        logger.record(
            "BT",
            Some(&j.id),
            &format!(
                "准备传输 peer_limit={} proxied={} dht={} local={} orig_tr={} extra_tr={}",
                policy.peer_limit,
                ready.stats.proxied,
                ready.stats.dht,
                ready.stats.local_discovery,
                ready.stats.original_trackers,
                ready.stats.extra_trackers
            ),
        );
    }
    let cancel = ready.session.cancellation_token().clone().drop_guard();
    let plan = layout(&ready.list)?;
    let selected = selection::Selection::new(&plan, j.bt_files.as_deref())?;
    let file = if j.file_id.is_some() {
        existing(j)?
    } else {
        let f = open_part(j, true)?;
        j.file_id = Some(file_id(&f)?);
        db.save(j)?;
        f
    };
    let shared = Arc::new(RwLock::new(Some(file)));
    let transfer = Transfer {
        ready: &ready,
        db,
        limits,
        notify,
        file: shared.clone(),
    };
    let result = tokio::select! {
        biased;
        _=stop.changed()=>None,
        result=transfer.download(j, &plan, &selected)=>Some(result),
    };
    ready.session.stop().await;
    cancel.disarm();
    // Revoke every storage handle before hashing, including late peer writes.
    let mut file = shared.write().unwrap().take().ok_or("临时文件已关闭")?;
    file.sync_all().map_err(io)?;
    let Some(()) = result.transpose()? else {
        return Ok(());
    };
    if j.yielded {
        return Ok(());
    }
    j.phase = Phase::Checking;
    j.rate = 0.;
    j.bt = None;
    j.bytes = selected.output_bytes;
    j.strategy = "BT · 正在逐块复核".into();
    notify(j);
    let Some(verified) = verify(&mut file, &plan, &selected, stop)? else {
        return Ok(());
    };
    j.digest = verified.digest;
    j.bt_staging = verified
        .staging_digest
        .map(|digest| (selected.staging_bytes, digest));
    j.eof = true;
    db.save(j)?;
    if !j.expected.is_empty() && j.expected != j.digest {
        return Err(format!("SHA-256 不匹配，未发布文件。实际值 {}", j.digest));
    }
    if *stop.borrow() {
        return Ok(());
    }
    if j.directory {
        tree::publish(db, j, file, &plan, &selected, stop, notify)
    } else if plan.entries.len() != 1 || selected.partial() {
        let single = plan
            .entries
            .iter()
            .find(|entry| selected.includes(entry))
            .ok_or("未找到待发布的单文件内容")?;
        tree::publish_single(db, j, file, single, &selected, stop)
    } else {
        publish(db, j, &file)
    }?;
    if j.phase == Phase::Done
        && let Some(to) = j.finish_torrent_in.take()
    {
        if let Err(err) = destinations::archive_torrent(&to, &j.id, &ready.list.torrent_bytes) {
            if !j.archive_notice.is_empty() {
                j.archive_notice.push('\n');
            }
            j.archive_notice
                .push_str(&format!("完成后种子副本未保存 · {err}"));
        }
        db.save(j)?;
    }
    Ok(())
}
