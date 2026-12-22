use ofdown::{Bulk, Command, HistoryFilter, Phase, Service, Settings, Snapshot, control::Control};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

fn open(root: &Path) -> (Service, Receiver<Snapshot>) {
    let (tx, rx) = mpsc::channel();
    let app = Service::start(root.join("db"), move |snap| {
        let _ = tx.send(snap);
    })
    .unwrap();
    (app, rx)
}
fn until(rx: &Receiver<Snapshot>, ok: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let start = Instant::now();
    loop {
        let snap = rx
            .recv_timeout(Duration::from_secs(12).saturating_sub(start.elapsed()))
            .unwrap();
        assert!(snap.error.is_empty(), "{}", snap.error);
        if ok(&snap) {
            return snap;
        }
    }
}
fn add(input: &str, dir: &Path, name: &str) -> Command {
    Command::Add {
        single: true,
        url: input.into(),
        folder: dir.into(),
        name: name.into(),
        expected: String::new(),
    }
}

#[test]
fn changing_archive_preferences_only_routes_new_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let first = base.join("old");
    let second = base.join("new");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let (app, rx) = open(base);
    let settings = Settings {
        categorize: true,
        ..Settings::default()
    };
    let at = chrono::Utc::now().timestamp() + 3600;
    let url = "https://example.org/show.mkv";
    let policy = |dir: &Path, category: &str| {
        Box::new(ofdown::SaveOptions {
            default_folder: Some(dir.into()),
            category_group: category.into(),
            ..Default::default()
        })
    };
    app.send(Command::Profile(
        settings.clone(),
        "direct".into(),
        None,
        policy(&first, "媒体"),
    ));
    until(&rx, |s| s.saved);
    app.send(add(url, &first, "show.mkv").at(Some(at)));
    let old = until(&rx, |s| s.created.is_some()).jobs.remove(0);
    assert_eq!(
        old.target(),
        first.join("媒体").join("视频").join("show.mkv")
    );
    assert_eq!(old.restart_folder(true), first);
    app.send(Command::Profile(
        settings,
        "direct".into(),
        None,
        policy(&second, "娱乐"),
    ));
    until(&rx, |s| s.saved);
    app.send(add(url, &second, "show.mkv").at(Some(at)));
    let new = until(&rx, |s| s.created.is_some()).jobs.remove(0);
    assert_eq!(
        new.target(),
        second.join("娱乐").join("视频").join("show.mkv")
    );
    drop(app);
    let (_app, rx) = open(base);
    let state = until(&rx, |s| s.jobs.len() == 2);
    assert_eq!(state.jobs[1].target(), old.target());
    assert_eq!(state.jobs[0].target(), new.target());
    assert_eq!(
        state.destinations.default_folder.as_deref(),
        Some(second.as_path())
    );
}
fn server(n: usize) -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for socket in listener.incoming().take(n) {
            let mut socket = socket.unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut request = vec![];
            while !request.ends_with(b"\r\n\r\n") && request.len() < 16384 {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            tx.send(String::from_utf8(request).unwrap()).unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc")
                .unwrap();
        }
    });
    (format!("http://{addr}"), rx)
}
#[test]
fn future_jobs_wait_survive_reopen_and_can_be_paused() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let (url, requests) = server(1);
    let (mut app, rx) = open(root);
    let at = chrono::Utc::now().timestamp() + 3;
    app.send(add(&url, root, "first.bin").at(Some(at)));
    let first = until(&rx, |s| s.created.is_some()).jobs.remove(0);
    assert_eq!((first.phase, first.start_at), (Phase::Scheduled, Some(at)));
    app.send(add(&url, root, "second.bin").at(Some(at)));
    let second = until(&rx, |s| s.created.is_some()).jobs.remove(0);
    app.send(Command::Bulk(Bulk::Pause, vec![second.id.clone()]));
    let paused = until(&rx, |s| s.jobs[0].phase == Phase::Paused);
    assert!(paused.jobs[0].start_at.is_none());
    assert_eq!(paused.jobs[1].phase, Phase::Scheduled);
    app.shutdown();
    assert!(requests.try_recv().is_err());
    let (_app, rx) = open(root);
    let reopened = until(&rx, |s| s.jobs.len() == 2);
    assert_eq!(reopened.jobs[1].phase, Phase::Scheduled);
    assert!(requests.recv_timeout(Duration::from_millis(150)).is_err());
    requests.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(chrono::Utc::now().timestamp() >= at);
    let page = until(&rx, |s| s.finished.is_some());
    assert_eq!(page.history.total, 1);
    assert_eq!(page.jobs[0].phase, Phase::Paused);
    assert!(first.target().is_file() && !second.target().exists());
}
#[test]
fn proxy_persists_and_history_filters_never_swallow_completion() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let (proxy, requests) = server(1);
    let (mut app, rx) = open(root);
    app.send(Command::Preferences(Settings::default(), proxy.clone()));
    until(&rx, |s| s.saved);
    app.shutdown();
    let (app, rx) = open(root);
    let saved = until(&rx, |_| true);
    assert_eq!(saved.proxy, proxy);
    app.send(Command::History(HistoryFilter {
        kind: "视频".into(),
        ..Default::default()
    }));
    until(&rx, |s| s.history.filter.kind == "视频");
    app.send(add(
        "http://download.invalid/report.pdf",
        root,
        "report.pdf",
    ));
    let snap = until(&rx, |s| s.finished.is_some());
    let report = snap.finished.unwrap();
    assert_eq!(report.phase, Phase::Done, "{}", report.message);
    assert_eq!(snap.history.total, 0);
    assert!(snap.jobs.is_empty());
    assert!(
        requests
            .recv()
            .unwrap()
            .starts_with("GET http://download.invalid/report.pdf ")
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = rt
        .block_on(app.control(Control::Status(report.id.clone())))
        .unwrap();
    assert_eq!(result[0].phase, Phase::Done);
    let list = rt
        .block_on(app.control(Control::List {
            offset: 0,
            count: 2,
        }))
        .unwrap();
    assert_eq!(list.len(), 1);
    app.send(Command::History(HistoryFilter {
        query: "  RePoRT  ".into(),
        kind: "文档".into(),
        ..Default::default()
    }));
    let found = until(&rx, |s| s.history.total == 1);
    assert_eq!(found.jobs[0].id, report.id);
    app.send(Command::Bulk(Bulk::Clear, vec![report.id.clone()]));
    until(&rx, |s| s.jobs.is_empty() && s.history.total == 0);
    assert_eq!(fs::read(report.target()).unwrap(), b"abc");
}
#[test]
fn invalid_proxy_and_past_schedule_leave_preferences_and_queue_untouched() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let (app, rx) = open(root);
    until(&rx, |_| true);
    for raw in [
        "http://user:key@localhost:80",
        "http://localhost:8080/p",
        "ftp://example.org/file",
        "https://example.org/?x",
    ] {
        app.send(Command::Preferences(
            Settings {
                global_kib: 64,
                ..Default::default()
            },
            raw.into(),
        ));
        let s = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!s.error.is_empty() && !s.saved && s.proxy.is_empty());
        assert_eq!(s.settings, Settings::default());
        assert!(!s.error.contains("key"));
    }
    app.send(add("https://example.org/unused", root, "a").at(Some(1)));
    let s = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(s.error.contains("时间") && s.jobs.is_empty());
    assert!(ofdown::parse_schedule("1999-12-31 23:59").is_err());
    assert!(ofdown::parse_schedule("tomorrow").is_err());
    let future = chrono::Local::now() + chrono::Duration::minutes(10);
    assert!(ofdown::parse_schedule(&future.format("%Y-%m-%d %H:%M").to_string()).is_ok());
}
#[test]
fn scheduled_batch_resumes_only_confirmed_items() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let (url, requests) = server(1);
    let (app, rx) = open(root);
    app.send(
        Command::Batch {
            urls: format!("{url}/a.txt\n{url}/b.txt\n{url}/a.txt"),
            single: false,
            folder: root.into(),
        }
        .at(Some(chrono::Utc::now().timestamp() + 3600)),
    );
    let jobs = until(&rx, |s| s.created.is_some()).jobs;
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().all(|j| j.phase == Phase::Scheduled));
    app.send(Command::Bulk(
        Bulk::Pause,
        jobs.iter().map(|j| j.id.clone()).collect(),
    ));
    until(&rx, |s| s.jobs.iter().all(|j| j.phase == Phase::Paused));
    app.send(Command::Bulk(
        Bulk::Resume,
        vec![jobs[1].id.clone(), jobs[1].id.clone()],
    ));
    let state = until(&rx, |s| s.finished.is_some());
    assert!(requests.recv().unwrap().starts_with("GET /a.txt "));
    assert_eq!(state.jobs[0].phase, Phase::Paused);
    assert_eq!(state.jobs[1].phase, Phase::Done);
}

#[test]
fn prioritize_reorders_pending_jobs_without_bypassing_the_limit() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let (app, rx) = open(root);
    app.send(Command::Configure(Settings {
        concurrent: 1,
        global_kib: 64,
        ..Default::default()
    }));
    until(&rx, |s| s.saved);
    app.send(add(ofdown::sample::URL, root, "primary.bin"));
    let active = until(&rx, |s| {
        s.jobs.first().is_some_and(|j| j.phase == Phase::Running)
    })
    .jobs
    .remove(0);
    for name in ["second.bin", "priority.bin"] {
        app.send(add(ofdown::sample::URL, root, name));
    }
    let waiting = until(&rx, |s| s.jobs.len() == 3);
    assert_eq!(waiting.jobs[0].queue_position, 2);
    app.send(Command::Prioritize(waiting.jobs[0].id.clone()));
    let sorted = until(&rx, |s| s.jobs[0].queue_position == 1);
    assert_eq!(sorted.jobs[1].queue_position, 2);
    assert_eq!(sorted.jobs[2].phase, Phase::Running);
    app.send(Command::Toggle(active.id));
    let next = until(&rx, |s| s.jobs[0].phase == Phase::Running);
    assert_eq!(next.jobs[0].name, "priority.bin");
    assert_eq!(next.jobs[1].queue_position, 1);
    assert_eq!(next.jobs[2].phase, Phase::Paused);
}

#[test]
fn http_proxy_auth_credentials_persist_encrypted_and_logs_redact_secrets() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let log_dir = root.join("diag-logs");
    fs::create_dir(&log_dir).unwrap();

    // 启动要求 Basic 认证的本地回环代理（账号 user，密码 s3cr3t -> dXNlcjpzM2NyM3Q=）
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let proxy_url = format!("http://{proxy_addr}");
    let auth_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits = auth_hits.clone();
    thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut s) = stream else { break };
            let _ = s.set_read_timeout(Some(Duration::from_secs(4)));
            let mut req = vec![];
            while !req.ends_with(b"\r\n\r\n") && req.len() < 16384 {
                let mut b = [0];
                if s.read_exact(&mut b).is_err() {
                    break;
                }
                req.push(b[0]);
            }
            let text = String::from_utf8_lossy(&req);
            let ok = text.lines().any(|line| {
                let lower = line.to_ascii_lowercase();
                lower.starts_with("proxy-authorization:") && line.contains("Basic dXNlcjpzM2NyM3Q=")
            });
            if ok {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\npayload",
                );
            } else {
                let _ = s.write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"ofdown\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        }
    });

    let (mut app, rx) = open(root);
    let mut settings = Settings::default();
    settings.network.http_proxy_auth = true;
    settings.network.bind_ip = "127.0.0.1".into();
    settings.logging.enabled = true;
    settings.logging.folder = Some(log_dir.clone());
    app.send(Command::SaveProfile {
        settings: settings.clone(),
        proxy: proxy_url.clone(),
        discovery: None,
        destinations: Box::default(),
        credentials: Box::new(ofdown::ProxyCredentials {
            http_username: "user".into(),
            http_password: "s3cr3t".into(),
            ..Default::default()
        }),
        keep_http_password: false,
        keep_bt_password: false,
    });
    let saved = until(&rx, |s| s.saved);
    assert!(saved.has_http_password);
    assert_eq!(saved.http_username, "user");
    app.shutdown();

    // 验证重启后保留密码，且不带密码只传 keep_http_password: true 仍能续用加密凭据
    let (app, rx) = open(root);
    let loaded = until(&rx, |_| true);
    assert!(loaded.has_http_password);
    settings.global_kib = 512;
    app.send(Command::SaveProfile {
        settings,
        proxy: proxy_url,
        discovery: None,
        destinations: Box::default(),
        credentials: Box::new(ofdown::ProxyCredentials {
            http_username: "user".into(),
            http_password: String::new(),
            ..Default::default()
        }),
        keep_http_password: true,
        keep_bt_password: false,
    });
    until(&rx, |s| s.saved);

    app.send(add(
        "http://download.invalid/file.bin?token=secret_token_999",
        root,
        "auth.bin",
    ));
    let done = until(&rx, |s| s.finished.is_some()).finished.unwrap();
    assert_eq!(done.phase, Phase::Done, "{}", done.message);
    assert_eq!(fs::read(done.target()).unwrap(), b"payload");
    assert_eq!(auth_hits.load(std::sync::atomic::Ordering::SeqCst), 1);

    let log_text = fs::read_to_string(log_dir.join("ofdown.log")).unwrap();
    assert!(log_text.contains("http://download.invalid"));
    assert!(!log_text.contains("secret_token_999"));
    assert!(!log_text.contains("s3cr3t"));
    assert!(!log_text.contains(&root.to_string_lossy().to_string()));
}

#[test]
fn config_json_persists_explicit_defaults_syncs_saves_and_reloads_manual_edits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db_dir = root.join("db");
    let edited_dl = root.join("custom-downloads");
    fs::create_dir_all(&edited_dl).unwrap();

    // 1. 首次启动自动生成含全部显式默认值的 config.json，且返回真实默认保存路径
    let (mut app, rx) = open(root);
    let initial = until(&rx, |_| true);
    let cfg_path = ofdown::config::config_path(&db_dir);
    assert!(cfg_path.is_file(), "首次启动应自动生成 config.json");
    assert!(initial.destinations.default_folder.is_some());

    let first_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert!(
        !first_json["paths"]["default_folder"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        first_json["logging"]["folder"].as_str().unwrap(),
        ofdown::config::default_log_folder(&db_dir).to_string_lossy()
    );
    assert_eq!(
        first_json["desktop"]["close"].as_str().unwrap(),
        "AlwaysTray"
    );
    assert_eq!(
        first_json["network"]["bt_proxy_host"].as_str().unwrap(),
        "127.0.0.1"
    );

    // 2. 通过 SaveProfile 修改设置并保存代理密码：config.json 实时同步且绝不写明文密码
    let mut updated = Settings {
        global_kib: 1024,
        ..Settings::default()
    };
    updated.network.http_proxy_auth = true;
    app.send(Command::SaveProfile {
        settings: updated,
        proxy: "http://127.0.0.1:8888".into(),
        discovery: None,
        destinations: Box::new(ofdown::SaveOptions {
            default_folder: Some(edited_dl.clone()),
            ..Default::default()
        }),
        credentials: Box::new(ofdown::ProxyCredentials {
            http_username: "demo_user".into(),
            http_password: "ultra_secret_password".into(),
            ..Default::default()
        }),
        keep_http_password: false,
        keep_bt_password: false,
    });
    until(&rx, |s| s.saved);
    app.shutdown();

    let saved_raw = fs::read_to_string(&cfg_path).unwrap();
    assert!(!saved_raw.contains("ultra_secret_password"));
    let mut manual_cfg: ofdown::config::AppConfig = serde_json::from_str(&saved_raw).unwrap();
    assert_eq!(manual_cfg.download.global_kib, 1024);
    assert_eq!(manual_cfg.network.proxy_mode, "manual");
    assert_eq!(manual_cfg.network.proxy, "http://127.0.0.1:8888");

    // 3. 手动编辑 config.json 后重启服务，验证新配置自动加载生效
    manual_cfg.download.global_kib = 4096;
    manual_cfg.download.concurrent = 6;
    manual_cfg.desktop.close = ofdown::WindowClose::Exit;
    manual_cfg.network.proxy_mode = "direct".into();
    manual_cfg.network.proxy.clear();
    manual_cfg.network.http_proxy_auth = false;
    manual_cfg.save_atomic(&db_dir).unwrap();

    let (mut app2, rx2) = open(root);
    let reloaded = until(&rx2, |_| true);
    assert_eq!(reloaded.settings.global_kib, 4096);
    assert_eq!(reloaded.settings.concurrent, 6);
    assert_eq!(reloaded.settings.desktop.close, ofdown::WindowClose::Exit);
    assert_eq!(reloaded.proxy, "direct");
    assert_eq!(reloaded.destinations.default_folder, Some(edited_dl));
    app2.shutdown();

    // 4. 损坏的 config.json 不应导致启动崩溃，且不覆盖用户原文件
    let broken = "{ invalid json";
    fs::write(&cfg_path, broken).unwrap();
    let (mut app3, rx3) = open(root);
    let fallback = rx3.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(fallback.error.contains("config.json"));
    assert_eq!(fallback.settings.global_kib, 4096);
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), broken);
    app3.shutdown();
}
