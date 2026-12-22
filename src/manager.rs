use super::*;
use crate::control::{Answer, Control, Status};
use crate::discovery::Discovery;
use crate::limits::{Bucket, Limits};
use crate::queue::BtQueueSignal;
use crate::store::Db;
use crate::web::{
    WebCommand, WebControl, WebOptions, WebProfile, WebServerHandle, WebStatus, WebTasksResponse,
};
use std::time::{Duration, Instant};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, mpsc},
    thread,
};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bulk {
    Pause,
    Resume,
    Retry,
    Clear,
    Remove,
}
impl Bulk {
    pub fn accepts(self, j: &Job) -> bool {
        match self {
            Self::Pause => {
                matches!(
                    j.phase,
                    Phase::Scheduled
                        | Phase::Queued
                        | Phase::Connecting
                        | Phase::Running
                        | Phase::RetryWait
                ) && !j.needs_restart()
            }
            Self::Resume => j.phase == Phase::Paused && !j.needs_restart(),
            Self::Retry => j.phase == Phase::Problem && !j.needs_restart(),
            Self::Clear => j.phase == Phase::Done,
            Self::Remove => j.phase.group() != 1,
        }
    }
}
pub enum Command {
    SaveAutomation(Box<crate::automation::AutomationProfile>),
    SaveWeb {
        options: Box<WebOptions>,
        new_password: Option<String>,
    },
    SetWebEnabled(bool),
    SaveSeeding(Box<crate::SeedingOptions>),
    SetUploadAllowed {
        id: String,
        allowed: bool,
    },
    Seed(String),
    StopSeed(String),
    RefreshRss {
        run_rules: bool,
        allow_disabled_feeds: bool,
    },
    DownloadRssArticle(String),
    ScanWatch {
        import: bool,
    },
    ImportWatchFile(String),
    ImportRssRules(String),
    Preferences(Settings, String),
    Options(Settings, String, Box<Discovery>),
    Profile(Settings, String, Option<Box<Discovery>>, Box<SaveOptions>),
    SaveProfile {
        settings: Settings,
        proxy: String,
        discovery: Option<Box<Discovery>>,
        destinations: Box<SaveOptions>,
        credentials: Box<ProxyCredentials>,
        keep_http_password: bool,
        keep_bt_password: bool,
    },
    ReloadIpFilter {
        enabled: bool,
        path: Option<PathBuf>,
        blocked_ips: Vec<String>,
    },
    PublicMagnet {
        url: String,
        name: String,
        folder: PathBuf,
        expected: String,
    },
    AddBt {
        url: String,
        name: String,
        folder: PathBuf,
        expected: String,
        selection: BtSelection,
        public: bool,
        paused: bool,
    },
    History(HistoryFilter),
    Bulk(Bulk, Vec<String>),
    Scheduled {
        at: i64,
        task: Box<Command>,
    },
    Configure(Settings),
    Limit(String, u32),
    Batch {
        urls: String,
        folder: PathBuf,
        single: bool,
    },
    Add {
        single: bool,
        url: String,
        name: String,
        folder: PathBuf,
        expected: String,
    },
    /// 来自浏览器扩展接管的 HTTP(S)/HLS 下载，支持可选加密 Referer（不含 Cookie）。
    AddBrowser {
        single: bool,
        url: String,
        name: String,
        folder: PathBuf,
        expected: String,
        referrer: String,
        full_referrer: bool,
        expected_mime: String,
        expected_size: Option<u64>,
    },
    AddHttp {
        range_limit: u8,
        url: String,
        name: String,
        folder: PathBuf,
        expected: String,
    },
    Toggle(String),
    Prioritize(String),
    SetSingle(String, bool),
    SetPublicMagnet(String, bool),
    Remove(String),
    Shutdown,
}
impl Command {
    pub fn at(self, when: Option<i64>) -> Self {
        if let Some(at) = when {
            Self::Scheduled {
                at,
                task: Box::new(self),
            }
        } else {
            self
        }
    }
}
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub automation: Option<Arc<crate::automation::AutomationSnapshot>>,
    pub web: Option<WebStatus>,
    pub proxy: String,
    pub http_username: String,
    pub has_http_password: bool,
    pub bt_username: String,
    pub has_bt_password: bool,
    pub ip_filter_count: usize,
    pub history: History,
    pub settings: Settings,
    pub destinations: Arc<SaveOptions>,
    pub saved: bool,
    pub jobs: Vec<Job>,
    /// Incremental subscriptions get one changed row here instead of a full list.
    pub changed: Option<Box<Job>>,
    pub error: String,
    pub created: Option<String>,
    /// Newly settled job, only on completion or terminal failure. Never replayed.
    pub finished: Option<Box<Job>>,
}
pub(crate) enum Event {
    AutomationControl(
        crate::automation::AutomationControl,
        tokio::sync::oneshot::Sender<Result<crate::automation::AutomationReply>>,
    ),
    WebControl(
        WebCommand,
        tokio::sync::oneshot::Sender<Result<serde_json::Value>>,
    ),
    WebRpc(WebControl, tokio::sync::oneshot::Sender<Result<WebStatus>>),
    SeedingControl(
        crate::SeedingControl,
        tokio::sync::oneshot::Sender<Result<crate::SeedingOptions>>,
    ),
    RssFetched {
        results: Vec<(String, i64, Result<Vec<crate::automation::RssArticle>>)>,
        run_rules: bool,
        reply: Option<tokio::sync::oneshot::Sender<Result<crate::automation::AutomationReply>>>,
    },
    AddBrowserConfirmed {
        item: bridge::BrowserDownload,
        single: bool,
        folder: PathBuf,
        reply: tokio::sync::oneshot::Sender<Result<String>>,
    },
    Control(Control, tokio::sync::oneshot::Sender<Answer>),
    Tick,
    Input(Command),
    Progress(Box<Job>),
    Finish(Box<Job>),
}
#[derive(Clone, Copy, PartialEq)]
enum Delivery {
    Full,
    Incremental,
    Headless,
    Serve,
}

pub struct Service {
    runtime: tokio::runtime::Handle,
    root: PathBuf,
    tx: mpsc::SyncSender<Event>,
    thread: Option<thread::JoinHandle<()>>,
    initial_settings: Settings,
    initial_destinations: Arc<SaveOptions>,
}
impl Service {
    pub fn start(root: PathBuf, report: impl Fn(Snapshot) + Send + 'static) -> Result<Self> {
        Self::open(root, Delivery::Full, report)
    }
    pub fn incremental(root: PathBuf, report: impl Fn(Snapshot) + Send + 'static) -> Result<Self> {
        Self::open(root, Delivery::Incremental, report)
    }
    pub fn headless(root: PathBuf) -> Result<Self> {
        Self::open(root, Delivery::Headless, |_| {})
    }
    pub fn serve(root: PathBuf) -> Result<Self> {
        Self::open(root, Delivery::Serve, |_| {})
    }
    fn open(
        root: PathBuf,
        delivery: Delivery,
        report: impl Fn(Snapshot) + Send + 'static,
    ) -> Result<Self> {
        #[cfg(unix)]
        platform::private_folder(&root)?;
        #[cfg(windows)]
        fs::create_dir_all(&root).map_err(io)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("instance.lock"))
            .map_err(io)?;
        lock.try_lock()
            .map_err(|_| "OFDown 已经在运行，请查看任务栏或托盘")?;
        let mut db = Db::open(&root)?;
        let mut jobs = db.load()?;
        let (history, done) = if matches!(delivery, Delivery::Headless | Delivery::Serve) {
            (History::default(), Vec::new())
        } else {
            db.history(HistoryFilter::default())?
        };
        jobs.extend(done);
        jobs.sort_unstable_by_key(|j| std::cmp::Reverse(j.order));
        let mut settings = db.settings()?;
        let mut destinations_raw = db.destinations()?;
        let mut proxy = db.proxy()?;
        let credentials = db.credentials()?;
        let discovery = db.discovery()?;
        let mut automation = db.automation_profile()?;
        let mut automation_state = db.automation_state()?;
        let mut web_profile = db.web_profile()?;
        let mut startup_config_err = String::new();
        match crate::config::AppConfig::load(&root) {
            Ok(Some(file_cfg)) => {
                let theme_dark = file_cfg.appearance.theme.eq_ignore_ascii_case("dark");
                match file_cfg.apply_to_state(
                    &root,
                    &settings,
                    &destinations_raw,
                    &discovery,
                    &automation,
                    &web_profile,
                    &credentials,
                ) {
                    Ok(resolved) => {
                        let changed = resolved.settings != settings
                            || resolved.destinations != destinations_raw
                            || resolved.proxy != proxy
                            || resolved.discovery != discovery;
                        if changed {
                            let _ = db.configure_all_options(
                                resolved.settings.clone(),
                                &resolved.proxy,
                                Some(resolved.discovery.clone()),
                                Some(&resolved.destinations),
                                None,
                            );
                        }
                        if resolved.automation != automation {
                            let _ = db.save_automation_profile(&resolved.automation);
                        }
                        if resolved.web_profile != web_profile {
                            let _ = db.save_web_profile(&resolved.web_profile);
                        }
                        settings = resolved.settings;
                        destinations_raw = resolved.destinations;
                        proxy = resolved.proxy;
                        automation = resolved.automation;
                        web_profile = resolved.web_profile;
                        let canonical = crate::config::AppConfig::from_state(
                            &root,
                            &settings,
                            &destinations_raw,
                            &proxy,
                            &resolved.discovery,
                            &automation,
                            &web_profile.options,
                            theme_dark,
                        );
                        if canonical != file_cfg {
                            let _ = canonical.save_atomic(&root);
                        }
                    }
                    Err(err) => {
                        startup_config_err =
                            format!("读取 config.json 失败，已沿用上次有效设置：{err}");
                    }
                }
            }
            Ok(None) => {
                if destinations_raw.default_folder.is_none() {
                    destinations_raw.default_folder =
                        Some(crate::config::default_download_folder(&root));
                }
                let theme_dark = crate::config::read_dark_theme(&root);
                let initial_cfg = crate::config::AppConfig::from_state(
                    &root,
                    &settings,
                    &destinations_raw,
                    &proxy,
                    &discovery,
                    &automation,
                    &web_profile.options,
                    theme_dark,
                );
                let _ = initial_cfg.save_atomic(&root);
            }
            Err(err) => {
                startup_config_err = format!("读取 config.json 失败，已沿用上次有效设置：{err}");
            }
        }
        let destinations = Arc::new(destinations_raw);
        let initial_destinations = destinations.clone();
        let active_feed_ids: std::collections::HashSet<&str> =
            automation.rss.feeds.iter().map(|f| f.id.as_str()).collect();
        automation_state.prune_missing_feeds(&active_feed_ids);
        let watch_candidates = if automation.watch.enabled {
            let active_hashes: std::collections::HashSet<String> = jobs
                .iter()
                .filter(|j| !j.resource.is_empty())
                .map(|j| j.resource.to_ascii_lowercase())
                .collect();
            crate::automation::scan_watch_folders(
                &automation.watch,
                &automation_state,
                &active_hashes,
            )
        } else {
            Vec::new()
        };
        let automation_view = Arc::new(crate::automation::AutomationSnapshot {
            profile: automation.clone(),
            state: automation_state.clone(),
            watch_candidates: watch_candidates.clone(),
            fetching: false,
            last_notice: String::new(),
        });
        let rss_next_poll = automation
            .rss
            .enabled
            .then(|| Instant::now() + Duration::from_secs(2));
        let watch_next_scan = automation
            .watch
            .enabled
            .then(|| Instant::now() + Duration::from_secs(10));
        let logger = Arc::new(Logger::new(root.clone(), settings.logging.clone()));
        let (compiled_blocklist, ip_filter, startup_filter_err) =
            match crate::network::compile_blocklist(&root, &settings.network) {
                Ok((url, set)) => (url, set, String::new()),
                Err(err) => {
                    logger.record("NETWORK", None, &format!("启动加载 IP 过滤规则失败: {err}"));
                    (None, IpFilterSet::default(), err)
                }
            };
        let startup_err = match (startup_config_err.is_empty(), startup_filter_err.is_empty()) {
            (true, true) => String::new(),
            (false, true) => startup_config_err,
            (true, false) => startup_filter_err,
            (false, false) => format!("{startup_config_err}；{startup_filter_err}"),
        };
        logger.record("SERVICE", None, "任务管理器已启动");
        // An idle window, a history query and a future schedule don't need
        // an HTTP connection pool or the platform's TLS/proxy initialization.
        let mut local = None;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(io)?;
        // Progress is replaceable. A stalled view must not allow transfers to
        // grow an unbounded queue or displace a durable terminal event.
        let (tx, rx) = mpsc::sync_channel(256);
        let events = tx.clone();
        let runtime = rt.handle().clone();
        let mgr_runtime = runtime.clone();
        let data_folder = root.clone();
        // Each task owns its primary stream. Limit additional HTTP ranges
        // across the entire queue without blocking a primary request.
        let extra = crate::limits::RangeBudget::new(settings.range_limit);
        let initial_settings = settings.clone();
        let handle = thread::spawn(move || {
            let _lock = lock;
            let download_limit = settings.active_download_limit();
            let upload_limit = settings.active_upload_limit();
            let mut state = Manager {
                db,
                jobs,
                history,
                proxy,
                credentials,
                logger,
                compiled_blocklist,
                ip_filter,
                client: None,
                extra,
                queue: VecDeque::new(),
                workers: HashMap::new(),
                shutdown: false,
                settings,
                destinations,
                global: Bucket::new(download_limit.0),
                upload_global: Bucket::new(0),
                automation,
                automation_state,
                watch_candidates,
                automation_fetching: false,
                automation_notice: String::new(),
                recent_browser: HashMap::new(),
                rss_next_poll,
                watch_next_scan,
                automation_view,
                web_profile,
                web_server: None,
                web_error: String::new(),
                events: events.clone(),
                runtime: mgr_runtime,
                download_limit,
                upload_limit,
                upload_session_kib: 0,
                waiting: HashMap::new(),
            };
            let _ = state.refresh_upload_limit();
            if delivery != Delivery::Headless
                && state.web_profile.options.enabled
                && let Err(e) = state.start_web_server()
            {
                state
                    .logger
                    .record("WEB", None, &format!("启动 Web 管理失败: {e}"));
                state.web_error = e;
            }
            if !matches!(delivery, Delivery::Headless | Delivery::Serve) {
                report(Snapshot {
                    changed: None,
                    settings: state.settings.clone(),
                    destinations: state.destinations.clone(),
                    automation: Some(Arc::clone(&state.automation_view)),
                    web: Some(state.web_status()),
                    history: state.history.clone(),
                    proxy: state.proxy.clone(),
                    http_username: state.credentials.http_username.clone(),
                    has_http_password: !state.credentials.http_password.is_empty(),
                    bt_username: state.credentials.bt_username.clone(),
                    has_bt_password: !state.credentials.bt_password.is_empty(),
                    ip_filter_count: state.ip_filter.len(),
                    saved: false,
                    jobs: state.jobs.clone(),
                    error: startup_err,
                    created: None,
                    finished: None,
                });
            }
            loop {
                let event = if let Some(delay) = state.next_wake() {
                    match rx.recv_timeout(delay) {
                        Ok(e) => e,
                        Err(mpsc::RecvTimeoutError::Timeout) => Event::Tick,
                        Err(_) => break,
                    }
                } else if let Ok(e) = rx.recv() {
                    e
                } else {
                    break;
                };
                let saved = matches!(
                    event,
                    Event::Input(
                        Command::Configure(_)
                            | Command::Preferences(..)
                            | Command::Options(..)
                            | Command::Profile(..)
                            | Command::SaveProfile { .. }
                            | Command::SaveWeb { .. }
                            | Command::SetWebEnabled(..)
                            | Command::SaveSeeding(..)
                            | Command::Limit(..)
                    )
                );
                let progress = match &event {
                    Event::Progress(j) if delivery == Delivery::Incremental => Some(j.id.clone()),
                    _ => None,
                };
                let read_only = matches!(
                    &event,
                    Event::Control(Control::List { .. } | Control::Status(_), _)
                        | Event::SeedingControl(crate::SeedingControl::Get, _)
                ) && delivery == Delivery::Incremental;
                let mut created = None;
                let finished = match &event {
                    Event::Finish(job) => Some(job.id.clone()),
                    _ => None,
                };
                let mut error = match state.handle(event) {
                    Ok(id) => {
                        created = id;
                        String::new()
                    }
                    Err(e) => e,
                };
                let finished = finished.and_then(|id| {
                    state
                        .jobs
                        .iter()
                        .find(|j| j.id == id && matches!(j.phase, Phase::Done | Phase::Problem))
                        .cloned()
                        .map(Box::new)
                });
                if finished
                    .as_ref()
                    .is_some_and(|job| job.phase == Phase::Done)
                {
                    if matches!(delivery, Delivery::Headless | Delivery::Serve) {
                        state.jobs.retain(|j| j.phase != Phase::Done);
                    } else if let Err(e) = state.history(state.history.filter.clone()) {
                        error = e;
                    }
                }
                let due = state.wake_due()
                    | state.wake_automation()
                    | state.refresh_download_limit()
                    | state.refresh_upload_limit();
                state.offer_yield();
                if !due
                    && !state.shutdown
                    && error.is_empty()
                    && state.queue_candidate(None).is_none()
                {
                    if read_only {
                        continue;
                    }
                    if let Some(id) = progress {
                        if let Some(job) = state.jobs.iter().find(|j| j.id == id) {
                            report(Snapshot {
                                changed: Some(Box::new(job.clone())),
                                jobs: Vec::new(),
                                settings: state.settings.clone(),
                                destinations: state.destinations.clone(),
                                saved: false,
                                history: History::default(),
                                proxy: String::new(),
                                http_username: String::new(),
                                has_http_password: false,
                                bt_username: String::new(),
                                has_bt_password: false,
                                ip_filter_count: state.ip_filter.len(),
                                error: String::new(),
                                automation: None,
                                web: None,
                                created: None,
                                finished: None,
                            });
                        }
                        continue;
                    }
                }
                let mut spawned = false;
                while let Some(pos) = state.queue_candidate(None) {
                    let id = state.queue.remove(pos).unwrap();
                    let _active_bt = state
                        .workers
                        .values()
                        .filter(|w| !w.seeding && w.protocol.p2p())
                        .count()
                        + 1;
                    let Some(job) = state.jobs.iter_mut().find(|j| j.id == id) else {
                        continue;
                    };
                    let is_seeding = job.is_seeding_task();
                    if is_seeding && (!state.settings.seeding.enabled || !job.allow_upload) {
                        job.phase = Phase::Done;
                        job.queue_position = 0;
                        job.upload_rate = 0.;
                        let _ = state.db.save(job);
                        continue;
                    }
                    let selected = if is_seeding
                        || (job.host == "demo.ofdown.invalid"
                            && job.url().as_deref() == Ok(sample::URL))
                    {
                        cached_client(&mut local, "direct", None, None)
                    } else {
                        cached_client(
                            &mut state.client,
                            &state.proxy,
                            state
                                .settings
                                .network
                                .http_auth(&state.proxy, &state.credentials),
                            state.settings.network.local_bind_ip(),
                        )
                    };
                    #[cfg(feature = "bt")]
                    let bt_policy = if job.protocol.p2p() {
                        let upload_now = job.allow_upload
                            && (is_seeding || state.settings.seeding.allow_while_downloading);
                        Some(
                            crate::engine::bt::sources::BtPolicy {
                                peer_limit: state
                                    .settings
                                    .network
                                    .effective_bt_peer_limit(_active_bt),
                                proxy_url: match state
                                    .settings
                                    .network
                                    .bt_proxy_url(&state.credentials)
                                {
                                    Ok(url) => url,
                                    Err(e) => {
                                        job.phase = if is_seeding {
                                            Phase::Done
                                        } else {
                                            Phase::Problem
                                        };
                                        job.message = e.clone();
                                        error = state.db.save(job).err().unwrap_or(e);
                                        continue;
                                    }
                                },
                                blocklist_url: state.compiled_blocklist.clone(),
                                ip_filter: state.ip_filter.clone(),
                                filter_trackers: state.settings.network.ip_filter_enabled
                                    && state.settings.network.ip_filter_trackers,
                                socks5h: state.settings.network.bt_proxy == BtProxyMode::Socks5h,
                                upload_enabled: false,
                                listen_port: None,
                                seeding: crate::SeedingOptions::default(),
                            }
                            .with_seeding(
                                &state.settings.seeding,
                                upload_now,
                                job.last_listen_port,
                            ),
                        )
                    } else {
                        None
                    };
                    let client = match selected {
                        Ok(client) => client,
                        Err(e) => {
                            job.phase = if is_seeding {
                                Phase::Done
                            } else {
                                Phase::Problem
                            };
                            job.message = e.clone();
                            error = state.db.save(job).err().unwrap_or(e);
                            continue;
                        }
                    };
                    let db = match Db::open(&root) {
                        Ok(db) => db,
                        Err(e) => {
                            job.phase = if is_seeding {
                                Phase::Done
                            } else {
                                Phase::Problem
                            };
                            job.message = e.clone();
                            error = e;
                            continue;
                        }
                    };
                    job.phase = if is_seeding {
                        Phase::Checking
                    } else {
                        Phase::Connecting
                    };
                    job.queue_position = 0;
                    state.logger.record(
                        "TASK",
                        Some(&job.id),
                        &format!(
                            "开始{} protocol={:?} source={}",
                            if is_seeding { "做种" } else { "连接" },
                            job.protocol,
                            job.url()
                                .map(|u| logging::sanitize_source(&u))
                                .unwrap_or_else(|_| "<unknown>".into())
                        ),
                    );
                    let (stop, rx) = watch::channel(false);
                    let (yield_signal, bt_queue) = watch::channel(BtQueueSignal {
                        options: state.settings.queue,
                        allow_yield: false,
                    });
                    #[cfg(feature = "bt")]
                    let (upload_signal, upload_allowed_rx) = {
                        let initial_up = bt_policy.as_ref().is_some_and(|p| p.upload_enabled);
                        let (tx, rx) = watch::channel(initial_up);
                        (tx, Some(rx))
                    };
                    #[cfg(feature = "bt")]
                    let upload_at_start = bt_policy.as_ref().is_some_and(|p| p.upload_enabled);
                    let limits = Limits {
                        local: Bucket::new(job.limit_kib),
                        global: state.global.clone(),
                        upload_local: Bucket::new(job.upload_limit_kib),
                        upload_global: state.upload_global.clone(),
                        #[cfg(feature = "bt")]
                        bt_queue: Some(bt_queue),
                        #[cfg(feature = "bt")]
                        bt_policy,
                        #[cfg(feature = "bt")]
                        upload_allowed: upload_allowed_rx,
                        logger: Some(state.logger.clone()),
                    };
                    #[cfg(not(feature = "bt"))]
                    drop(bt_queue);
                    state.workers.insert(
                        id,
                        Worker {
                            stop,
                            bucket: limits.local.clone(),
                            yield_signal,
                            #[cfg(feature = "bt")]
                            upload_signal,
                            #[cfg(feature = "bt")]
                            upload_at_start,
                            protocol: job.protocol,
                            host: job.host.clone(),
                            probing: !is_seeding && job.protocol == Protocol::Magnet,
                            seeding: is_seeding,
                        },
                    );
                    spawned = true;
                    let mut j = job.clone();
                    let events = events.clone();
                    let handle = rt.handle().clone();
                    let budget = state.extra.clone();
                    rt.spawn_blocking(move || {
                        let result = run_worker(&mut j, &db, |j| {
                            handle.block_on(engine::run(
                                j,
                                &db,
                                &client,
                                budget,
                                limits,
                                rx,
                                |progress| {
                                    let _ = events
                                        .try_send(Event::Progress(Box::new(progress.clone())));
                                },
                            ))
                        });
                        j.rate = 0.;
                        j.upload_rate = 0.;
                        j.lanes = 0;
                        j.bt = None;
                        j.bt_can_yield = false;
                        if is_seeding {
                            j.phase = Phase::Done;
                            if let Err(e) = result {
                                j.message = e;
                            }
                        } else {
                            match result {
                                Ok(()) if j.phase != Phase::Done => {
                                    j.phase = Phase::Paused;
                                    j.message.clear()
                                }
                                Err(e) if j.phase != Phase::Done => {
                                    j.phase = Phase::Problem;
                                    j.message = e
                                }
                                Err(e) => j.message = e,
                                _ => {}
                            }
                        }
                        let _ = events.send(Event::Finish(Box::new(j)));
                    });
                }
                if spawned {
                    let _ = state.refresh_upload_limit();
                }
                if state.shutdown && state.workers.is_empty() {
                    break;
                }
                if !state.shutdown {
                    state.update_positions();
                    if matches!(delivery, Delivery::Headless | Delivery::Serve) {
                        continue;
                    }
                    report(Snapshot {
                        changed: None,
                        history: state.history.clone(),
                        proxy: state.proxy.clone(),
                        http_username: state.credentials.http_username.clone(),
                        has_http_password: !state.credentials.http_password.is_empty(),
                        bt_username: state.credentials.bt_username.clone(),
                        has_bt_password: !state.credentials.bt_password.is_empty(),
                        ip_filter_count: state.ip_filter.len(),
                        settings: state.settings.clone(),
                        destinations: state.destinations.clone(),
                        automation: Some(Arc::clone(&state.automation_view)),
                        web: Some(state.web_status()),
                        saved: saved && error.is_empty(),
                        jobs: state.jobs.clone(),
                        error,
                        created,
                        finished,
                    })
                }
            }
        });
        Ok(Self {
            runtime,
            root: data_folder,
            tx,
            thread: Some(handle),
            initial_settings,
            initial_destinations,
        })
    }
    pub fn initial_settings(&self) -> Settings {
        self.initial_settings.clone()
    }
    pub fn initial_destinations(&self) -> Arc<SaveOptions> {
        self.initial_destinations.clone()
    }
    /// Receives one explicitly selected browser link at a time, until shutdown.
    pub fn listen(
        &self,
        accept: impl Fn(String, tokio::sync::oneshot::Sender<bool>) + Send + Sync + 'static,
    ) -> Result<()> {
        self.listen_browser(move |incoming, reply| {
            let arg = match incoming {
                bridge::Incoming::Show => String::new(),
                bridge::Incoming::Link(url) | bridge::Incoming::OpenBt(url) => url,
                bridge::Incoming::Download(item) => item.url,
            };
            accept(arg, reply);
        })
    }
    /// 接收结构化浏览器接管请求（含建议文件名、Referer、MIME、大小与自动开始标志）。
    pub fn listen_browser(
        &self,
        accept: impl Fn(bridge::Incoming, tokio::sync::oneshot::Sender<bool>) + Send + Sync + 'static,
    ) -> Result<()> {
        let accept = Arc::new(accept);
        let dl_accept = Arc::clone(&accept);
        self.listen_with_ack(
            move |incoming, reply| accept(incoming, reply),
            move |item, reply| {
                let (tx, rx) = tokio::sync::oneshot::channel();
                dl_accept(bridge::Incoming::Download(item), tx);
                tokio::spawn(async move {
                    let ok = rx.await.unwrap_or(false);
                    let _ = reply.send(if ok {
                        bridge::BrowserAck::Created(String::new())
                    } else {
                        bridge::BrowserAck::Busy
                    });
                });
            },
        )
    }
    /// 桌面端专用：接收带真实写库回执语义的浏览器下载接管请求。
    pub fn listen_with_ack(
        &self,
        accept: impl Fn(bridge::Incoming, tokio::sync::oneshot::Sender<bool>) + Send + Sync + 'static,
        download_accept: impl Fn(
            bridge::BrowserDownload,
            tokio::sync::oneshot::Sender<bridge::BrowserAck>,
        ) + Send
        + Sync
        + 'static,
    ) -> Result<()> {
        let _guard = self.runtime.enter();
        let tx = self.tx.clone();
        let auto_tx = self.tx.clone();
        let web_tx = self.tx.clone();
        let seed_tx = self.tx.clone();
        bridge::listen(
            &self.root,
            accept,
            download_accept,
            move |cmd, reply| {
                let _ = tx.try_send(Event::Control(cmd, reply));
            },
            move |cmd, reply| {
                let _ = auto_tx.try_send(Event::AutomationControl(cmd, reply));
            },
            move |cmd, reply| {
                let _ = web_tx.try_send(Event::WebRpc(cmd, reply));
            },
            move |cmd, reply| {
                let _ = seed_tx.try_send(Event::SeedingControl(cmd, reply));
            },
        )
        .map_err(io)
    }
    /// 浏览器自动接管建任务：等待任务校验与 SQLite 写库完成并返回真实任务 ID，不触发桌面弹窗重置。
    pub fn add_browser_confirmed(
        &self,
        item: bridge::BrowserDownload,
        single: bool,
        folder: PathBuf,
        reply: impl FnOnce(Result<String>) + Send + 'static,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if self
            .tx
            .try_send(Event::AddBrowserConfirmed {
                item,
                single,
                folder,
                reply: tx,
            })
            .is_err()
        {
            reply(Err("任务管理器忙或已退出".into()));
            return;
        }
        self.runtime.spawn(async move {
            let res = rx.await.unwrap_or_else(|_| Err("任务管理器已退出".into()));
            reply(res);
        });
    }
    pub async fn control(&self, cmd: Control) -> Answer {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .try_send(Event::Control(cmd, tx))
            .map_err(|_| "任务管理器忙或已退出")?;
        rx.await.map_err(|_| "任务管理器已退出")?
    }
    pub async fn automation(
        &self,
        cmd: crate::automation::AutomationControl,
    ) -> Result<crate::automation::AutomationReply> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .try_send(Event::AutomationControl(cmd, tx))
            .map_err(|_| "任务管理器忙或已退出")?;
        rx.await.map_err(|_| "任务管理器已退出")?
    }
    pub async fn web(&self, cmd: WebControl) -> Result<WebStatus> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .try_send(Event::WebRpc(cmd, tx))
            .map_err(|_| "任务管理器忙或已退出")?;
        rx.await.map_err(|_| "任务管理器已退出")?
    }
    pub async fn seeding(&self, cmd: crate::SeedingControl) -> Result<crate::SeedingOptions> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .try_send(Event::SeedingControl(cmd, tx))
            .map_err(|_| "任务管理器忙或已退出")?;
        rx.await.map_err(|_| "任务管理器已退出")?
    }
    pub fn discovery(&self) -> Result<Discovery> {
        Db::open(&self.root)?.discovery()
    }
    pub fn preview_feed(
        &self,
        draft: Discovery,
        reply: impl FnOnce(Result<Discovery>) + Send + 'static,
    ) {
        self.runtime.spawn(async move {
            reply(draft.refresh().await);
        });
    }
    pub fn preview_torrent(
        &self,
        raw: String,
        public: bool,
        reply: impl FnOnce(Result<BtPreview>) + Send + 'static,
    ) -> tokio::task::AbortHandle {
        let root = self.root.clone();
        self.runtime
            .spawn(async move { reply(preview_bt(&root, &raw, public).await) })
            .abort_handle()
    }
    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(Event::Input(cmd));
    }
    pub fn shutdown(&mut self) {
        if let Some(t) = self.thread.take() {
            self.send(Command::Shutdown);
            let _ = t.join();
        }
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.shutdown()
    }
}

// A panic in a protocol backend must not leave a permanent queue slot
// or prevent shutdown. Only trust the last durable state after unwinding.
fn run_worker(job: &mut Job, db: &Db, work: impl FnOnce(&mut Job) -> Result<()>) -> Result<()> {
    let original = job.clone();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(job))) {
        Ok(result) => result,
        Err(_) => {
            *job = if let Some(mut stored) = db.get(&original.id) {
                stored.key_dir = original.key_dir;
                stored.order = original.order;
                stored.limit_kib = original.limit_kib;
                stored
            } else {
                original
            };
            if job.phase == Phase::Done
                || (job.phase == Phase::Publishing && publication::recover(job))
            {
                return Ok(());
            }
            Err("传输组件意外退出，已保留上次确认的进度".into())
        }
    }
}

fn cached_client(
    existing: &mut Option<reqwest::Client>,
    proxy: &str,
    auth: Option<(&str, &str)>,
    bind_ip: Option<std::net::IpAddr>,
) -> Result<reqwest::Client> {
    if let Some(client) = existing {
        return Ok(client.clone());
    }
    let client = engine::client_with(proxy, auth, bind_ip)?;
    *existing = Some(client.clone());
    Ok(client)
}

struct Manager {
    automation: crate::automation::AutomationProfile,
    automation_state: crate::automation::AutomationState,
    watch_candidates: Vec<crate::automation::WatchCandidate>,
    automation_fetching: bool,
    automation_notice: String,
    recent_browser: HashMap<String, Instant>,
    rss_next_poll: Option<Instant>,
    watch_next_scan: Option<Instant>,
    automation_view: Arc<crate::automation::AutomationSnapshot>,
    web_profile: WebProfile,
    web_server: Option<WebServerHandle>,
    web_error: String,
    events: mpsc::SyncSender<Event>,
    runtime: tokio::runtime::Handle,
    history: History,
    proxy: String,
    credentials: ProxyCredentials,
    logger: Arc<Logger>,
    compiled_blocklist: Option<String>,
    ip_filter: IpFilterSet,
    client: Option<reqwest::Client>,
    extra: crate::limits::RangeBudget,
    settings: Settings,
    destinations: Arc<SaveOptions>,
    global: Bucket,
    upload_global: Bucket,
    download_limit: (u32, bool),
    upload_limit: (u32, bool),
    upload_session_kib: u32,
    waiting: HashMap<String, Instant>,
    db: Db,
    jobs: Vec<Job>,
    queue: VecDeque<String>,
    workers: HashMap<String, Worker>,
    shutdown: bool,
}

struct Worker {
    stop: watch::Sender<bool>,
    bucket: Bucket,
    yield_signal: watch::Sender<BtQueueSignal>,
    #[cfg(feature = "bt")]
    upload_signal: watch::Sender<bool>,
    #[cfg(feature = "bt")]
    upload_at_start: bool,
    protocol: Protocol,
    host: String,
    probing: bool,
    seeding: bool,
}

#[cfg(test)]
#[test]
fn unexpected_worker_exit_restores_durable_progress() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("data");
    fs::create_dir(&state).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let db = Db::open(&state).unwrap();
    let mut job = Job::prepare(sample::URL, "f.bin", root.path(), "", false, &state, |_| {
        false
    })
    .unwrap();
    job.order = 13;
    job.limit_kib = 128;
    db.save(&job).unwrap();
    let result = run_worker(&mut job, &db, |j| {
        j.bytes = 567;
        j.phase = Phase::Running;
        db.save(j)?;
        j.bytes = 2048;
        j.phase = Phase::Done;
        std::panic::resume_unwind(Box::new(()))
    });
    assert!(result.is_err());
    assert_eq!(
        (job.bytes, job.phase, job.order, job.limit_kib),
        (567, Phase::Running, 13, 128)
    );
    assert_eq!(job.url().unwrap(), sample::URL);
}

#[cfg(all(test, feature = "bt"))]
#[test]
fn queue_limits_and_manual_priority_respect_cooldown() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let profile = root.join("profile");
    #[cfg(unix)]
    platform::private_folder(&profile).unwrap();
    #[cfg(windows)]
    fs::create_dir(&profile).unwrap();
    let magnet = "magnet:?xt=urn:btih:0011223344556677889900112233445566778899";
    let mut running =
        Job::prepare(magnet, "running.bin", root, "", false, &profile, |_| false).unwrap();
    let mut queued =
        Job::prepare(magnet, "queued.bin", root, "", false, &profile, |_| false).unwrap();
    let http = Job::prepare(sample::URL, "sample.bin", root, "", false, &profile, |_| {
        false
    })
    .unwrap();
    running.phase = Phase::Running;
    let id = running.id.clone();
    let other = queued.id.clone();
    let normal = http.id.clone();
    let mut db = Db::open(&profile).unwrap();
    db.insert_batch(std::slice::from_mut(&mut queued)).unwrap();
    let mut state = Manager {
        history: History::default(),
        proxy: String::new(),
        credentials: ProxyCredentials::default(),
        logger: Arc::new(Logger::new(profile.clone(), LogOptions::default())),
        compiled_blocklist: None,
        ip_filter: IpFilterSet::default(),
        client: None,
        extra: crate::limits::RangeBudget::new(4),
        settings: Settings::default(),
        destinations: Arc::default(),
        global: Bucket::new(0),
        upload_global: Bucket::new(0),
        automation: Default::default(),
        automation_state: Default::default(),
        watch_candidates: Vec::new(),
        automation_fetching: false,
        automation_notice: String::new(),
        recent_browser: HashMap::new(),
        rss_next_poll: None,
        watch_next_scan: None,
        automation_view: Default::default(),
        web_profile: Default::default(),
        web_server: None,
        web_error: String::new(),
        events: mpsc::sync_channel(8).0,
        runtime: tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .handle()
            .clone(),
        download_limit: (0, false),
        upload_limit: (0, false),
        upload_session_kib: 0,
        waiting: HashMap::new(),
        db,
        jobs: vec![running, queued, http],
        queue: VecDeque::from([other.clone(), normal.clone()]),
        workers: HashMap::from([(
            id.clone(),
            Worker {
                stop: watch::channel(false).0,
                bucket: Bucket::new(0),
                yield_signal: watch::channel(BtQueueSignal::default()).0,
                upload_signal: watch::channel(false).0,
                upload_at_start: false,
                protocol: Protocol::Magnet,
                host: String::new(),
                probing: false,
                seeding: false,
            },
        )]),
        shutdown: false,
    };
    state.settings.queue.bt_jobs = 1;
    assert_eq!(state.queue_candidate(None), Some(1));
    assert_eq!(state.queue_candidate(Some(&id)), Some(0));
    state.settings.queue.bt_jobs = 2;
    state.settings.queue.magnet_probes = 1;
    state.workers.get_mut(&id).unwrap().probing = true;
    assert_eq!(state.queue_candidate(None), Some(1));
    state.workers.get_mut(&id).unwrap().probing = false;
    assert_eq!(state.queue_candidate(None), Some(0));

    state.queue.pop_front();
    state.jobs[1].phase = Phase::RetryWait;
    state.jobs[1].yielded = true;
    state
        .waiting
        .insert(other.clone(), Instant::now() + Duration::from_secs(60));
    state
        .handle(Event::Input(Command::Prioritize(other.clone())))
        .unwrap();
    assert_eq!(state.queue.front(), Some(&other));
    assert!(!state.waiting.contains_key(&other));
    assert!(!state.jobs[1].yielded);
    state.handle(Event::Input(Command::Toggle(other))).unwrap();
    assert_eq!(state.jobs[1].phase, Phase::Paused);
    assert_eq!(state.queue.front(), Some(&normal));
    assert!(!state.wake_due());
}

impl Manager {
    fn prepare_archive(&self, job: &mut Job) {
        if job.protocol == Protocol::Torrent {
            job.finish_torrent_in
                .clone_from(&self.destinations.torrent_on_finish);
        }
    }

    fn archive_on_add(&self, _job: &mut Job) {
        #[cfg(feature = "bt")]
        if _job.protocol == Protocol::Torrent
            && let Some(dir) = &self.destinations.torrent_on_add
            && let Err(err) = engine::bt::archive_input(_job, dir)
        {
            _job.archive_notice = format!("添加时种子副本未保存 · {err}");
            let _ = self.db.save(_job);
        }
    }

    fn control(&mut self, cmd: Control) -> Answer {
        let id = match cmd {
            Control::List { offset, count } => {
                let rows = self.db.list(offset, count)?;
                return Ok(rows
                    .iter()
                    .map(|stored| {
                        Status::from(
                            self.jobs
                                .iter()
                                .find(|j| j.id == stored.id)
                                .unwrap_or(stored),
                        )
                    })
                    .collect());
            }
            Control::Add {
                input,
                folder,
                name,
                sha256,
                single,
                at,
                seed,
            } => {
                let id = self
                    .handle(Event::Input(
                        Command::Add {
                            url: input,
                            folder,
                            name,
                            expected: sha256,
                            single,
                        }
                        .at(at),
                    ))?
                    .ok_or("未创建任务")?;
                if seed {
                    self.set_upload_allowed(&id, true)?;
                }
                id
            }
            Control::AddBt {
                input,
                folder,
                name,
                sha256,
                selection,
                public,
                paused,
                at,
                seed,
            } => {
                let id = self
                    .handle(Event::Input(
                        Command::AddBt {
                            url: input,
                            folder,
                            name,
                            expected: sha256,
                            selection,
                            public,
                            paused,
                        }
                        .at(at),
                    ))?
                    .ok_or("未创建任务")?;
                if seed {
                    self.set_upload_allowed(&id, true)?;
                }
                id
            }
            Control::AddHttp {
                input,
                folder,
                name,
                sha256,
                range_limit,
                at,
            } => self
                .handle(Event::Input(
                    Command::AddHttp {
                        url: input,
                        folder,
                        name,
                        expected: sha256,
                        range_limit,
                    }
                    .at(at),
                ))?
                .ok_or("未创建任务")?,
            Control::Status(id) => id,
            Control::Prioritize(id) => {
                self.handle(Event::Input(Command::Prioritize(id.clone())))?;
                self.update_positions();
                id
            }
            Control::SetUploadAllowed { id, allowed } => {
                self.handle(Event::Input(Command::SetUploadAllowed {
                    id: id.clone(),
                    allowed,
                }))?;
                id
            }
            Control::Seed(id) => {
                self.handle(Event::Input(Command::Seed(id.clone())))?;
                id
            }
            Control::StopSeed(id) => {
                self.handle(Event::Input(Command::StopSeed(id.clone())))?;
                id
            }
            Control::Pause(ref id) | Control::Resume(ref id) => {
                let j = self.jobs.iter().find(|j| j.id == *id).ok_or("未找到任务")?;
                let pause = matches!(cmd, Control::Pause(_));
                if j.is_seeding_task() {
                    if pause
                        && matches!(
                            j.phase,
                            Phase::Seeding | Phase::Queued | Phase::Checking | Phase::Connecting
                        )
                    {
                        self.handle(Event::Input(Command::StopSeed(id.clone())))?;
                        id.clone()
                    } else {
                        return Err("已完成任务请使用做种控制命令".into());
                    }
                } else {
                    match (pause, j.phase) {
                        (
                            true,
                            Phase::Running
                            | Phase::Queued
                            | Phase::Connecting
                            | Phase::RetryWait
                            | Phase::Scheduled,
                        ) if !j.needs_restart() => (),
                        (false, Phase::Paused | Phase::Problem) => (),
                        _ => return Err("该状态无法安全执行此操作".into()),
                    }
                    self.handle(Event::Input(Command::Toggle(id.clone())))?;
                    id.clone()
                }
            }
        };
        self.jobs
            .iter()
            .find(|j| j.id == id)
            .map(Status::from)
            .or_else(|| self.db.get(&id).as_ref().map(Status::from))
            .map(|s| vec![s])
            .ok_or_else(|| "未找到任务".into())
    }
    fn history(&mut self, filter: HistoryFilter) -> Result<()> {
        let (history, done) = self.db.history(filter)?;
        self.history = history;
        self.jobs
            .retain(|j| j.phase != Phase::Done || self.workers.contains_key(&j.id));
        self.jobs.extend(
            done.into_iter()
                .filter(|j| !self.workers.contains_key(&j.id)),
        );
        self.jobs
            .sort_unstable_by_key(|j| std::cmp::Reverse(j.order));
        Ok(())
    }
    fn update_positions(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        let positions: HashMap<_, _> = self
            .queue
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i + 1))
            .collect();
        for j in &mut self.jobs {
            j.queue_position = positions.get(j.id.as_str()).copied().unwrap_or_default();
        }
    }
    fn queue_candidate(&self, freed: Option<&str>) -> Option<usize> {
        if self.shutdown || self.queue.is_empty() {
            return None;
        }
        let active = self
            .workers
            .iter()
            .filter(|(id, _)| freed != Some(id.as_str()))
            .map(|(_, worker)| worker)
            .collect::<Vec<_>>();
        let dl_total = active.iter().filter(|w| !w.seeding).count();
        let dl_bt = active
            .iter()
            .filter(|w| !w.seeding && w.protocol.p2p())
            .count();
        let probes = active.iter().filter(|w| !w.seeding && w.probing).count();
        let active_seeds = active.iter().filter(|w| w.seeding).count();
        let options = self.settings.queue;
        self.queue.iter().position(|id| {
            let Some(job) = self.jobs.iter().find(|j| j.id == *id) else {
                return true;
            };
            if job.is_seeding_task() {
                self.settings.seeding.enabled
                    && job.allow_upload
                    && active_seeds < self.settings.seeding.max_active_seeds as usize
            } else {
                if dl_total >= self.settings.concurrent as usize {
                    return false;
                }
                if job.protocol.p2p() {
                    (options.bt_jobs == 0 || dl_bt < options.bt_jobs as usize)
                        && (job.protocol != Protocol::Magnet
                            || probes < options.magnet_probes as usize)
                } else {
                    active
                        .iter()
                        .filter(|w| !w.seeding && !w.protocol.p2p() && w.host == job.host)
                        .count()
                        < 2
                }
            }
        })
    }
    fn offer_yield(&self) {
        let selected = if !self.shutdown
            && self.settings.queue.yield_slow
            && self.download_limit.0 == 0
            && !self.queue.is_empty()
            && self.queue_candidate(None).is_none()
        {
            self.jobs
                .iter()
                .rev()
                .find(|j| {
                    j.phase == Phase::Running
                        && j.bt_can_yield
                        && j.limit_kib == 0
                        && self.workers.contains_key(&j.id)
                        && self.queue_candidate(Some(&j.id)).is_some()
                })
                .map(|j| j.id.as_str())
        } else {
            None
        };
        for (id, worker) in &self.workers {
            if worker.protocol.p2p() {
                let signal = BtQueueSignal {
                    options: self.settings.queue,
                    allow_yield: selected == Some(id.as_str()),
                };
                worker.yield_signal.send_if_modified(|old| {
                    if signal == *old {
                        return false;
                    }
                    *old = signal;
                    true
                });
            }
        }
    }
    fn refresh_download_limit(&mut self) -> bool {
        let active = self.settings.active_download_limit();
        if active == self.download_limit {
            return false;
        }
        if active.0 != self.download_limit.0 {
            self.global.change(active.0);
        }
        self.download_limit = active;
        true
    }
    fn active_upload_session_kib(&self, active_upload_limit_kib: u32) -> u32 {
        if active_upload_limit_kib == 0 || !self.settings.seeding.enabled {
            return 0;
        }
        let active_uploaders = self
            .jobs
            .iter()
            .filter(|j| {
                self.workers.get(&j.id).is_some_and(|w| {
                    j.allow_upload && (w.seeding || self.settings.seeding.allow_while_downloading)
                })
            })
            .count();
        if active_uploaders <= 1 {
            active_upload_limit_kib
        } else {
            crate::SeedingOptions::per_session_upload_bps(active_upload_limit_kib, active_uploaders)
                .map(|n| (n.get() / 1024).max(4))
                .unwrap_or(0)
        }
    }
    fn refresh_upload_limit(&mut self) -> bool {
        let active = self.settings.active_upload_limit();
        let desired_kib = self.active_upload_session_kib(active.0);
        let changed = active != self.upload_limit || self.upload_session_kib != desired_kib;
        if self.upload_session_kib != desired_kib {
            self.upload_global.change(desired_kib);
            self.upload_session_kib = desired_kib;
        }
        self.upload_limit = active;
        changed
    }
    fn find_or_load_job_index(&mut self, id: &str) -> Result<usize> {
        if let Some(pos) = self.jobs.iter().position(|j| j.id == id) {
            return Ok(pos);
        }
        if let Some(job) = self.db.get(id) {
            self.jobs.push(job);
            return Ok(self.jobs.len() - 1);
        }
        Err("未找到任务".into())
    }
    fn set_upload_allowed(&mut self, id: &str, allowed: bool) -> Result<()> {
        let idx = self.find_or_load_job_index(id)?;
        if !self.jobs[idx].protocol.p2p() {
            return Err("仅 BT / 磁力任务支持设置上传与做种权限".into());
        }
        let mut updated = self.jobs[idx].clone();
        updated.allow_upload = allowed;
        self.db.save(&updated)?;
        self.jobs[idx] = updated;
        self.logger.record(
            "SEED",
            Some(id),
            &format!("更新任务上传权限 allow_upload={allowed}"),
        );
        if !allowed
            && (self.workers.get(id).is_some_and(|w| w.seeding)
                || (self.jobs[idx].is_seeding_task() && self.jobs[idx].phase == Phase::Queued))
        {
            self.stop_seeding(id)?;
        }
        self.sync_bt_uploads();
        let _ = self.refresh_upload_limit();
        Ok(())
    }
    /// 实时将最新上传授权（单任务、全局做种开关、边下边传开关）同步给所有活跃 BT 会话。
    fn sync_bt_uploads(&mut self) {
        #[cfg(not(feature = "bt"))]
        {
            return;
        }
        #[cfg(feature = "bt")]
        {
            for job in &mut self.jobs {
                let Some(worker) = self.workers.get(&job.id) else {
                    continue;
                };
                if !worker.protocol.p2p() {
                    continue;
                }
                let allowed = self.settings.seeding.enabled
                    && job.allow_upload
                    && (worker.seeding || self.settings.seeding.allow_while_downloading);
                worker.upload_signal.send_if_modified(|old| {
                    if *old == allowed {
                        false
                    } else {
                        *old = allowed;
                        true
                    }
                });
                if !allowed && worker.seeding && job.phase != Phase::Pausing {
                    job.phase = Phase::Pausing;
                    job.rate = 0.;
                    job.upload_rate = 0.;
                    job.bt = None;
                    let _ = worker.stop.send(true);
                } else if !allowed && !worker.seeding && worker.upload_at_start {
                    job.upload_rate = 0.;
                }
            }
        }
    }
    fn start_seeding(&mut self, id: &str) -> Result<()> {
        if !self.settings.seeding.enabled {
            return Err("请先在「设置 -> BT 与磁力 -> 做种设置」中启用做种与上传开关".into());
        }
        let idx = self.find_or_load_job_index(id)?;
        let job = &self.jobs[idx];
        if !job.protocol.p2p() {
            return Err("仅 BT / 磁力任务支持做种".into());
        }
        if job.completed_at.is_none() {
            return Err("任务尚未下载完成，无法启动只读做种".into());
        }
        if !job.seed_ready {
            return Err("该任务为部分选文件或旧版历史记录，缺少完整种子做种缓存".into());
        }
        if self.workers.get(id).is_some_and(|w| w.seeding) || self.queue.iter().any(|x| x == id) {
            return Ok(());
        }
        if job.phase != Phase::Done {
            return Err("当前任务状态无法启动做种".into());
        }
        let mut updated = job.clone();
        updated.allow_upload = true;
        updated.phase = Phase::Queued;
        updated.rate = 0.;
        updated.upload_rate = 0.;
        updated.message.clear();
        self.db.save(&updated)?;
        self.jobs[idx] = updated;
        self.queue.push_back(id.to_owned());
        self.logger.record("SEED", Some(id), "手动加入做种队列");
        Ok(())
    }
    fn stop_seeding(&mut self, id: &str) -> Result<()> {
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
            return Err("未找到任务".into());
        };
        if let Some(worker) = self.workers.get(id) {
            if !worker.seeding {
                return Err("该任务当前并非独立做种状态".into());
            }
            job.phase = Phase::Pausing;
            job.rate = 0.;
            job.upload_rate = 0.;
            job.bt = None;
            let _ = worker.stop.send(true);
            return Ok(());
        }
        if job.is_seeding_task() && job.phase == Phase::Queued {
            self.queue.retain(|x| x != id);
            job.queue_position = 0;
            job.phase = Phase::Done;
            job.rate = 0.;
            job.upload_rate = 0.;
            job.message = "已停止做种".into();
            self.db.save(job)?;
            return Ok(());
        }
        if job.is_seeding_task() && matches!(job.phase, Phase::Done | Phase::Pausing) {
            return Ok(());
        }
        Err("该任务当前未在做种".into())
    }
    fn save_seeding_options(
        &mut self,
        opts: crate::SeedingOptions,
    ) -> Result<crate::SeedingOptions> {
        opts.validate()?;
        let mut updated = self.settings.clone();
        updated.seeding = opts;
        self.db.configure(updated.clone(), &self.proxy)?;
        self.settings = updated;
        self.sync_config_file();
        self.reconcile_seeding()?;
        self.logger.record(
            "SEED",
            None,
            &format!(
                "保存做种设置 enabled={} while_dl={} after_finish={} up_kib={} alt_up_kib={} max_seeds={} listen={} port={}",
                self.settings.seeding.enabled,
                self.settings.seeding.allow_while_downloading,
                self.settings.seeding.seed_after_finish,
                self.settings.seeding.global_upload_kib,
                self.settings.seeding.alternate_upload_kib,
                self.settings.seeding.max_active_seeds,
                self.settings.seeding.listen_enabled,
                self.settings.seeding.listen_port,
            ),
        );
        Ok(self.settings.seeding.clone())
    }
    fn reconcile_seeding(&mut self) -> Result<()> {
        if !self.settings.seeding.enabled {
            let queued_seeds: Vec<String> = self
                .jobs
                .iter()
                .filter(|j| j.is_seeding_task() && j.phase == Phase::Queued)
                .map(|j| j.id.clone())
                .collect();
            for id in queued_seeds {
                self.queue.retain(|x| x != &id);
                if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                    job.queue_position = 0;
                    job.phase = Phase::Done;
                    job.upload_rate = 0.;
                    job.message = "已关闭全局做种，自动停止做种".into();
                    self.db.save(job)?;
                }
            }
            for job in &mut self.jobs {
                if let Some(worker) = self.workers.get(&job.id)
                    && worker.seeding
                {
                    job.phase = Phase::Pausing;
                    job.rate = 0.;
                    job.upload_rate = 0.;
                    job.bt = None;
                    let _ = worker.stop.send(true);
                }
            }
        }
        self.sync_bt_uploads();
        let _ = self.refresh_upload_limit();
        Ok(())
    }
    fn next_wake(&self) -> Option<Duration> {
        if self.shutdown {
            return None;
        }
        let retry = self.waiting.values().min().map(|next| {
            next.saturating_duration_since(Instant::now())
                .min(Duration::from_secs(1))
        });
        let scheduled = self.jobs.iter().filter_map(|j| j.start_at).min().map(|at| {
            let seconds = (at - chrono::Utc::now().timestamp()).clamp(0, 30);
            Duration::from_secs(seconds as u64)
        });
        let rate = (self.settings.rate_plan.mode == RateMode::Schedule).then(|| {
            use chrono::Timelike;
            Duration::from_secs(u64::from(60 - chrono::Local::now().second()))
        });
        let rss = (!self.automation_fetching)
            .then_some(self.rss_next_poll)
            .flatten()
            .map(|next| {
                next.saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(60))
            });
        let watch = self.watch_next_scan.map(|next| {
            next.saturating_duration_since(Instant::now())
                .min(Duration::from_secs(10))
        });
        retry
            .into_iter()
            .chain(scheduled)
            .chain(rate)
            .chain(rss)
            .chain(watch)
            .min()
    }
    fn default_fallback_folder(&self) -> PathBuf {
        crate::config::default_download_folder(self.db.root())
    }
    /// 将当前全部非敏感有效设置原子同步到 `<数据目录>/config.json`，始终输出完整显式值。
    fn sync_config_file(&self) {
        let root = self.db.root();
        let discovery = self.db.discovery().unwrap_or_default();
        let theme_dark = crate::config::read_dark_theme(root);
        let cfg = crate::config::AppConfig::from_state(
            root,
            &self.settings,
            &self.destinations,
            &self.proxy,
            &discovery,
            &self.automation,
            &self.web_profile.options,
            theme_dark,
        );
        if let Err(err) = cfg.save_atomic(root) {
            self.logger
                .record("SETTINGS", None, &format!("写入 config.json 失败: {err}"));
        }
    }
    fn active_bt_hashes(&self) -> std::collections::HashSet<String> {
        self.jobs
            .iter()
            .filter(|j| !j.resource.is_empty())
            .map(|j| j.resource.to_ascii_lowercase())
            .collect()
    }
    fn refresh_automation_view(&mut self) {
        self.automation_view = Arc::new(crate::automation::AutomationSnapshot {
            profile: self.automation.clone(),
            state: self.automation_state.clone(),
            watch_candidates: self.watch_candidates.clone(),
            fetching: self.automation_fetching,
            last_notice: self.automation_notice.clone(),
        });
    }
    fn automation_report(&self) -> crate::automation::AutomationReport {
        self.automation_state
            .build_report(&self.automation, self.watch_candidates.clone())
    }
    fn enqueue_planned_jobs_with_state(
        &mut self,
        planned: Vec<crate::automation::PlannedAutomationJob>,
        state_to_commit: Option<&crate::automation::AutomationState>,
    ) -> Result<Vec<String>> {
        if planned.is_empty() {
            return Ok(Vec::new());
        }
        let mut jobs = Vec::with_capacity(planned.len());
        let mut ids = Vec::with_capacity(planned.len());
        let mut active_ids = Vec::new();
        for item in &planned {
            let mut j = Job::prepare_with_automation(
                &item.source_url,
                &item.name,
                &item.base_folder,
                (!item.category.is_empty()).then_some(item.category.as_str()),
                self.settings
                    .categorize
                    .then_some(self.destinations.category_group.as_str()),
                item.content_layout,
                self.db.root(),
                |path| {
                    self.jobs
                        .iter()
                        .chain(&jobs)
                        .any(|other| other.phase != Phase::Done && other.target() == path)
                },
            )?;
            if item.paused {
                j.phase = Phase::Paused;
            }
            self.prepare_archive(&mut j);
            ids.push(j.id.clone());
            if !item.paused {
                active_ids.push(j.id.clone());
            }
            jobs.push(j);
        }
        if let Some(state) = state_to_commit {
            self.db.insert_automation_batch(&mut jobs, state)?;
        } else {
            self.db.insert_batch(&mut jobs)?;
        }
        for job in &mut jobs {
            self.archive_on_add(job);
        }
        self.queue.extend(active_ids);
        self.jobs.splice(0..0, jobs.into_iter().rev());
        Ok(ids)
    }
    fn spawn_rss_fetch(
        &mut self,
        run_rules: bool,
        allow_disabled_feeds: bool,
        reply: Option<tokio::sync::oneshot::Sender<Result<crate::automation::AutomationReply>>>,
    ) {
        if self.automation_fetching {
            if let Some(tx) = reply {
                let _ = tx.send(Err("正在刷新 RSS 订阅，请稍候".into()));
            }
            return;
        }
        let feeds: Vec<_> = self
            .automation
            .rss
            .feeds
            .iter()
            .filter(|f| f.enabled || allow_disabled_feeds)
            .cloned()
            .collect();
        if feeds.is_empty() {
            self.rss_next_poll = self.automation.rss.enabled.then(|| {
                Instant::now()
                    + Duration::from_secs(u64::from(self.automation.rss.refresh_minutes) * 60)
            });
            self.automation_notice = "当前没有可刷新的 RSS 订阅源".into();
            self.refresh_automation_view();
            if let Some(tx) = reply {
                let _ = tx.send(Ok(crate::automation::AutomationReply::Report(
                    self.automation_report(),
                )));
            }
            return;
        }
        let client = match cached_client(
            &mut self.client,
            &self.proxy,
            self.settings
                .network
                .http_auth(&self.proxy, &self.credentials),
            self.settings.network.local_bind_ip(),
        ) {
            Ok(c) => c,
            Err(e) => {
                self.automation_notice = e.clone();
                self.refresh_automation_view();
                if let Some(tx) = reply {
                    let _ = tx.send(Err(e));
                }
                return;
            }
        };
        let max_articles = self.automation.rss.max_articles_per_feed;
        let events = self.events.clone();
        self.automation_fetching = true;
        self.automation_notice = format!("正在刷新 {} 个 RSS 订阅源...", feeds.len());
        self.rss_next_poll = self.automation.rss.enabled.then(|| {
            Instant::now()
                + Duration::from_secs(u64::from(self.automation.rss.refresh_minutes) * 60)
        });
        self.refresh_automation_view();
        self.runtime.spawn(async move {
            // 有界并发刷新（最多 4 路并发 + 整体 35s 截止），避免多源慢响应阻塞 CLI/桥接等待。
            let sem = Arc::new(tokio::sync::Semaphore::new(4));
            let total_feeds = feeds.len();
            let mut set = tokio::task::JoinSet::new();
            for feed in feeds {
                let permit_sem = Arc::clone(&sem);
                let client = client.clone();
                set.spawn(async move {
                    let Ok(_permit) = permit_sem.acquire_owned().await else {
                        return (
                            feed.id,
                            chrono::Utc::now().timestamp(),
                            Err("RSS 刷新取消".into()),
                        );
                    };
                    let ts = chrono::Utc::now().timestamp();
                    let res = match tokio::time::timeout(
                        Duration::from_secs(15),
                        crate::automation::fetch_rss_feed(&client, &feed, max_articles),
                    )
                    .await
                    {
                        Ok(r) => r,
                        Err(_) => Err("RSS 订阅请求超时".into()),
                    };
                    (feed.id, ts, res)
                });
            }
            let mut results = Vec::with_capacity(total_feeds);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
            loop {
                match tokio::time::timeout_at(deadline, set.join_next()).await {
                    Ok(Some(Ok(item))) => results.push(item),
                    Ok(Some(Err(_))) => continue,
                    Ok(None) => break,
                    Err(_) => {
                        set.abort_all();
                        break;
                    }
                }
            }
            let _ = tokio::task::spawn_blocking(move || {
                let _ = events.send(Event::RssFetched {
                    results,
                    run_rules,
                    reply,
                });
            })
            .await;
        });
    }
    fn run_watch_cycle(&mut self, import: bool) -> Result<(usize, usize)> {
        let hashes = self.active_bt_hashes();
        let candidates = crate::automation::scan_watch_folders_cursor(
            &self.automation.watch,
            &mut self.automation_state,
            &hashes,
        );
        let found = candidates.len();
        let mut imported = 0usize;
        let mut errors = Vec::new();
        if import {
            let fallback = self.default_fallback_folder();
            let mut planned = Vec::new();
            let mut fingerprints = Vec::new();
            for cand in &candidates {
                if cand.already_seen {
                    continue;
                }
                match crate::automation::job_from_watch(cand, &self.destinations, &fallback) {
                    Ok(job) => {
                        fingerprints.push(cand.fingerprint.clone());
                        planned.push(job);
                    }
                    Err(err) => {
                        errors.push(format!("{}：{err}", cand.file_name));
                    }
                }
            }
            if !planned.is_empty() {
                let mut next_state = self.automation_state.clone();
                for fp in fingerprints {
                    next_state.record_watch_seen(&fp);
                }
                imported = self
                    .enqueue_planned_jobs_with_state(planned, Some(&next_state))?
                    .len();
                self.automation_state = next_state;
            } else {
                let _ = self.db.save_automation_state(&self.automation_state);
            }
        } else {
            let _ = self.db.save_automation_state(&self.automation_state);
        }
        let post_hashes = self.active_bt_hashes();
        self.watch_candidates = crate::automation::scan_watch_folders(
            &self.automation.watch,
            &self.automation_state,
            &post_hashes,
        );
        self.automation_notice = if !errors.is_empty() {
            format!(
                "监控扫描完成：发现 {found} 项，导入 {imported} 项，跳过 {} 项（{}）",
                errors.len(),
                errors[0]
            )
        } else if import {
            format!("监控扫描完成：发现 {found} 项，新导入 {imported} 项")
        } else {
            format!("监控扫描完成：当前目录共 {found} 个待添种子")
        };
        if !errors.is_empty() {
            self.logger.record(
                "WATCH",
                None,
                &format!("监控目录跳过异常项: {}", errors.join("；")),
            );
        }
        self.refresh_automation_view();
        Ok((found, imported))
    }
    fn wake_automation(&mut self) -> bool {
        if self.shutdown {
            return false;
        }
        let now = Instant::now();
        let mut changed = false;
        if self.automation.rss.enabled
            && !self.automation_fetching
            && self.rss_next_poll.is_some_and(|at| at <= now)
        {
            self.spawn_rss_fetch(self.automation.rss.auto_download_enabled, false, None);
            changed = true;
        }
        if self.automation.watch.enabled && self.watch_next_scan.is_some_and(|at| at <= now) {
            self.watch_next_scan = Some(now + Duration::from_secs(10));
            match self.run_watch_cycle(true) {
                Ok((_, imported)) => {
                    if imported > 0 {
                        self.logger.record(
                            "WATCH",
                            None,
                            &format!("监控目录自动导入 {imported} 个种子"),
                        );
                    }
                    changed = true;
                }
                Err(e) => {
                    self.automation_notice = e;
                    self.refresh_automation_view();
                    changed = true;
                }
            }
        }
        changed
    }
    fn import_rules_into_profile(&mut self, raw_json: &str) -> Result<(usize, usize)> {
        let imported = crate::automation::import_rules_json(raw_json)?;
        let count = imported.len();
        let rebind_count = imported.iter().filter(|r| r.needs_feed_rebind).count();
        let mut next = self.automation.clone();
        for rule in imported {
            if let Some(slot) = next.rules.iter_mut().find(|r| r.id == rule.id) {
                *slot = rule;
            } else {
                if next.rules.len() >= crate::automation::MAX_RSS_RULES {
                    return Err(format!(
                        "规则总数不能超过 {} 条",
                        crate::automation::MAX_RSS_RULES
                    ));
                }
                next.rules.push(rule);
            }
        }
        let validated = next.normalized(&self.automation)?;
        self.db.save_automation_profile(&validated)?;
        self.automation = validated;
        self.automation_notice = if rebind_count > 0 {
            format!(
                "已导入 {count} 条规则（当前共 {} 条），其中 {rebind_count} 条需重新关联本地订阅源后生效",
                self.automation.rules.len()
            )
        } else {
            format!(
                "已导入 {count} 条规则（当前共 {} 条）",
                self.automation.rules.len()
            )
        };
        self.refresh_automation_view();
        Ok((count, self.automation.rules.len()))
    }
    fn handle_automation_control(
        &mut self,
        cmd: crate::automation::AutomationControl,
        reply: tokio::sync::oneshot::Sender<Result<crate::automation::AutomationReply>>,
    ) {
        use crate::automation::{AutomationControl, AutomationReply};
        match cmd {
            AutomationControl::Status => {
                let _ = reply.send(Ok(AutomationReply::Report(self.automation_report())));
            }
            AutomationControl::RefreshRss { run_rules } => {
                let auto_rules = run_rules && self.automation.rss.auto_download_enabled;
                self.spawn_rss_fetch(auto_rules, false, Some(reply));
            }
            AutomationControl::ExportRules => {
                let res = crate::automation::export_rules_json(&self.automation.rules)
                    .map(AutomationReply::RulesJson);
                let _ = reply.send(res);
            }
            AutomationControl::ImportRules { raw_json } => {
                let res = self
                    .import_rules_into_profile(&raw_json)
                    .map(|(imported, total)| AutomationReply::Imported { imported, total });
                let _ = reply.send(res);
            }
            AutomationControl::ScanWatch { import } => {
                let res = self
                    .run_watch_cycle(import)
                    .map(|_| AutomationReply::Report(self.automation_report()));
                let _ = reply.send(res);
            }
        }
    }
    fn start_web_server(&mut self) -> Result<()> {
        if let Some(mut old) = self.web_server.take() {
            old.stop(&self.runtime);
        }
        let srv = WebServerHandle::start(
            &self.runtime,
            &self.web_profile,
            self.events.clone(),
            self.logger.clone(),
        )?;
        self.web_server = Some(srv);
        self.web_error.clear();
        Ok(())
    }
    fn web_status(&self) -> WebStatus {
        let (active_sessions, banned_clients) = self
            .web_server
            .as_ref()
            .map(|s| s.metrics())
            .unwrap_or((0, 0));
        let listening = self.web_server.is_some();
        let listen_addr = self
            .web_server
            .as_ref()
            .map(|s| s.listen_addr.to_string())
            .unwrap_or_else(|| {
                format!(
                    "{}:{}",
                    self.web_profile.options.bind_ip, self.web_profile.options.port
                )
            });
        let scheme = if self.web_profile.options.https {
            "https"
        } else {
            "http"
        }
        .to_string();
        WebStatus {
            options: self.web_profile.options.clone(),
            has_password: self.web_profile.has_password(),
            listening,
            listen_addr,
            scheme,
            active_sessions,
            banned_clients,
            error: self.web_error.clone(),
        }
    }
    fn apply_web_profile(&mut self, mut next: WebProfile) -> Result<WebStatus> {
        next.options = next.options.normalized(next.has_password())?;
        self.db.save_web_profile(&next)?;
        if let Some(mut old) = self.web_server.take() {
            old.stop(&self.runtime);
            if !next.options.enabled {
                self.logger
                    .record("WEB", None, "Web 管理已停用并关闭监听端口");
            }
        }
        self.web_profile = next;
        self.sync_config_file();
        self.web_error.clear();
        if self.web_profile.options.enabled
            && !self.shutdown
            && let Err(e) = self.start_web_server()
        {
            self.logger
                .record("WEB", None, &format!("应用 Web 管理配置后启动失败: {e}"));
            self.web_error = e.clone();
            return Err(e);
        }
        Ok(self.web_status())
    }
    fn handle_web_rpc(&mut self, cmd: WebControl) -> Result<WebStatus> {
        match cmd {
            WebControl::Status => Ok(self.web_status()),
            WebControl::SetEnabled(enabled) => {
                let mut next = self.web_profile.clone();
                next.options.enabled = enabled;
                self.apply_web_profile(next)
            }
            WebControl::SetPassword(raw) => {
                if raw.is_empty() {
                    return Err("Web 管理密码不能为空".into());
                }
                let mut next = self.web_profile.clone();
                next.set_password(&raw)?;
                self.apply_web_profile(next)
            }
            WebControl::SaveProfile {
                options,
                new_password,
            } => {
                let mut next = self.web_profile.clone();
                if let Some(pw) = new_password.filter(|s| !s.is_empty()) {
                    next.set_password(&pw)?;
                }
                next.options = *options;
                self.apply_web_profile(next)
            }
        }
    }
    fn handle_web_command(&mut self, cmd: WebCommand) -> Result<serde_json::Value> {
        match cmd {
            WebCommand::Tasks { query, group, page } => {
                // 直接基于 SQLite 有界分页查询已完成历史，与桌面当前页码/筛选以及 serve 模式彻底解耦。
                let history_total = self.db.history_count("", "")?;
                let (done_jobs, eff_page, pages) = if group == 0 || group == 4 {
                    let (hist, rows) = self.db.history(HistoryFilter {
                        query: query.clone(),
                        kind: String::new(),
                        oldest: false,
                        page,
                    })?;
                    (rows, hist.filter.page, hist.pages())
                } else {
                    (Vec::new(), 0, 1)
                };
                let payload = WebTasksResponse::from_parts(
                    &self.jobs,
                    &done_jobs,
                    history_total,
                    eff_page,
                    pages,
                    &query,
                    group,
                );
                serde_json::to_value(payload).map_err(|_| "序列化任务列表失败".into())
            }
            WebCommand::Add { url, single } => {
                let folder = self
                    .destinations
                    .default_folder
                    .clone()
                    .unwrap_or_else(|| self.default_fallback_folder());
                let mut name = crate::suggested_name(&url);
                if name.is_empty() {
                    name = "download".into();
                }
                let id = self
                    .handle(Event::Input(Command::Add {
                        single,
                        url,
                        name,
                        folder,
                        expected: String::new(),
                    }))?
                    .ok_or("未创建任务")?;
                Ok(serde_json::json!({ "ok": true, "id": id }))
            }
            WebCommand::Pause(id) => {
                let j = self.jobs.iter().find(|j| j.id == id).ok_or("未找到任务")?;
                if !j.can_pause() {
                    return Err(j
                        .pause_disabled_reason()
                        .unwrap_or("当前状态不可暂停")
                        .into());
                }
                if j.is_seeding_task() {
                    self.handle(Event::Input(Command::StopSeed(id.clone())))?;
                } else {
                    self.handle(Event::Input(Command::Toggle(id.clone())))?;
                }
                Ok(serde_json::json!({ "ok": true, "id": id }))
            }
            WebCommand::Resume(id) => {
                let j = self.jobs.iter().find(|j| j.id == id).ok_or("未找到任务")?;
                if !j.can_resume() {
                    return Err("当前状态不可恢复".into());
                }
                self.handle(Event::Input(Command::Toggle(id.clone())))?;
                Ok(serde_json::json!({ "ok": true, "id": id }))
            }
            WebCommand::Prioritize(id) => {
                self.handle(Event::Input(Command::Prioritize(id.clone())))?;
                self.update_positions();
                Ok(serde_json::json!({ "ok": true, "id": id }))
            }
            WebCommand::Remove(id) => {
                let in_mem = self.jobs.iter().any(|j| j.id == id);
                if in_mem {
                    self.handle(Event::Input(Command::Remove(id.clone())))?;
                } else if let Some(job) = self.db.get(&id)
                    && job.phase == Phase::Done
                {
                    self.db.remove(&id)?;
                    let _ = self.history(self.history.filter.clone());
                } else {
                    return Err("未找到任务".into());
                }
                Ok(serde_json::json!({ "ok": true, "id": id }))
            }
        }
    }
    fn wake_due(&mut self) -> bool {
        let mut changed = false;
        let now = Instant::now();
        let time = chrono::Utc::now().timestamp();
        for job in self.jobs.iter_mut().rev() {
            if !self.shutdown
                && job.phase == Phase::Scheduled
                && job.start_at.is_some_and(|at| at <= time)
            {
                job.phase = Phase::Queued;
                job.start_at = None;
                self.queue.push_back(job.id.clone());
                changed = true;
            }
            if let Some(at) = self.waiting.get(&job.id) {
                if *at <= now {
                    self.waiting.remove(&job.id);
                    job.phase = Phase::Queued;
                    job.yielded = false;
                    job.remaining = 0;
                    job.message.clear();
                    self.queue.push_back(job.id.clone());
                    changed = true;
                } else {
                    let remaining = (*at - now).as_secs() + 1;
                    changed |= job.remaining != remaining;
                    job.remaining = remaining;
                }
            }
        }
        changed
    }
    fn handle(&mut self, event: Event) -> Result<Option<String>> {
        let (event, start_at) = match event {
            Event::Input(Command::Scheduled { at, task })
                if matches!(
                    *task,
                    Command::Add { .. }
                        | Command::AddBrowser { .. }
                        | Command::AddHttp { .. }
                        | Command::AddBt { .. }
                        | Command::PublicMagnet { .. }
                        | Command::Batch { .. }
                ) =>
            {
                if at <= chrono::Utc::now().timestamp() {
                    return Err("开始时间已过，请重新设置".into());
                }
                (Event::Input(*task), Some(at))
            }
            other => (other, None),
        };
        match event {
            Event::Input(Command::Scheduled { .. }) => return Err("仅新任务可以设置时间".into()),
            Event::Input(Command::History(filter)) => self.history(filter)?,
            Event::Input(Command::Bulk(action, ids)) => {
                let ids: std::collections::HashSet<_> = ids.into_iter().collect();
                let eligible: Vec<_> = self
                    .jobs
                    .iter()
                    .rev()
                    .filter(|j| ids.contains(&j.id) && action.accepts(j))
                    .map(|j| j.id.clone())
                    .collect();
                if action == Bulk::Clear {
                    self.db.remove_history(&eligible)?;
                    self.history(self.history.filter.clone())?;
                } else if action == Bulk::Remove {
                    let mut removed_done = false;
                    for id in eligible {
                        if self.workers.contains_key(&id) {
                            continue;
                        }
                        if let Some(job) = self.jobs.iter().find(|j| j.id == id) {
                            let done = job.phase == Phase::Done;
                            engine::clean(job)?;
                            self.db.remove(&id)?;
                            self.jobs.retain(|j| j.id != id);
                            self.queue.retain(|x| *x != id);
                            self.waiting.remove(&id);
                            removed_done |= done;
                        }
                    }
                    if removed_done {
                        self.history(self.history.filter.clone())?;
                    }
                } else {
                    for id in eligible {
                        self.handle(Event::Input(Command::Toggle(id)))?;
                    }
                }
            }
            Event::AddBrowserConfirmed {
                item,
                single,
                folder,
                reply,
            } => {
                let now = Instant::now();
                self.recent_browser
                    .retain(|_, at| now.duration_since(*at) <= Duration::from_secs(5));
                let dedupe_key = format!(
                    "{}\n{}\n{}",
                    item.url,
                    item.filename.as_deref().unwrap_or(""),
                    item.referrer.as_deref().unwrap_or("")
                );
                if self.recent_browser.contains_key(&dedupe_key) {
                    if !reply.is_closed() {
                        let _ = reply.send(Err("重复的浏览器接管请求，已忽略".into()));
                    }
                    return Ok(None);
                }
                let res = (|| -> Result<String> {
                    let mut j = Job::prepare_with_layout(
                        &item.url,
                        item.filename.as_deref().unwrap_or(""),
                        &folder,
                        "",
                        self.settings
                            .categorize
                            .then_some(self.destinations.category_group.as_str()),
                        self.db.root(),
                        |p| {
                            self.jobs
                                .iter()
                                .any(|other| other.phase != Phase::Done && other.target() == p)
                        },
                    )?;
                    j.single = single;
                    if let Some(ref raw_ref) = item.referrer
                        && !raw_ref.trim().is_empty()
                    {
                        if !matches!(j.protocol, Protocol::Http | Protocol::Hls) {
                            return Err("仅 HTTP(S) 或 HLS 任务支持来源页 Referer".into());
                        }
                        j.set_referrer(raw_ref, false)?;
                    }
                    if let Some(mime) = &item.mime {
                        j.expected_mime = mime.trim().to_owned();
                    }
                    j.expected_size = item.file_size.filter(|&n| n > 0);
                    self.prepare_archive(&mut j);
                    self.db.insert_batch(std::slice::from_mut(&mut j))?;
                    self.archive_on_add(&mut j);
                    let id = j.id.clone();
                    self.jobs.insert(0, j);
                    self.queue.push_back(id.clone());
                    self.recent_browser.insert(dedupe_key, now);
                    Ok(id)
                })();
                if !reply.is_closed() {
                    let _ = reply.send(res);
                }
                // 注意：此处刻意不返回 Ok(Some(id))，避免后台自动接管触发 snap.created 重置用户正在编辑的桌面弹窗。
                return Ok(None);
            }
            Event::Control(cmd, reply) => {
                if !reply.is_closed() {
                    let _ = reply.send(self.control(cmd));
                }
            }
            Event::AutomationControl(cmd, reply) => {
                if !reply.is_closed() {
                    self.handle_automation_control(cmd, reply);
                }
            }
            Event::WebControl(cmd, reply) => {
                let res = self.handle_web_command(cmd);
                if !reply.is_closed() {
                    let _ = reply.send(res);
                }
            }
            Event::WebRpc(cmd, reply) => {
                let res = self.handle_web_rpc(cmd);
                if !reply.is_closed() {
                    let _ = reply.send(res);
                }
            }
            Event::SeedingControl(cmd, reply) => {
                let res = match cmd {
                    crate::SeedingControl::Get => Ok(self.settings.seeding.clone()),
                    crate::SeedingControl::Save(opts) => self.save_seeding_options(*opts),
                };
                if !reply.is_closed() {
                    let _ = reply.send(res);
                }
            }
            Event::Input(Command::SaveWeb {
                options,
                new_password,
            }) => {
                self.handle_web_rpc(WebControl::SaveProfile {
                    options,
                    new_password,
                })?;
            }
            Event::Input(Command::SetWebEnabled(enabled)) => {
                self.handle_web_rpc(WebControl::SetEnabled(enabled))?;
            }
            Event::Input(Command::SaveSeeding(opts)) => {
                self.save_seeding_options(*opts)?;
            }
            Event::Input(Command::SetUploadAllowed { id, allowed }) => {
                self.set_upload_allowed(&id, allowed)?;
            }
            Event::Input(Command::Seed(id)) => {
                self.start_seeding(&id)?;
            }
            Event::Input(Command::StopSeed(id)) => {
                self.stop_seeding(&id)?;
            }
            Event::RssFetched {
                results,
                run_rules,
                reply,
            } => {
                self.automation_fetching = false;
                let max_total = self
                    .automation
                    .rss
                    .max_articles_per_feed
                    .saturating_mul(self.automation.rss.feeds.len().max(1))
                    .clamp(100, crate::automation::MAX_CACHED_ARTICLES);
                let mut ok_feeds = 0usize;
                let mut first_err = String::new();
                let mut fresh_map: HashMap<String, Vec<crate::automation::RssArticle>> =
                    HashMap::new();
                let mut pending_merges = Vec::new();
                for (feed_id, ts, res) in results {
                    match res {
                        Ok(articles) => {
                            ok_feeds += 1;
                            fresh_map.insert(feed_id.clone(), articles.clone());
                            pending_merges.push((feed_id, ts, articles));
                        }
                        Err(err) => {
                            if first_err.is_empty() {
                                first_err = err.clone();
                            }
                            self.automation_state.mark_feed_error(&feed_id, err, ts);
                        }
                    }
                }
                // 先在未裁切的本轮完整文章集合上执行规则评估，再按订阅源公平配额裁切预览缓存。
                let mut queued_count = 0usize;
                let mut rule_err = String::new();
                let mut rule_warnings = Vec::new();
                if run_rules
                    && self.automation.rss.enabled
                    && self.automation.rss.auto_download_enabled
                {
                    let mut eval_articles = Vec::new();
                    for (_, _, arts) in &pending_merges {
                        eval_articles.extend(arts.iter().cloned());
                    }
                    for old in &self.automation_state.articles {
                        if !fresh_map.contains_key(&old.feed_id) {
                            eval_articles.push(old.clone());
                        }
                    }
                    let fallback = self.default_fallback_folder();
                    let now_secs = chrono::Utc::now().timestamp();
                    let mut next_state = self.automation_state.clone();
                    let (planned, warnings) = crate::automation::plan_rule_downloads_for_articles(
                        &self.automation,
                        &eval_articles,
                        &mut next_state,
                        &self.destinations,
                        &fallback,
                        now_secs,
                    );
                    rule_warnings = warnings;
                    if !rule_warnings.is_empty() {
                        self.logger.record(
                            "RSS",
                            None,
                            &format!("规则评估跳过异常项: {}", rule_warnings.join("；")),
                        );
                    }
                    for (feed_id, ts, arts) in &pending_merges {
                        next_state.merge_feed_articles(feed_id, max_total, arts.clone(), *ts);
                    }
                    if !planned.is_empty() {
                        match self.enqueue_planned_jobs_with_state(planned, Some(&next_state)) {
                            Ok(ids) => {
                                queued_count = ids.len();
                                self.automation_state = next_state;
                            }
                            Err(e) => rule_err = e,
                        }
                    } else {
                        self.automation_state = next_state;
                    }
                } else {
                    for (feed_id, ts, arts) in pending_merges {
                        self.automation_state
                            .merge_feed_articles(&feed_id, max_total, arts, ts);
                    }
                }
                let _ = self.db.save_automation_state(&self.automation_state);
                self.automation_notice = if !rule_err.is_empty() {
                    format!("RSS 已更新，自动规则入队失败：{rule_err}")
                } else if !rule_warnings.is_empty() {
                    format!(
                        "RSS 已更新 {ok_feeds} 个源（入队 {queued_count} 项），部分规则已跳过：{}",
                        rule_warnings[0]
                    )
                } else if ok_feeds > 0 && queued_count > 0 {
                    format!("RSS 已更新 {ok_feeds} 个订阅源，自动匹配并加入 {queued_count} 项任务")
                } else if ok_feeds > 0 && first_err.is_empty() {
                    format!(
                        "RSS 已更新 {ok_feeds} 个订阅源（共 {} 条文章）",
                        self.automation_state.articles.len()
                    )
                } else if ok_feeds > 0 {
                    format!("RSS 部分成功（{ok_feeds} 个），有订阅出错：{first_err}")
                } else if !first_err.is_empty() {
                    format!("RSS 刷新失败：{first_err}")
                } else {
                    "RSS 已刷新".into()
                };
                self.refresh_automation_view();
                if let Some(tx) = reply {
                    let _ = tx.send(Ok(crate::automation::AutomationReply::Report(
                        self.automation_report(),
                    )));
                }
            }
            Event::Input(Command::SaveAutomation(profile)) => {
                let validated = profile.normalized(&self.automation)?;
                let active_ids: std::collections::HashSet<&str> =
                    validated.rss.feeds.iter().map(|f| f.id.as_str()).collect();
                self.automation_state.prune_missing_feeds(&active_ids);
                self.db.save_automation_profile(&validated)?;
                self.db.save_automation_state(&self.automation_state)?;
                let rss_turned_on = !self.automation.rss.enabled && validated.rss.enabled;
                let watch_turned_on = !self.automation.watch.enabled && validated.watch.enabled;
                self.automation = validated;
                self.sync_config_file();
                self.rss_next_poll = if self.automation.rss.enabled {
                    if rss_turned_on {
                        Some(Instant::now() + Duration::from_secs(1))
                    } else {
                        self.rss_next_poll
                            .or_else(|| Some(Instant::now() + Duration::from_secs(1)))
                    }
                } else {
                    None
                };
                self.watch_next_scan = if self.automation.watch.enabled {
                    if watch_turned_on {
                        Some(Instant::now() + Duration::from_millis(200))
                    } else {
                        self.watch_next_scan
                            .or_else(|| Some(Instant::now() + Duration::from_secs(10)))
                    }
                } else {
                    None
                };
                let hashes = self.active_bt_hashes();
                self.watch_candidates = if self.automation.watch.folders.is_empty() {
                    Vec::new()
                } else {
                    crate::automation::scan_watch_folders(
                        &self.automation.watch,
                        &self.automation_state,
                        &hashes,
                    )
                };
                self.automation_notice = "自动化设置已加密保存".into();
                self.refresh_automation_view();
            }
            Event::Input(Command::RefreshRss {
                run_rules,
                allow_disabled_feeds,
            }) => {
                let auto_rules = run_rules && self.automation.rss.auto_download_enabled;
                self.spawn_rss_fetch(auto_rules, allow_disabled_feeds, None);
            }
            Event::Input(Command::DownloadRssArticle(entry_key)) => {
                let article = self
                    .automation_state
                    .articles
                    .iter()
                    .find(|a| a.entry_key == entry_key)
                    .cloned()
                    .ok_or("未找到该 RSS 文章，请先刷新订阅列表")?;
                let title = article.title.clone();
                let fallback = self.default_fallback_folder();
                let plan =
                    crate::automation::job_from_article(&article, &self.destinations, &fallback)?;
                let mut next_state = self.automation_state.clone();
                next_state.record_seen_entry(&entry_key);
                self.enqueue_planned_jobs_with_state(vec![plan], Some(&next_state))?;
                self.automation_state = next_state;
                self.automation_notice = format!("已加入下载队列：{title}");
                self.refresh_automation_view();
            }
            Event::Input(Command::ScanWatch { import }) => {
                self.run_watch_cycle(import)?;
            }
            Event::Input(Command::ImportWatchFile(fingerprint)) => {
                let hashes = self.active_bt_hashes();
                let candidates = crate::automation::scan_watch_folders(
                    &self.automation.watch,
                    &self.automation_state,
                    &hashes,
                );
                let cand = candidates
                    .iter()
                    .find(|c| c.fingerprint == fingerprint)
                    .ok_or("监控目录中已找不到该种子文件")?;
                let name = cand.torrent_name.clone();
                let fallback = self.default_fallback_folder();
                let plan = crate::automation::job_from_watch(cand, &self.destinations, &fallback)?;
                let mut next_state = self.automation_state.clone();
                next_state.record_watch_seen(&fingerprint);
                self.enqueue_planned_jobs_with_state(vec![plan], Some(&next_state))?;
                self.automation_state = next_state;
                let post_hashes = self.active_bt_hashes();
                self.watch_candidates = crate::automation::scan_watch_folders(
                    &self.automation.watch,
                    &self.automation_state,
                    &post_hashes,
                );
                self.automation_notice = format!("已手动导入监控种子：{name}");
                self.refresh_automation_view();
            }
            Event::Input(Command::ImportRssRules(raw_json)) => {
                self.import_rules_into_profile(&raw_json)?;
            }
            Event::Tick => {}
            Event::Input(Command::Configure(settings)) => {
                self.db.configure(settings.clone(), &self.proxy)?;
                self.logger.reconfigure(settings.logging.clone());
                self.settings = settings;
                self.sync_config_file();
                self.extra.change(self.settings.range_limit);
                self.client = None;
                self.reconcile_seeding()?;
            }
            Event::Input(Command::ReloadIpFilter {
                enabled,
                path,
                blocked_ips,
            }) => {
                let mut probe = self.settings.network.clone();
                probe.ip_filter_enabled = enabled;
                probe.ip_filter_path = path;
                probe.blocked_ips = blocked_ips;
                probe.validate_with(&self.settings.network, &self.credentials, &self.proxy)?;
                let (url, set) = crate::network::compile_blocklist(self.db.root(), &probe)?;
                self.compiled_blocklist = url;
                self.ip_filter = set;
                self.logger.record(
                    "NETWORK",
                    None,
                    &format!("重新加载 IP 过滤规则 count={}", self.ip_filter.len()),
                );
            }
            Event::Input(
                command @ (Command::Preferences(..)
                | Command::Options(..)
                | Command::Profile(..)
                | Command::SaveProfile { .. }),
            ) => {
                let (settings, proxy, bt, destinations, creds) = match command {
                    Command::Options(settings, proxy, bt) => {
                        (settings, proxy, Some(*bt), None, None)
                    }
                    Command::Preferences(settings, proxy) => (settings, proxy, None, None, None),
                    Command::Profile(settings, proxy, bt, paths) => {
                        (settings, proxy, bt.map(|item| *item), Some(*paths), None)
                    }
                    Command::SaveProfile {
                        settings,
                        proxy,
                        discovery,
                        destinations,
                        mut credentials,
                        keep_http_password,
                        keep_bt_password,
                    } => {
                        if keep_http_password && credentials.http_password.is_empty() {
                            credentials
                                .http_password
                                .clone_from(&self.credentials.http_password);
                        }
                        if keep_bt_password && credentials.bt_password.is_empty() {
                            credentials
                                .bt_password
                                .clone_from(&self.credentials.bt_password);
                        }
                        if !settings.network.http_proxy_auth
                            || matches!(proxy.trim(), "" | "direct")
                        {
                            credentials.http_username.clear();
                            credentials.http_password.clear();
                        }
                        if !settings.network.bt_proxy_auth
                            || settings.network.bt_proxy == BtProxyMode::Off
                        {
                            credentials.bt_username.clear();
                            credentials.bt_password.clear();
                        }
                        (
                            settings,
                            proxy,
                            discovery.map(|item| *item),
                            Some(*destinations),
                            Some(*credentials),
                        )
                    }
                    _ => unreachable!(),
                };
                let proxy = proxy.trim();
                let effective_creds = creds.as_ref().unwrap_or(&self.credentials);
                let client = engine::client_with(
                    proxy,
                    settings.network.http_auth(proxy, effective_creds),
                    settings.network.local_bind_ip(),
                )?;
                let (compiled_blocklist, ip_filter) =
                    crate::network::compile_blocklist(self.db.root(), &settings.network)?;
                self.db.configure_all_options(
                    settings.clone(),
                    proxy,
                    bt,
                    destinations.as_ref(),
                    creds.as_ref(),
                )?;
                self.logger.reconfigure(settings.logging.clone());
                let _ = self.logger.verify_directory();
                self.client = Some(client);
                self.proxy = proxy.into();
                if let Some(c) = creds {
                    self.credentials = c;
                }
                self.compiled_blocklist = compiled_blocklist;
                self.ip_filter = ip_filter;
                self.settings = settings;
                if let Some(paths) = destinations {
                    self.destinations = Arc::new(paths);
                }
                self.sync_config_file();
                self.extra.change(self.settings.range_limit);
                self.reconcile_seeding()?;
                self.logger.record(
                    "SETTINGS",
                    None,
                    &format!(
                        "保存设置 ip_filter={} bt_proxy={:?} peer_limit={} global_limit={}",
                        self.ip_filter.len(),
                        self.settings.network.bt_proxy,
                        self.settings.network.bt_peer_limit,
                        self.settings.network.bt_global_limit_enabled
                    ),
                );
            }
            Event::Input(Command::Limit(id, kib)) => {
                if kib > 1_048_576 {
                    return Err("限速不能超过 1048576 KiB/s".into());
                }
                let job = self
                    .jobs
                    .iter_mut()
                    .find(|j| j.id == id)
                    .ok_or("任务不存在")?;
                if job.phase == Phase::Done {
                    return Err("任务已完成".into());
                }
                self.db.set_limit(&id, kib)?;
                job.limit_kib = kib;
                if let Some(worker) = self.workers.get(&id) {
                    worker.bucket.change(kib)
                }
            }
            Event::Input(Command::Batch {
                urls,
                folder,
                single,
            }) => {
                let mut jobs: Vec<Job> = Vec::new();
                for url in batch_urls(&urls)? {
                    let mut j = Job::prepare_with_layout(
                        &url,
                        "",
                        &folder,
                        if url == sample::URL { sample::HASH } else { "" },
                        self.settings
                            .categorize
                            .then_some(self.destinations.category_group.as_str()),
                        self.db.root(),
                        |path| {
                            self.jobs
                                .iter()
                                .chain(&jobs)
                                .any(|other| other.phase != Phase::Done && other.target() == path)
                        },
                    )?;
                    j.single = single;
                    if j.protocol.p2p()
                        && self.settings.seeding.enabled
                        && self.settings.seeding.allow_while_downloading
                    {
                        j.allow_upload = true;
                    }
                    j.schedule(start_at);
                    self.prepare_archive(&mut j);
                    jobs.push(j);
                }
                self.db.insert_batch(&mut jobs)?;
                for job in &mut jobs {
                    self.archive_on_add(job);
                }
                let first = jobs.first().map(|j| j.id.clone());
                if start_at.is_none() {
                    self.queue.extend(jobs.iter().map(|j| j.id.clone()));
                }
                self.jobs.splice(0..0, jobs.into_iter().rev());
                return Ok(first);
            }
            Event::Input(Command::Shutdown) => {
                self.shutdown = true;
                if let Some(mut srv) = self.web_server.take() {
                    srv.stop(&self.runtime);
                }
                self.waiting.clear();
                for worker in self.workers.values() {
                    let _ = worker.stop.send(true);
                }
                for j in &mut self.jobs {
                    if j.is_seeding_task()
                        && matches!(
                            j.phase,
                            Phase::Queued
                                | Phase::Connecting
                                | Phase::Checking
                                | Phase::Seeding
                                | Phase::Pausing
                        )
                    {
                        j.phase = Phase::Done;
                        j.queue_position = 0;
                        j.upload_rate = 0.;
                        self.db.save(j)?;
                    } else if matches!(j.phase, Phase::Queued | Phase::RetryWait) {
                        j.phase = Phase::Paused;
                        self.db.save(j)?
                    }
                }
            }
            Event::Input(
                command @ (Command::Add { .. }
                | Command::AddBrowser { .. }
                | Command::AddHttp { .. }
                | Command::AddBt { .. }
                | Command::PublicMagnet { .. }),
            ) => {
                let range_limit = match &command {
                    Command::AddHttp { range_limit, .. } if (2..=32).contains(range_limit) => {
                        *range_limit
                    }
                    Command::AddHttp { .. } => return Err("任务分段上限必须是 2–32".into()),
                    _ => 0,
                };
                let (
                    single,
                    url,
                    name,
                    folder,
                    expected,
                    referrer,
                    full_referrer,
                    expected_mime,
                    expected_size,
                    public_magnet,
                    paused,
                    selection,
                ) = match command {
                    Command::PublicMagnet {
                        url,
                        name,
                        folder,
                        expected,
                    } => (
                        false,
                        url,
                        name,
                        folder,
                        expected,
                        String::new(),
                        false,
                        String::new(),
                        None,
                        true,
                        false,
                        None,
                    ),
                    Command::Add {
                        single,
                        url,
                        name,
                        folder,
                        expected,
                    } => (
                        single,
                        url,
                        name,
                        folder,
                        expected,
                        String::new(),
                        false,
                        String::new(),
                        None,
                        false,
                        false,
                        None,
                    ),
                    Command::AddBrowser {
                        single,
                        url,
                        name,
                        folder,
                        expected,
                        referrer,
                        full_referrer,
                        expected_mime,
                        expected_size,
                    } => (
                        single,
                        url,
                        name,
                        folder,
                        expected,
                        referrer,
                        full_referrer,
                        expected_mime,
                        expected_size,
                        false,
                        false,
                        None,
                    ),
                    Command::AddHttp {
                        url,
                        name,
                        folder,
                        expected,
                        ..
                    } => (
                        false,
                        url,
                        name,
                        folder,
                        expected,
                        String::new(),
                        false,
                        String::new(),
                        None,
                        false,
                        false,
                        None,
                    ),
                    Command::AddBt {
                        url,
                        name,
                        folder,
                        expected,
                        selection,
                        public,
                        paused,
                    } => (
                        false,
                        url,
                        name,
                        folder,
                        expected,
                        String::new(),
                        false,
                        String::new(),
                        None,
                        public,
                        paused,
                        Some(selection),
                    ),
                    _ => unreachable!(),
                };
                let mut j = Job::prepare_with_layout(
                    &url,
                    &name,
                    &folder,
                    &expected,
                    self.settings
                        .categorize
                        .then_some(self.destinations.category_group.as_str()),
                    self.db.root(),
                    |p| {
                        self.jobs
                            .iter()
                            .any(|other| other.phase != Phase::Done && other.target() == p)
                    },
                )?;
                if public_magnet && j.protocol != Protocol::Magnet {
                    return Err("仅公开磁力链接可使用此选项".into());
                }
                if range_limit != 0 && j.protocol != Protocol::Http {
                    return Err("任务分段上限仅适用于 HTTP(S) 文件".into());
                }
                j.public_magnet = public_magnet;
                j.single = single;
                j.range_limit = range_limit;
                if j.protocol.p2p()
                    && self.settings.seeding.enabled
                    && self.settings.seeding.allow_while_downloading
                {
                    j.allow_upload = true;
                }
                j.expected_mime = expected_mime.trim().to_owned();
                j.expected_size = expected_size.filter(|&n| n > 0);
                if !referrer.trim().is_empty() {
                    if !matches!(j.protocol, Protocol::Http | Protocol::Hls) {
                        return Err("仅 HTTP(S) 或 HLS 任务支持来源页 Referer".into());
                    }
                    j.set_referrer(&referrer, full_referrer)?;
                }
                if let Some(mut selection) = selection {
                    if !j.protocol.p2p()
                        || selection.info_hash.len() != 40
                        || !selection.info_hash.bytes().all(|b| b.is_ascii_hexdigit())
                        || selection.files.is_empty()
                        || selection.files.len() > 20_000
                        || selection.files.iter().any(|&id| id >= 20_000)
                    {
                        return Err("BT 文件选项无效，请重新读取种子清单".into());
                    }
                    selection.files.sort_unstable();
                    selection.files.dedup();
                    j.resource = selection.info_hash.to_ascii_lowercase();
                    j.bt_files = Some(selection.files);
                }
                if paused {
                    if start_at.is_some() {
                        return Err("仅添加与定时开始不能同时使用".into());
                    }
                    j.phase = Phase::Paused;
                }
                j.schedule(start_at);
                self.prepare_archive(&mut j);
                self.db.insert_batch(std::slice::from_mut(&mut j))?;
                self.archive_on_add(&mut j);
                let id = j.id.clone();
                self.jobs.insert(0, j);
                if start_at.is_none() && !paused {
                    self.queue.push_back(id.clone());
                }
                return Ok(Some(id));
            }
            Event::Input(Command::SetPublicMagnet(id, enabled)) => {
                let job = self
                    .jobs
                    .iter_mut()
                    .find(|j| j.id == id)
                    .ok_or("任务不存在")?;
                if !job.can_change_magnet_sources() || self.workers.contains_key(&id) {
                    return Err("仅可修改已暂停或需处理的非私有磁力任务".into());
                }
                let mut updated = job.clone();
                updated.public_magnet = enabled;
                self.db.save(&updated)?;
                *job = updated;
            }
            Event::Input(Command::SetSingle(id, single)) => {
                if let Some(j) = self.jobs.iter_mut().find(|j| j.id == id)
                    && matches!(j.phase, Phase::Paused | Phase::Problem)
                    && !self.workers.contains_key(&id)
                {
                    let mut updated = j.clone();
                    updated.single = single;
                    self.db.save(&updated)?;
                    *j = updated;
                }
            }
            Event::Input(Command::Prioritize(id)) => {
                if let Some(pos) = self.queue.iter().position(|key| *key == id) {
                    self.queue.remove(pos);
                } else if let Some(job) = self
                    .jobs
                    .iter_mut()
                    .find(|j| j.id == id && j.phase == Phase::RetryWait && j.yielded)
                {
                    self.waiting.remove(&id);
                    job.phase = Phase::Queued;
                    job.yielded = false;
                    job.message.clear();
                    job.remaining = 0;
                } else {
                    return Err("可优先启动排队或让位等待的任务".into());
                }
                self.queue.push_front(id);
            }
            Event::Input(Command::Toggle(id)) => {
                let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
                    return Ok(None);
                };
                if let Some(worker) = self.workers.get(&id) {
                    job.phase = Phase::Pausing;
                    job.rate = 0.;
                    job.upload_rate = 0.;
                    job.bt = None;
                    let _ = worker.stop.send(true);
                } else if job.is_seeding_task()
                    && matches!(
                        job.phase,
                        Phase::Queued | Phase::RetryWait | Phase::Scheduled
                    )
                {
                    job.start_at = None;
                    job.queue_position = 0;
                    self.waiting.remove(&id);
                    self.queue.retain(|x| *x != id);
                    job.phase = Phase::Done;
                    job.yielded = false;
                    job.remaining = 0;
                    job.upload_rate = 0.;
                    job.message = "已停止做种".into();
                    self.db.save(job)?;
                } else if matches!(
                    job.phase,
                    Phase::Queued | Phase::RetryWait | Phase::Scheduled
                ) {
                    job.start_at = None;
                    job.queue_position = 0;
                    self.waiting.remove(&id);
                    job.message.clear();
                    self.queue.retain(|x| *x != id);
                    job.phase = Phase::Paused;
                    job.yielded = false;
                    job.remaining = 0;
                    self.db.save(job)?;
                } else if matches!(job.phase, Phase::Paused | Phase::Problem) {
                    if job.needs_restart() {
                        return Err("此来源不支持安全续传。请新建下载，原任务会保留".into());
                    }
                    job.phase = Phase::Queued;
                    job.attempts = 0;
                    job.yield_count = 0;
                    job.message.clear();
                    self.db.save(job)?;
                    self.queue.push_back(id);
                }
            }
            Event::Input(Command::Remove(id)) => {
                if let Some(worker) = self.workers.get(&id) {
                    return Err(if worker.seeding {
                        "请先停止做种"
                    } else {
                        "请先暂停下载"
                    }
                    .into());
                }
                if let Some(job) = self.jobs.iter().find(|j| j.id == id) {
                    if job.is_seeding_task() && job.phase == Phase::Queued {
                        return Err("请先停止做种".into());
                    }
                    let done = job.phase == Phase::Done;
                    engine::clean(job)?;
                    self.db.remove(&id)?;
                    self.jobs.retain(|j| j.id != id);
                    self.queue.retain(|x| *x != id);
                    self.waiting.remove(&id);
                    if done {
                        self.history(self.history.filter.clone())?;
                    }
                }
            }
            Event::Progress(j) => {
                if matches!(j.phase, Phase::Checking | Phase::Running | Phase::Seeding)
                    && let Some(worker) = self.workers.get_mut(&j.id)
                {
                    worker.probing = false;
                }
                if let Some(job) = self.jobs.iter_mut().find(|x| x.id == j.id)
                    && job.phase != Phase::Pausing
                {
                    let limit = job.limit_kib;
                    let upload_limit = job.upload_limit_kib;
                    let allow_upload = job.allow_upload;
                    *job = *j;
                    job.limit_kib = limit;
                    job.upload_limit_kib = upload_limit;
                    job.allow_upload = allow_upload;
                }
            }
            Event::Finish(j) => {
                let finished_worker = self.workers.remove(&j.id);
                let mut auto_seed_id = None;
                let mut requeue_no_upload = None;
                if let Some(job) = self.jobs.iter_mut().find(|x| x.id == j.id) {
                    let limit = job.limit_kib;
                    let upload_limit = job.upload_limit_kib;
                    let allow_upload = job.allow_upload;
                    let pausing = job.phase == Phase::Pausing;
                    *job = *j;
                    job.limit_kib = limit;
                    job.upload_limit_kib = upload_limit;
                    job.allow_upload = allow_upload;
                    let finished_seeding = finished_worker.as_ref().is_some_and(|w| w.seeding);
                    if finished_seeding {
                        job.phase = Phase::Done;
                        job.rate = 0.;
                        job.upload_rate = 0.;
                        job.bt = None;
                        job.upload_revoked = false;
                    } else if job.upload_revoked {
                        job.upload_revoked = false;
                        job.rate = 0.;
                        job.upload_rate = 0.;
                        job.bt = None;
                        if self.shutdown || pausing {
                            job.phase = Phase::Paused;
                        } else {
                            job.phase = Phase::Queued;
                            job.message = "上传授权已撤销，已切换为仅下载模式继续".into();
                            requeue_no_upload = Some(job.id.clone());
                        }
                    } else {
                        if job.yielded {
                            if job.phase == Phase::Paused && !self.shutdown && !pausing {
                                let delay = [5, 15, 30, 60][usize::from(job.yield_count.min(3))];
                                job.yield_count = job.yield_count.saturating_add(1);
                                job.phase = Phase::RetryWait;
                                job.remaining = delay;
                                job.message = "BT 传输已让出并发位置，分块进度已保存".into();
                                self.waiting.insert(
                                    job.id.clone(),
                                    Instant::now() + Duration::from_secs(delay),
                                );
                            } else {
                                job.yielded = false;
                            }
                        }
                        if job.phase == Phase::Problem
                            && let Some(minimum) = job.retry_after
                            && !job.needs_restart()
                            && !job.eof
                        {
                            if self.shutdown || pausing {
                                job.phase = Phase::Paused;
                            } else if job.attempts < self.settings.retries {
                                let delay = [2, 5, 15, 30, 60][job.attempts as usize].max(minimum);
                                job.attempts += 1;
                                job.phase = Phase::RetryWait;
                                self.waiting.insert(
                                    job.id.clone(),
                                    Instant::now() + Duration::from_secs(delay),
                                );
                            }
                        }
                        if job.phase == Phase::Done
                            && job.is_seeding_task()
                            && self.settings.seeding.enabled
                            && self.settings.seeding.seed_after_finish
                            && job.allow_upload
                            && !self.shutdown
                            && !pausing
                        {
                            job.phase = Phase::Queued;
                            job.rate = 0.;
                            job.upload_rate = 0.;
                            job.queue_position = 0;
                            job.message = "下载完成，自动转入只读做种队列".into();
                            auto_seed_id = Some(job.id.clone());
                        }
                    }
                    self.db.save(job)?;
                    self.logger.record(
                        "FINISH",
                        Some(&job.id),
                        &format!(
                            "结束状态={:?} bytes={} uploaded={} msg={}",
                            job.phase, job.bytes, job.uploaded_bytes, job.message
                        ),
                    );
                }
                if let Some(id) = requeue_no_upload {
                    self.queue.push_front(id);
                }
                if let Some(id) = auto_seed_id {
                    self.queue.push_back(id);
                }
                let _ = self.refresh_upload_limit();
            }
        }
        Ok(None)
    }
}
