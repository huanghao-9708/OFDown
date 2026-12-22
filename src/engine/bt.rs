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

fn layout_entries<I>(files: I, piece_len: u32, hashes: bytes::Bytes) -> Result<Layout>
where
    I: Iterator<Item = (PathBuf, u64, u64, bool, bool)>,
{
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for (index, (name, len, offset, symlink, pad)) in files.enumerate() {
        if symlink
            || name.as_os_str().is_empty()
            || name.components().count() > 64
            || name
                .components()
                .any(|c| !matches!(c, Component::Normal(n) if n.to_str().is_some_and(valid_name)))
            || (!pad && !seen.insert(name.to_string_lossy().to_lowercase()))
        {
            return Err("种子中包含无效、冲突或不安全的文件路径".into());
        }
        if entries.len() >= 20000 {
            return Err("单个种子最多包含 20000 个文件".into());
        }
        if offset != total {
            return Err("种子文件偏移异常".into());
        }
        entries.push(Entry {
            index,
            name,
            start: total,
            len,
            pad,
        });
        total = total.checked_add(len).ok_or("种子大小溢出")?;
    }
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

fn layout(list: &ListOnlyResponse) -> Result<Layout> {
    let info = list.info.info();
    layout_entries(
        list.info.iter_file_details_ext().map(|item| {
            let attr = item.details.attrs();
            (
                item.details.filename.to_pathbuf(),
                item.details.len,
                item.offset,
                attr.symlink || item.details.symlink_path.is_some(),
                attr.padding,
            )
        }),
        info.piece_length,
        info.pieces.0.clone(),
    )
}

fn layout_from_meta<B: AsRef<[u8]>>(meta: librqbit::TorrentMetaV1<B>) -> Result<Layout> {
    let validated = meta
        .info
        .data
        .validate()
        .map_err(|_| "做种元数据校验失败")?;
    let info = validated.info();
    let iter = validated.iter_file_details_ext().map(|item| {
        let attr = item.details.attrs();
        (
            item.details.filename.to_pathbuf(),
            item.details.len,
            item.offset,
            attr.symlink || item.details.symlink_path.is_some(),
            attr.padding,
        )
    });
    layout_entries(
        iter,
        info.piece_length,
        bytes::Bytes::copy_from_slice(info.pieces.as_ref()),
    )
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
            ..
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
        let upload_is_revoked = || {
            stats.upload_enabled
                && self
                    .limits
                    .upload_allowed
                    .as_ref()
                    .is_some_and(|rx| !*rx.borrow())
        };
        if upload_is_revoked() {
            j.upload_revoked = true;
            j.upload_rate = 0.;
            j.bt = None;
            return Ok(());
        }
        j.total = Some(selected.output_bytes);
        j.phase = Phase::Checking;
        j.strategy = "BT · 正在复核已有分块".into();
        self.db.save_progress(j)?;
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
        let mut up_meter = metrics::Throughput::new(saved);
        let base_uploaded = j.uploaded_bytes;
        let mut session_uploaded = 0u64;
        let mut peers = metrics::Peers::default();
        let mut trend = metrics::Trend::new(saved);
        let mut slow = crate::queue::SlowTransfer::new(saved);
        let mut unpaid = 0.;
        let mut peer_sample = None;
        let mut cap = self.limits.peer_rate();
        let mut up_cap = self.limits.peer_upload_rate();
        loop {
            if upload_is_revoked() {
                let _ = session.pause(&handle).await;
                j.upload_revoked = true;
                j.upload_rate = 0.;
                j.bt = None;
                return Ok(());
            }
            let state = handle.stats();
            if state.error.is_some() || matches!(state.state, TorrentStatsState::Error) {
                return Err("BT 传输失败，已保留可复核的分块".into());
            }
            let new_cap = self.limits.peer_rate();
            if new_cap != cap {
                session.ratelimits.set_download_bps(new_cap);
                cap = new_cap;
            }
            if stats.upload_enabled {
                let new_up = self.limits.peer_upload_rate();
                if new_up != up_cap {
                    session.ratelimits.set_upload_bps(new_up);
                    up_cap = new_up;
                }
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
                up_meter = metrics::Throughput::new(now);
                trend = metrics::Trend::new(now);
                slow = crate::queue::SlowTransfer::new(now);
                j.bt_can_yield = false;
            } else {
                j.phase = Phase::Running;
                j.strategy = if stats.upload_enabled {
                    "BT · 边下边传并校验"
                } else {
                    "BT · 按节点获取分块并校验"
                }
                .into();
                // Verified pieces determine progress, restart and publication.
                // Fetched bytes arrive at chunk granularity even with large pieces.
                j.bytes = selected.progress(&state);
                if stats.upload_enabled {
                    let now_up = state.uploaded_bytes;
                    if now_up > session_uploaded {
                        session_uploaded = now_up;
                        j.uploaded_bytes = base_uploaded.saturating_add(now_up);
                    }
                    let (_, up_rate) = up_meter.observe(now, now_up);
                    j.upload_rate = up_rate;
                } else {
                    j.upload_rate = 0.;
                }
                if let Some(live) = &state.live {
                    let received = live.snapshot.fetched_bytes;
                    let (delta, rate) = meter.observe(now, received);
                    j.rate = rate;
                    unpaid += delta as f64;
                    let bt = j.bt.get_or_insert(*stats);
                    bt.received_bytes = received;
                    bt.uploaded_bytes = j.uploaded_bytes;
                    bt.upload_bps = j.upload_rate as u64;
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
                    self.db.save_progress(j)?;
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
            if let Some(mut watch_upload) = stats
                .upload_enabled
                .then(|| self.limits.upload_allowed.clone())
                .flatten()
            {
                if !*watch_upload.borrow() {
                    let _ = session.pause(&handle).await;
                    j.upload_revoked = true;
                    j.upload_rate = 0.;
                    j.bt = None;
                    return Ok(());
                }
                if unpaid > 0. {
                    tokio::select! {
                        biased;
                        _ = watch_upload.changed(), if !*watch_upload.borrow() => {
                            let _ = session.pause(&handle).await;
                            j.upload_revoked = true;
                            j.upload_rate = 0.;
                            j.bt = None;
                            return Ok(());
                        }
                        _ = timeout_at(next_tick, self.limits.charge_pending(&mut unpaid)) => {}
                    }
                }
                tokio::select! {
                    biased;
                    _ = watch_upload.changed() => {
                        if !*watch_upload.borrow() {
                            let _ = session.pause(&handle).await;
                            j.upload_revoked = true;
                            j.upload_rate = 0.;
                            j.bt = None;
                            return Ok(());
                        }
                    }
                    _ = sleep_until(next_tick) => {}
                }
            } else {
                if unpaid > 0. {
                    let _ = timeout_at(next_tick, self.limits.charge_pending(&mut unpaid)).await;
                }
                sleep_until(next_tick).await;
            }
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
        db.save_progress(j)?;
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
    if j.yielded || j.upload_revoked {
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
    db.save_progress(j)?;
    if !j.expected.is_empty() && j.expected != j.digest {
        return Err(format!("SHA-256 不匹配，未发布文件。实际值 {}", j.digest));
    }
    if *stop.borrow() {
        return Ok(());
    }
    if !selected.partial() && save_seed_cache(db.root(), &j.id, &ready.list.torrent_bytes).is_ok() {
        j.seed_ready = true;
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
        db.save_progress(j)?;
    }
    Ok(())
}

fn seed_cache_path(root: &Path, id: &str) -> PathBuf {
    root.join("seeds").join(format!("{id}.seed"))
}

pub(crate) fn save_seed_cache(root: &Path, id: &str, torrent_bytes: &[u8]) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || torrent_bytes.is_empty()
        || torrent_bytes.len() as u64 > TORRENT_MAX
    {
        return Err("无效的做种元数据参数".into());
    }
    let dir = root.join("seeds");
    if dir.exists()
        && fs::symlink_metadata(&dir)
            .map_err(io)?
            .file_type()
            .is_symlink()
    {
        return Err("做种缓存目录不可为符号链接".into());
    }
    fs::create_dir_all(&dir).map_err(io)?;
    let sealed = store::crypt(root, torrent_bytes, true)?;
    let path = seed_cache_path(root, id);
    if path.exists()
        && fs::symlink_metadata(&path)
            .map_err(io)?
            .file_type()
            .is_symlink()
    {
        return Err("做种缓存文件不可为符号链接".into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&dir).map_err(io)?;
    tmp.write_all(&sealed).map_err(io)?;
    tmp.as_file().sync_all().map_err(io)?;
    let _ = tmp.persist(&path).map_err(|e| io(e.error))?;
    Ok(())
}

fn load_seed_cache(root: &Path, id: &str) -> Result<Vec<u8>> {
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("任务编号无效".into());
    }
    let path = seed_cache_path(root, id);
    let meta = fs::symlink_metadata(&path)
        .map_err(|_| "未找到做种元数据（仅本版本完整下载的 BT 任务支持独立做种）")?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > TORRENT_MAX + 4096 {
        return Err("做种元数据文件无效或已被替换".into());
    }
    let sealed = fs::read(&path).map_err(io)?;
    store::crypt(root, &sealed, false)
}

fn open_readonly_regular(path: &Path, expected_len: u64) -> Result<fs::File> {
    let meta = fs::symlink_metadata(path).map_err(|_| "做种文件不存在或已被移除，已停止做种")?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("做种目标不能是符号链接或非常规文件".into());
    }
    if meta.len() != expected_len {
        return Err(format!(
            "做种文件大小已变更（预期 {expected_len} 字节，实际 {} 字节），已安全拒绝做种",
            meta.len()
        ));
    }
    fs::OpenOptions::new()
        .read(true)
        .write(false)
        .open(path)
        .map_err(io)
}

fn open_readonly_seed_slots(j: &Job, plan: &Layout) -> Result<Vec<storage::SeedFileSlot>> {
    let real_count = plan.entries.iter().filter(|e| !e.pad).count();
    if !j.directory {
        if real_count != 1 {
            return Err("多文件目录与单文件布局不匹配，无法独立做种".into());
        }
        let target = j.target();
        let mut slots = Vec::with_capacity(plan.entries.len());
        let mut opened = None;
        for entry in &plan.entries {
            if entry.pad {
                slots.push(storage::SeedFileSlot {
                    file: None,
                    len: entry.len,
                });
            } else {
                let file = match opened.take() {
                    Some(f) => f,
                    None => Arc::new(open_readonly_regular(&target, entry.len)?),
                };
                slots.push(storage::SeedFileSlot {
                    file: Some(file),
                    len: entry.len,
                });
            }
        }
        return Ok(slots);
    }

    let root_dir = j.target();
    let root_meta =
        fs::symlink_metadata(&root_dir).map_err(|_| "做种目录不存在或已被移除，已停止做种")?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err("做种根目录不可为符号链接或非目录".into());
    }
    let mut slots = Vec::with_capacity(plan.entries.len());
    for entry in &plan.entries {
        if entry.pad {
            slots.push(storage::SeedFileSlot {
                file: None,
                len: entry.len,
            });
            continue;
        }
        let mut cur = root_dir.clone();
        if let Some(parent) = entry.name.parent() {
            for comp in parent.components() {
                cur.push(comp.as_os_str());
                let m = fs::symlink_metadata(&cur).map_err(|_| "做种目录子目录缺失，无法做种")?;
                if m.file_type().is_symlink() || !m.is_dir() {
                    return Err("做种目录包含符号链接，已安全拒绝".into());
                }
            }
        }
        cur.push(entry.name.file_name().ok_or("种子文件名无效")?);
        let file = Arc::new(open_readonly_regular(&cur, entry.len)?);
        slots.push(storage::SeedFileSlot {
            file: Some(file),
            len: entry.len,
        });
    }
    Ok(slots)
}

pub(super) async fn seed(
    j: &mut Job,
    db: &Db,
    limits: &Limits,
    stop: &mut watch::Receiver<bool>,
    notify: &dyn Fn(&Job),
) -> Result<()> {
    let raw_torrent = load_seed_cache(db.root(), &j.id)?;
    let meta = librqbit::torrent_from_bytes(&raw_torrent).map_err(|_| "做种元数据格式无效")?;
    let info_hash = meta.info_hash.as_string();
    let plan = layout_from_meta(meta)?;
    let slots = open_readonly_seed_slots(j, &plan)?;
    let downloaded_base = plan
        .entries
        .iter()
        .filter(|e| !e.pad)
        .map(|e| e.len)
        .sum::<u64>()
        .max(1);
    let default_policy = sources::BtPolicy::default();
    let policy = limits.bt_policy.as_ref().unwrap_or(&default_policy);
    if !policy.upload_enabled || !j.allow_upload {
        j.phase = Phase::Done;
        return Err("尚未开启全局或本任务做种授权".into());
    }
    if policy
        .seeding
        .ratio_reached(j.uploaded_bytes, downloaded_base)
        || policy.seeding.duration_reached(j.seeding_seconds)
    {
        j.phase = Phase::Done;
        j.rate = 0.;
        j.upload_rate = 0.;
        j.message = "做种已达上限（分享率或时长阈值）".into();
        db.save_progress(j)?;
        return Ok(());
    }

    j.phase = Phase::Checking;
    j.rate = 0.;
    j.upload_rate = 0.;
    j.strategy = "做种 · 正在校验本地只读成品".into();
    notify(j);

    let ready = tokio::select! {
        biased;
        _ = stop.changed() => {
            j.phase = Phase::Done;
            db.save_progress(j)?;
            return Ok(());
        }
        res = sources::seed_session(j, &raw_torrent, db, limits, policy, notify) => res?
    };
    if let Some(logger) = &limits.logger {
        logger.record(
            "SEED",
            Some(&j.id),
            &format!(
                "启动只读做种 listen_port={:?} ratio_limit={} duration_limit_min={}",
                ready.stats.listen_port,
                if policy.seeding.ratio_limit_enabled {
                    policy.seeding.ratio_limit_milli
                } else {
                    0
                },
                if policy.seeding.duration_limit_enabled {
                    policy.seeding.duration_limit_minutes
                } else {
                    0
                },
            ),
        );
    }

    let cancel = ready.session.cancellation_token().clone().drop_guard();
    let storage = storage::ReadOnlyFactory { info_hash, slots };
    let result = ready
        .session
        .add_torrent(
            AddTorrent::from_bytes(ready.transfer_bytes),
            Some(AddTorrentOptions {
                output_folder: Some(j.folder.to_string_lossy().into_owned()),
                trackers: Some(ready.extra),
                storage_factory: Some(storage.boxed()),
                overwrite: true,
                ..Default::default()
            }),
        )
        .await
        .map_err(|_| "无法初始化只读做种会话")?;
    let handle = result.into_handle().ok_or("未创建做种任务")?;

    let base_uploaded = j.uploaded_bytes;
    let base_seconds = j.seeding_seconds;
    let mut session_uploaded = 0u64;
    let mut up_meter = metrics::Throughput::new(Instant::now());
    let mut saved = Instant::now();
    let mut active_started = None::<Instant>;
    let mut up_cap = limits.peer_upload_rate();
    let mut stop_reason: Option<String> = None;

    loop {
        if *stop.borrow()
            || limits
                .upload_allowed
                .as_ref()
                .is_some_and(|rx| !*rx.borrow())
        {
            break;
        }
        let state = handle.stats();
        if state.error.is_some() || matches!(state.state, TorrentStatsState::Error) {
            ready.session.stop().await;
            cancel.disarm();
            j.phase = Phase::Done;
            j.rate = 0.;
            j.upload_rate = 0.;
            j.bt = None;
            let _ = db.save_progress(j);
            return Err("只读做种会话异常中止，已保留本地完成文件".into());
        }
        let new_up = limits.peer_upload_rate();
        if new_up != up_cap {
            ready.session.ratelimits.set_upload_bps(new_up);
            up_cap = new_up;
        }

        let now = Instant::now();
        if matches!(state.state, TorrentStatsState::Initializing { .. }) {
            up_meter = metrics::Throughput::new(now);
            j.phase = Phase::Checking;
            j.strategy = "做种 · 正在校验本地只读成品".into();
        } else {
            if !state.finished {
                ready.session.stop().await;
                cancel.disarm();
                j.phase = Phase::Done;
                j.rate = 0.;
                j.upload_rate = 0.;
                j.bt = None;
                let _ = db.save_progress(j);
                return Err("磁盘文件校验未通过完整分块检查，已拒绝对外做种".into());
            }
            if active_started.is_none() {
                active_started = Some(now);
            }
            if j.phase != Phase::Seeding {
                j.phase = Phase::Seeding;
                j.strategy = match ready.stats.listen_port {
                    Some(p) => format!("BT · 做种中（端口 {p}）"),
                    None => "BT · 做种中（出站连接）".into(),
                };
                db.save_progress(j)?;
            }
            let now_up = state.uploaded_bytes;
            if now_up > session_uploaded {
                session_uploaded = now_up;
                j.uploaded_bytes = base_uploaded.saturating_add(now_up);
            }
            let (_, up_rate) = up_meter.observe(now, now_up);
            j.upload_rate = up_rate;
            if let Some(t0) = active_started {
                j.seeding_seconds = base_seconds.saturating_add(t0.elapsed().as_secs());
            }
            let mut bt = ready.stats;
            bt.activity = BtActivity::Seeding;
            bt.uploaded_bytes = j.uploaded_bytes;
            bt.upload_bps = up_rate as u64;
            if let Some(live) = &state.live {
                bt.connected_peers = live.snapshot.peer_stats.live;
                bt.connecting_peers = live.snapshot.peer_stats.connecting;
            }
            j.bt = Some(bt);

            if policy
                .seeding
                .ratio_reached(j.uploaded_bytes, downloaded_base)
            {
                stop_reason = Some(format!(
                    "已达到分享率上限（{:.2}×），做种自动停止",
                    policy.seeding.ratio_limit_milli as f64 / 1000.0
                ));
                break;
            }
            if policy.seeding.duration_reached(j.seeding_seconds) {
                stop_reason = Some(format!(
                    "已达到做种时长上限（{} 分钟），做种自动停止",
                    policy.seeding.duration_limit_minutes
                ));
                break;
            }
            if saved.elapsed() >= Duration::from_secs(5) {
                db.save_progress(j)?;
                saved = now;
            }
        }
        notify(j);
        let tick = tokio::time::sleep(Duration::from_millis(500));
        if let Some(mut watch_upload) = limits.upload_allowed.clone() {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                _ = watch_upload.changed() => {
                    if !*watch_upload.borrow() {
                        break;
                    }
                }
                _ = tick => {}
            }
        } else {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                _ = tick => {}
            }
        }
    }

    ready.session.stop().await;
    cancel.disarm();
    j.phase = Phase::Done;
    j.rate = 0.;
    j.upload_rate = 0.;
    j.bt = None;
    if let Some(reason) = stop_reason {
        if policy.seeding.limit_action == crate::SeedingLimitAction::PauseSeeding {
            j.message = format!("{reason}（已停顿）");
        } else {
            j.message = reason.clone();
        }
        if let Some(logger) = &limits.logger {
            logger.record("SEED", Some(&j.id), &reason);
        }
    } else if let Some(logger) = &limits.logger {
        logger.record(
            "SEED",
            Some(&j.id),
            &format!(
                "已停止做种 uploaded={} seeding_s={}",
                j.uploaded_bytes, j.seeding_seconds
            ),
        );
    }
    db.save_progress(j)
}
