#![cfg(feature = "bt")]
//! 第九阶段（1.9.0）可控显式做种与上传集成测试：
//! 全程仅使用本地回环地址与独立临时根目录，禁止任何外网或 UPnP 映射。

#[allow(dead_code)]
#[path = "../src/smoke/seeder.rs"]
mod seeder;

use ofdown::{
    BtProxyMode, Command, HistoryFilter, Job, Phase, RateMode, SeedingControl, SeedingLimitAction,
    SeedingOptions, Service, Settings, Snapshot,
    control::Control,
    discovery::{Dht, Discovery},
};
use seeder::Seeder;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Command as Process,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

struct LoopbackTracker {
    url: String,
    stop: Arc<AtomicBool>,
}

impl LoopbackTracker {
    fn start(peer_port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/announce", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        thread::spawn(move || {
            let body = [
                b"d8:intervali30e5:peers6:".as_slice(),
                &[127, 0, 0, 1],
                &peer_port.to_be_bytes(),
                b"e",
            ]
            .concat();
            while !done.load(Ordering::Relaxed) {
                let Ok((mut socket, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                };
                let _ = socket.set_nonblocking(false);
                let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf);
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(&body);
            }
        });
        Self { url, stop }
    }
}

impl Drop for LoopbackTracker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn start_app(root: &Path) -> (Service, mpsc::Receiver<Snapshot>) {
    let data = root.join("data");
    fs::create_dir_all(&data).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let (tx, rx) = mpsc::channel();
    let app = Service::incremental(data, move |s| {
        let _ = tx.send(s);
    })
    .unwrap();
    (app, rx)
}

fn offline_discovery(app: &Service, rx: &mpsc::Receiver<Snapshot>, settings: Settings) {
    let mut disc = Discovery::default();
    disc.dht = Dht::Off;
    disc.local = false;
    disc.subscribe = false;
    app.send(Command::Options(settings, "direct".into(), Box::new(disc)));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let snap = rx.recv_timeout(left).unwrap();
        assert!(snap.error.is_empty(), "配置保存失败: {}", snap.error);
        if snap.saved {
            break;
        }
    }
}

fn wait_job(
    rx: &mpsc::Receiver<Snapshot>,
    timeout_secs: u64,
    label: &str,
    pred: impl Fn(&Job) -> bool,
) -> Job {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut trace = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            panic!("等待任务状态超时 [{label}]；期间状态轨迹: {trace:?}");
        }
        let Ok(snap) = rx.recv_timeout(left) else {
            panic!("接收快照超时 [{label}]；期间状态轨迹: {trace:?}");
        };
        if !snap.error.is_empty() {
            trace.push(format!("ERR: {}", snap.error));
        }
        if let Some(j) = snap.changed {
            trace.push(format!(
                "{}:{:?}:bytes={}:up={}:msg={}:bt={:?}",
                j.id, j.phase, j.bytes, j.uploaded_bytes, j.message, j.bt
            ));
            if pred(&j) {
                return *j;
            }
        }
        for j in snap.jobs {
            trace.push(format!(
                "ALL:{}:{:?}:bytes={}:up={}:ready={}:allow={}:msg={}:bt={:?}",
                j.id,
                j.phase,
                j.bytes,
                j.uploaded_bytes,
                j.seed_ready,
                j.allow_upload,
                j.message,
                j.bt
            ));
            if pred(&j) {
                return j;
            }
        }
    }
}

fn deterministic_payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i * 31 + (i >> 7)) % 251) as u8)
        .collect()
}

fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

#[test]
fn default_mode_keeps_zero_upload_and_blocks_manual_seeding() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let src_dir = dir.join("origin");
    fs::create_dir(&src_dir).unwrap();
    let payload = deterministic_payload(256 * 1024 + 97);
    let expected_hash = sha256_hex(&payload);
    let src_file = src_dir.join("default-zero.bin");
    fs::write(&src_file, &payload).unwrap();

    let seeder = Seeder::new(&src_dir);
    let torrent = dir.join("default-zero.torrent");
    let magnet = seeder.share(&src_file, &torrent, 64 * 1024, Vec::new());

    let dl_root = dir.join("app_default");
    let out_dir = dl_root.join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let (app, rx) = start_app(&dl_root);
    let settings = Settings {
        notify: false,
        ..Settings::default()
    };
    assert!(!settings.seeding.enabled);
    offline_discovery(&app, &rx, settings);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let created = rt
        .block_on(app.control(Control::Add {
            input: magnet,
            folder: out_dir.clone(),
            name: String::new(),
            sha256: expected_hash.clone(),
            single: false,
            at: None,
            seed: false,
        }))
        .unwrap();
    let id = created[0].id.clone();

    let done = wait_job(&rx, 30, "default_done", |j| {
        j.id == id && j.phase == Phase::Done
    });
    assert_eq!(done.digest, expected_hash);
    assert!(!done.allow_upload);
    assert!(done.seed_ready);
    assert_eq!(done.uploaded_bytes, 0);
    assert_eq!(done.last_listen_port, None);
    assert!(
        dl_root
            .join("data/seeds")
            .join(format!("{id}.seed"))
            .is_file()
    );
    assert_eq!(fs::read(done.target()).unwrap(), payload);

    // 全局总开关默认关闭时，手动请求做种必须显式拒绝且原成品安全留在已完成
    let err = rt
        .block_on(app.control(Control::Seed(id.clone())))
        .unwrap_err();
    assert!(err.contains("启用做种"), "{err}");
    let status = rt.block_on(app.control(Control::Status(id))).unwrap();
    assert_eq!(status[0].phase, Phase::Done);
    assert_eq!(status[0].uploaded_bytes, 0);
}

#[test]
fn loopback_readonly_seeding_serves_pieces_and_stops_at_ratio_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let seed_src = dir.join("origin");
    fs::create_dir(&seed_src).unwrap();
    let payload = deterministic_payload(512 * 1024 + 137);
    let expected_hash = sha256_hex(&payload);
    let src_file = seed_src.join("shared-pack.bin");
    fs::write(&src_file, &payload).unwrap();

    let initial_seeder = Seeder::new(&seed_src);
    let torrent = dir.join("shared-pack.torrent");
    let magnet_from_origin = initial_seeder.share(&src_file, &torrent, 64 * 1024, Vec::new());
    let torrent_bytes = fs::read(&torrent).unwrap();
    let meta = librqbit::torrent_from_bytes(&torrent_bytes).unwrap();
    let info_hash = meta.info_hash.as_string();

    // 实例 A：下载完成后自动进入只读做种，设置 1.00x 分享率上限和随机安全入站端口
    let a_root = dir.join("instance_a");
    let a_out = a_root.join("downloads");
    fs::create_dir_all(&a_out).unwrap();
    let (mut app_a, rx_a) = start_app(&a_root);
    let settings_a = Settings {
        notify: false,
        seeding: SeedingOptions {
            enabled: true,
            allow_while_downloading: false,
            seed_after_finish: true,
            ratio_limit_enabled: true,
            ratio_limit_milli: 1000, // 1.00x 分享率到达后停止
            limit_action: SeedingLimitAction::StopSeeding,
            listen_enabled: true,
            random_port: true,
            ..Default::default()
        },
        ..Settings::default()
    };
    offline_discovery(&app_a, &rx_a, settings_a.clone());

    let rt = tokio::runtime::Runtime::new().unwrap();
    let created_a = rt
        .block_on(app_a.control(Control::Add {
            input: magnet_from_origin,
            folder: a_out.clone(),
            name: String::new(),
            sha256: expected_hash.clone(),
            single: false,
            at: None,
            seed: true,
        }))
        .unwrap();
    let id_a = created_a[0].id.clone();

    let seeding_a = wait_job(&rx_a, 35, "a_seeding", |j| {
        j.id == id_a
            && j.phase == Phase::Seeding
            && j.bt.as_ref().and_then(|b| b.listen_port).is_some()
    });
    let listen_port = seeding_a.bt.unwrap().listen_port.unwrap();
    assert!(listen_port >= 1024);
    assert_eq!(seeding_a.last_listen_port, Some(listen_port));

    // 停掉初始种源：此后全网仅剩 OFDown 实例 A 作为唯一持片方
    drop(initial_seeder);
    let a_target = seeding_a.target();
    assert_eq!(sha256_hex(&fs::read(&a_target).unwrap()), expected_hash);

    // 实例 B：保持默认零上传策略，仅直连 127.0.0.1:<listen_port> 从实例 A 拉取全部分片
    let b_root = dir.join("instance_b");
    let b_out = b_root.join("downloads");
    fs::create_dir_all(&b_out).unwrap();
    let (mut app_b, rx_b) = start_app(&b_root);
    let settings_b = Settings {
        notify: false,
        ..Settings::default()
    };
    offline_discovery(&app_b, &rx_b, settings_b);

    let peer_magnet = format!("magnet:?xt=urn:btih:{info_hash}&x.pe=127.0.0.1:{listen_port}");
    let created_b = rt
        .block_on(app_b.control(Control::Add {
            input: peer_magnet,
            folder: b_out.clone(),
            name: String::new(),
            sha256: expected_hash.clone(),
            single: false,
            at: None,
            seed: false,
        }))
        .unwrap();
    let id_b = created_b[0].id.clone();

    let done_b = wait_job(&rx_b, 40, "b_done", |j| {
        j.id == id_b && j.phase == Phase::Done
    });
    assert_eq!(done_b.digest, expected_hash);
    assert_eq!(done_b.uploaded_bytes, 0);
    assert_eq!(fs::read(done_b.target()).unwrap(), payload);
    app_b.shutdown();

    // 验证实例 A 真实上传了全部分片并在达标后优雅停种回归 Done，盘上成品毫发无伤
    let stopped_a = wait_job(&rx_a, 20, "a_stopped_at_ratio", |j| {
        j.id == id_a && j.phase == Phase::Done
    });
    assert!(
        stopped_a.uploaded_bytes >= payload.len() as u64,
        "uploaded={}",
        stopped_a.uploaded_bytes
    );
    assert!(
        stopped_a.message.contains("分享率上限"),
        "{}",
        stopped_a.message
    );
    assert_eq!(stopped_a.upload_rate, 0.);
    assert_eq!(sha256_hex(&fs::read(&a_target).unwrap()), expected_hash);

    // 停种释放监听端口后，调高分享率阈值再从历史手动恢复做种，然后手动 StopSeed
    let mut raised = settings_a.seeding.clone();
    raised.ratio_limit_milli = 5000;
    rt.block_on(app_a.seeding(SeedingControl::Save(Box::new(raised))))
        .unwrap();
    rt.block_on(app_a.control(Control::Seed(id_a.clone())))
        .unwrap();
    let reseeded = wait_job(&rx_a, 20, "a_reseeded", |j| {
        j.id == id_a && j.phase == Phase::Seeding
    });
    assert_eq!(reseeded.last_listen_port, Some(listen_port));
    rt.block_on(app_a.control(Control::StopSeed(id_a.clone())))
        .unwrap();
    let manual_stop = wait_job(&rx_a, 15, "a_manual_stop", |j| {
        j.id == id_a && j.phase == Phase::Done
    });
    assert_eq!(sha256_hex(&fs::read(&a_target).unwrap()), expected_hash);
    assert_eq!(manual_stop.upload_rate, 0.);

    // 验证端口最终已关闭释放
    assert!(TcpListener::bind(("127.0.0.1", listen_port)).is_ok());
    app_a.shutdown();
}

#[test]
fn schedule_rate_plan_and_proxy_listen_lock_work_safely() {
    let mut s = Settings::default();
    s.seeding.enabled = true;
    s.seeding.global_upload_kib = 200;
    s.seeding.alternate_upload_kib = 50;
    assert_eq!(s.active_upload_limit(), (200, false));

    s.rate_plan.mode = RateMode::Alternate;
    assert_eq!(s.active_upload_limit(), (50, true));

    // 全天候覆盖定时窗口应切为备用上传上限
    s.rate_plan.mode = RateMode::Schedule;
    s.rate_plan.from_minute = 0;
    s.rate_plan.until_minute = 23 * 60 + 59;
    assert_eq!(s.active_upload_limit(), (50, true));

    // 无论端口策略如何配置，只要启用 BT 代理就必须强制禁用入站端口防真实 IP 泄露
    s.network.bt_proxy = BtProxyMode::Socks5h;
    s.network.bt_proxy_host = "127.0.0.1".into();
    s.network.bt_proxy_port = 1080;
    s.seeding.listen_enabled = true;
    s.seeding.listen_port = 6881;
    assert_eq!(
        s.seeding.effective_listen_port(true, true, Some(6881)),
        None
    );
}

#[test]
fn partial_selection_tampered_payload_and_crash_recovery_stay_safe() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let src_dir = dir.join("multi");
    fs::create_dir(&src_dir).unwrap();
    fs::write(src_dir.join("a.bin"), deterministic_payload(96 * 1024 + 37)).unwrap();
    fs::write(src_dir.join("b.bin"), deterministic_payload(96 * 1024 + 73)).unwrap();

    let seeder = Seeder::new(&src_dir);
    let tracker = LoopbackTracker::start(seeder.port);
    let torrent = dir.join("multi.torrent");
    seeder.share(&src_dir, &torrent, 32 * 1024, vec![tracker.url.clone()]);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let preview = rt
        .block_on(ofdown::preview_bt(
            &dir.join("preview_tmp"),
            torrent.to_str().unwrap(),
            false,
        ))
        .unwrap();
    assert_eq!(preview.files.len(), 2);

    let root = dir.join("app");
    let out = root.join("out");
    fs::create_dir_all(&out).unwrap();
    let (mut app, rx) = start_app(&root);
    let settings = Settings {
        notify: false,
        seeding: SeedingOptions {
            enabled: true,
            seed_after_finish: false,
            listen_enabled: false,
            ..Default::default()
        },
        ..Settings::default()
    };
    offline_discovery(&app, &rx, settings);

    // 1. 部分选文件（只下 1 个文件）：完成后 seed_ready=false，禁止独立做种
    let partial = rt
        .block_on(app.control(Control::AddBt {
            input: torrent.to_string_lossy().into(),
            folder: out.clone(),
            name: "PartialSeed".into(),
            sha256: String::new(),
            selection: ofdown::BtSelection {
                info_hash: preview.info_hash.clone(),
                files: vec![preview.files[0].index],
            },
            public: false,
            paused: false,
            at: None,
            seed: true,
        }))
        .unwrap();
    let pid = partial[0].id.clone();
    let done_partial = wait_job(&rx, 30, "partial_done", |j| {
        j.id == pid && j.phase == Phase::Done
    });
    assert!(!done_partial.seed_ready);
    assert!(!root.join("data/seeds").join(format!("{pid}.seed")).exists());
    let partial_err = rt.block_on(app.control(Control::Seed(pid))).unwrap_err();
    assert!(
        partial_err.contains("缺少完整种子做种缓存"),
        "{partial_err}"
    );

    // 2. 全选多文件完成后生成缓存；外部篡改目标文件大小后拒绝对外做种且不删除成品
    let full = rt
        .block_on(app.control(Control::AddBt {
            input: torrent.to_string_lossy().into(),
            folder: out.clone(),
            name: "FullSeed".into(),
            sha256: String::new(),
            selection: ofdown::BtSelection {
                info_hash: preview.info_hash,
                files: preview.files.iter().map(|f| f.index).collect(),
            },
            public: false,
            paused: false,
            at: None,
            seed: true,
        }))
        .unwrap();
    let fid = full[0].id.clone();
    let done_full = wait_job(&rx, 30, "full_done", |j| {
        j.id == fid && j.phase == Phase::Done
    });
    assert!(done_full.seed_ready);
    let seed_file = root.join("data/seeds").join(format!("{fid}.seed"));
    assert!(seed_file.is_file());

    // 外部恶意截断成品中第一个文件
    let victim = done_full.target().join(&preview.files[0].path);
    fs::write(&victim, b"tampered").unwrap();
    rt.block_on(app.control(Control::Seed(fid.clone())))
        .unwrap();
    let rejected = wait_job(&rx, 20, "rejected_tamper", |j| {
        j.id == fid
            && j.phase == Phase::Done
            && (j.message.contains("已变更") || j.message.contains("不一致"))
    });
    assert!(victim.is_file(), "做种校验失败不得删除盘上成品文件");

    // 3. 删除历史记录：移除任务和 .seed 缓存，成品文件依然安全保留在磁盘
    app.send(Command::Remove(rejected.id.clone()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while seed_file.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!seed_file.exists());
    assert!(victim.is_file());
    app.shutdown();

    // 4. 模拟做种途中崩溃：重启时 Phase::Seeding 自动复原为 Phase::Done 留在历史页
    let mut crashed = done_full.clone();
    crashed.id = "00112233445566778899aabbccddeeff".into();
    crashed.phase = Phase::Seeding;
    let db = rusqlite::Connection::open(root.join("data/tasks.sqlite3")).unwrap();
    let data_json = serde_json::to_string(&crashed).unwrap();
    db.execute(
        "INSERT OR REPLACE INTO tasks(id, data, name_key, kind) VALUES(?1, ?2, NULL, NULL)",
        [&crashed.id, &data_json],
    )
    .unwrap();
    drop(db);

    let (mut app2, rx2) = start_app(&root);
    let snap = rx2.recv_timeout(Duration::from_secs(5)).unwrap();
    let recovered = snap.jobs.iter().find(|j| j.id == crashed.id).unwrap();
    assert_eq!(recovered.phase, Phase::Done);
    assert!(recovered.message.contains("已恢复完成状态"));
    app2.send(Command::History(HistoryFilter::default()));
    app2.shutdown();
}

#[test]
fn ofdown_cli_seeding_config_and_validation_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("cli-home");
    fs::create_dir_all(&home).unwrap();
    let cli = env!("CARGO_BIN_EXE_ofdown-cli");

    let run = |args: &[&str]| {
        Process::new(cli)
            .env("OFDOWN_HOME", &home)
            .arg("--json")
            .args(args)
            .output()
            .unwrap()
    };

    // 默认做种设置严格全关
    let init = run(&["seeding-config"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let opts: SeedingOptions = serde_json::from_slice(&init.stdout).unwrap();
    assert!(!opts.enabled && !opts.allow_while_downloading && !opts.listen_enabled);

    // 写入参数后重新读回验证持久性与精度
    let updated = run(&[
        "seeding-config",
        "--enable",
        "true",
        "--while-downloading",
        "true",
        "--after-finish",
        "true",
        "--upload-limit",
        "512",
        "--alt-upload-limit",
        "128",
        "--max-seeds",
        "4",
        "--slow-kib",
        "15",
        "--ratio-enable",
        "true",
        "--ratio",
        "1.5",
        "--duration-enable",
        "true",
        "--duration-min",
        "90",
        "--limit-action",
        "pause",
        "--prevent-sleep",
        "false",
        "--listen",
        "true",
        "--port",
        "16889",
    ]);
    assert!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );
    let check = run(&["seeding-config"]);
    assert!(check.status.success());
    let reread: SeedingOptions = serde_json::from_slice(&check.stdout).unwrap();
    assert!(reread.enabled);
    assert!(reread.allow_while_downloading);
    assert!(reread.seed_after_finish);
    assert_eq!(reread.global_upload_kib, 512);
    assert_eq!(reread.alternate_upload_kib, 128);
    assert_eq!(reread.max_active_seeds, 4);
    assert_eq!(reread.upload_slow_kib, 15);
    assert!(reread.ratio_limit_enabled);
    assert_eq!(reread.ratio_limit_milli, 1500);
    assert!(reread.duration_limit_enabled);
    assert_eq!(reread.duration_limit_minutes, 90);
    assert_eq!(reread.limit_action, SeedingLimitAction::PauseSeeding);
    assert!(!reread.prevent_sleep_while_seeding);
    assert!(reread.listen_enabled);
    assert_eq!(reread.listen_port, 16889);

    // 越界端口必须拒绝并返回非零退出码
    let invalid = run(&["seeding-config", "--port", "80"]);
    assert!(!invalid.status.success());
}
