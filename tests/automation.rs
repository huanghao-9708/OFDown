//! 第七阶段自动化端到端集成测试：RSS 抓取、代理认证复用、规则引擎、智能剧集与 REPACK 升级、
//! 冷却期与去重、监控目录扫描导入、BT 内容布局发布、以及禁止命令注入边界。
#[cfg(feature = "bt")]
use ofdown::WatchFolder;
use ofdown::{
    AutomationControl, AutomationProfile, AutomationReply, AutomationReport, Command, Phase,
    RssFeedConfig, RssOptions, RssRule, RuleAddMode, SaveOptions, Service, Settings, Snapshot,
    TorrentContentLayout, WatchOptions,
};

fn b64_encode(input: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = *chunk.get(1).unwrap_or(&0) as usize;
        let b2 = *chunk.get(2).unwrap_or(&0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[(n >> 18) & 63] as char);
        out.push(TBL[(n >> 12) & 63] as char);
        out.push(if chunk.len() > 1 {
            TBL[(n >> 6) & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TBL[n & 63] as char
        } else {
            '='
        });
    }
    out
}
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command as Process, Output},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[cfg(feature = "bt")]
#[allow(dead_code)]
#[path = "../src/smoke/seeder.rs"]
mod seeder;

fn wait_for<F>(rx: &mpsc::Receiver<Snapshot>, mut cond: F) -> Snapshot
where
    F: FnMut(&Snapshot) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let remain = deadline.saturating_duration_since(Instant::now());
        let snap = rx.recv_timeout(remain).expect("等待快照超时");
        assert!(snap.error.is_empty(), "意外错误：{}", snap.error);
        if cond(&snap) {
            return snap;
        }
    }
}

fn cli_json(home: &Path, args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_ofdown-cli"))
        .env("OFDOWN_HOME", home)
        .arg("--json")
        .args(args)
        .output()
        .unwrap()
}

/// 启动本地带 Basic 认证校验的模拟 HTTP 代理服务器，直接返回指定 RSS XML，验证第六阶段代理与凭据复用。
fn spawn_auth_proxy_rss(
    expected_auth: String,
    rss_xml: String,
) -> (u16, Arc<AtomicUsize>, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let _ = tx.send(req.clone());
            let lower = req.to_ascii_lowercase();
            let auth_line = lower
                .lines()
                .find(|l| l.starts_with("proxy-authorization:"))
                .map(|l| l.trim().to_owned())
                .unwrap_or_default();
            let expected_hdr = format!(
                "proxy-authorization: basic {}",
                expected_auth.to_ascii_lowercase()
            );
            if auth_line != expected_hdr {
                let _ = write!(
                    stream,
                    "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"ofdown\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                continue;
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                rss_xml.len(),
                rss_xml
            );
        }
    });
    (port, hits, rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rss_loopback_proxy_smart_repack_dedup_and_safety_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("db");
    let save_dir = dir.path().join("custom_shows");
    std::fs::create_dir_all(&save_dir).unwrap();

    let (tx, rx) = mpsc::channel();
    let service = Service::start(home.clone(), move |snap| {
        let _ = tx.send(snap);
    })
    .unwrap();
    service
        .listen(|_, reply| {
            let _ = reply.send(false);
        })
        .unwrap();

    // 默认禁用状态应返回空报告且无任务
    let AutomationReply::Report(init_report) =
        service.automation(AutomationControl::Status).await.unwrap()
    else {
        panic!("应返回自动化状态报告");
    };
    assert!(!init_report.rss_enabled);
    assert!(!init_report.auto_download_enabled);
    assert!(!init_report.watch_enabled);
    assert!(init_report.feeds.is_empty());

    // 准备带 token 的 RSS 源与恶意/重复/REPACK 条目
    let rss_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0"><channel><title>Local Test</title>
<item>
  <title>SpaceShow.S01E01.1080p.WEB.mp4</title>
  <enclosure url="https://cdn.example.invalid/ep01.mp4?passkey=tok_hidden" type="video/mp4" />
</item>
<item>
  <title>SpaceShow.S01E01.720p.Duplicate.mp4</title>
  <enclosure url="https://cdn.example.invalid/ep01-720.mp4" type="video/mp4" />
</item>
<item>
  <title>SpaceShow.S01E01.1080p.REPACK.mp4</title>
  <enclosure url="https://cdn.example.invalid/ep01-repack.mp4" type="video/mp4" />
</item>
<item>
  <title>EvilPayload --exec=calc.exe &amp;&amp; whoami</title>
  <link>file:///C:/Windows/System32/calc.exe</link>
</item>
</channel></rss>"#
        .to_owned();

    let creds_b64 = b64_encode(b"rss_user:super_secret_pw");
    let (proxy_port, proxy_hits, proxy_reqs) = spawn_auth_proxy_rss(creds_b64, rss_xml);

    // 1. 通过全局 Profile 设置 HTTP 代理及 Basic 身份认证
    let mut settings = Settings::default();
    settings.network.http_proxy_auth = true;
    let creds = ofdown::ProxyCredentials {
        http_username: "rss_user".into(),
        http_password: "super_secret_pw".into(),
        ..Default::default()
    };
    service.send(Command::SaveProfile {
        settings,
        proxy: format!("http://127.0.0.1:{proxy_port}"),
        discovery: None,
        destinations: Box::new(SaveOptions::default()),
        credentials: Box::new(creds),
        keep_http_password: false,
        keep_bt_password: false,
    });
    wait_for(&rx, |s| s.saved);

    // 2. 配置 RSS 订阅源（含敏感查询串）+ 智能剧集规则（指定视频分类、自定义目录、添后暂停）
    let feed_url = "http://127.0.0.1:19999/feed.xml?passkey=very_secret_rss_key";
    let feed = RssFeedConfig {
        id: "feed_local".into(),
        name: "本地代理源".into(),
        url: feed_url.into(),
        enabled: true,
        auto_download: true,
    };
    let rule = RssRule {
        id: "rule_space".into(),
        name: "SpaceShow 追更".into(),
        enabled: true,
        use_regex: false,
        must_contain: "SpaceShow 1080p|720p".into(),
        must_not: "CAM".into(),
        episode_filter: "1x01-1x04;".into(),
        smart_filter: true,
        category: "视频".into(),
        save_to_other: true,
        save_folder: Some(save_dir.clone()),
        ignore_days: 0,
        add_mode: RuleAddMode::AlwaysPaused,
        content_layout: TorrentContentLayout::Subfolder,
        feed_urls: vec![feed_url.into()],
        ..Default::default()
    };
    let profile = AutomationProfile {
        rss: RssOptions {
            enabled: true,
            refresh_minutes: 30,
            max_articles_per_feed: 50,
            auto_download_enabled: true,
            smart_repack_proper: true,
            smart_filter_hint: String::new(),
            feeds: vec![feed],
        },
        rules: vec![rule],
        watch: WatchOptions::default(),
    };
    service.send(Command::SaveAutomation(Box::new(profile)));
    wait_for(&rx, |s| {
        s.automation
            .as_ref()
            .is_some_and(|a| a.last_notice == "自动化设置已加密保存")
    });

    // 3. 触发 CLI/IPC 刷新，验证走了加密代理且正确过滤/入队/去重
    let AutomationReply::Report(report) = service
        .automation(AutomationControl::RefreshRss { run_rules: true })
        .await
        .unwrap()
    else {
        panic!("应返回 RSS 刷新报告");
    };
    assert!(
        proxy_hits.load(Ordering::SeqCst) >= 1,
        "RSS 抓取必须通过已配置的全局 HTTP 代理"
    );
    let raw_req = proxy_reqs.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(
        raw_req
            .to_ascii_lowercase()
            .contains("proxy-authorization: basic ")
    );
    assert!(
        raw_req.contains("passkey=very_secret_rss_key"),
        "上游请求应发送真实订阅 URL"
    );

    // 脱敏投影检查：CLI/JSON 输出绝不能泄露 RSS passkey 或下载 token
    let report_json = serde_json::to_string(&report).unwrap();
    assert!(!report_json.contains("very_secret_rss_key"));
    assert!(!report_json.contains("tok_hidden"));
    assert!(!report_json.contains("super_secret_pw"));
    assert_eq!(report.articles.len(), 3, "file:// 恶意条目必须被剔除");

    // 确认仅添加了 E01 与 REPACK 共 2 个暂停任务到 custom_shows/视频，720p 重复集被智能过滤
    let snap = wait_for(&rx, |s| s.jobs.len() == 2);
    for job in &snap.jobs {
        assert_eq!(job.phase, Phase::Paused);
        assert_eq!(job.folder, save_dir.join("视频"));
        assert_eq!(job.content_layout, TorrentContentLayout::Subfolder);
    }

    // 再次刷新不得重复添加同一文章
    let _ = service
        .automation(AutomationControl::RefreshRss { run_rules: true })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let list_out = cli_json(&home, &["list"]);
    assert!(list_out.status.success());
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(jobs.len(), 2, "重复刷新绝不能重复入队已处理条目的任务");

    // CLI rss status 走运行的实例并脱敏
    let rss_out = cli_json(&home, &["rss", "status"]);
    assert!(
        rss_out.status.success(),
        "{}",
        String::from_utf8_lossy(&rss_out.stderr)
    );
    let cli_report: AutomationReport = serde_json::from_slice(&rss_out.stdout).unwrap();
    assert_eq!(cli_report.feeds.len(), 1);
    assert!(!cli_report.feeds[0].host.contains("very_secret_rss_key"));
}

#[cfg(feature = "bt")]
#[test]
fn watch_folder_discovery_dedup_and_rules_json_cli_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("db");
    let watch_dir = dir.path().join("watch");
    let override_dir = dir.path().join("override_dl");
    std::fs::create_dir_all(&watch_dir).unwrap();
    std::fs::create_dir_all(&override_dir).unwrap();

    // 使用非 piece_length 整数倍生成有效 .torrent，并额外放入损坏的占位文件测试容错
    let data_file = dir.path().join("Debian-Live-Sample.iso");
    std::fs::write(&data_file, vec![99u8; 192 * 1024 + 17]).unwrap();
    let torrent_file = watch_dir.join("Debian-Live-Sample.torrent");
    let seeder = seeder::Seeder::new(dir.path());
    seeder.share(&data_file, &torrent_file, 64 * 1024, Vec::new());
    drop(seeder);
    std::fs::write(watch_dir.join("broken.torrent"), b"not-a-bencode-torrent").unwrap();

    let (tx, rx) = mpsc::channel();
    let service = Service::start(home.clone(), move |s| {
        let _ = tx.send(s);
    })
    .unwrap();
    service
        .listen(|_, reply| {
            let _ = reply.send(false);
        })
        .unwrap();

    let profile = AutomationProfile {
        rss: RssOptions::default(),
        rules: vec![RssRule {
            id: "export_rule_1".into(),
            name: "ISO 规则".into(),
            must_contain: "*.iso".into(),
            category: "软件".into(),
            add_mode: RuleAddMode::AlwaysPaused,
            ..Default::default()
        }],
        watch: WatchOptions {
            enabled: false,
            folders: vec![WatchFolder {
                id: "w1".into(),
                folder: watch_dir.clone(),
                save_folder: Some(override_dir.clone()),
                enabled: true,
                auto_start: false,
            }],
        },
    };
    service.send(Command::SaveAutomation(Box::new(profile)));
    wait_for(&rx, |s| {
        s.automation
            .as_ref()
            .is_some_and(|a| a.last_notice == "自动化设置已加密保存")
    });

    // 1. 只读 scan 发现 1 项有效种子且尚未创建任何下载任务
    let scan_only = cli_json(&home, &["watch", "scan"]);
    assert!(scan_only.status.success());
    let report1: AutomationReport = serde_json::from_slice(&scan_only.stdout).unwrap();
    assert_eq!(report1.watch_candidates.len(), 1);
    assert!(!report1.watch_candidates[0].already_seen);
    let jobs0: Vec<serde_json::Value> =
        serde_json::from_slice(&cli_json(&home, &["list"]).stdout).unwrap();
    assert!(jobs0.is_empty());

    // 2. scan --import 将其导入到覆盖保存目录（暂停状态）并记为已见过
    let scan_import = cli_json(&home, &["watch", "scan", "--import"]);
    assert!(scan_import.status.success());
    wait_for(&rx, |s| s.jobs.len() == 1);
    let jobs1: Vec<serde_json::Value> =
        serde_json::from_slice(&cli_json(&home, &["list"]).stdout).unwrap();
    assert_eq!(jobs1.len(), 1);
    assert_eq!(jobs1[0]["name"], "Debian-Live-Sample.iso");

    // 3. 再次 scan --import 必须按 info_hash 去重不再添加第二个任务
    let scan_again = cli_json(&home, &["watch", "scan", "--import"]);
    assert!(scan_again.status.success());
    let report2: AutomationReport = serde_json::from_slice(&scan_again.stdout).unwrap();
    assert!(report2.watch_candidates[0].already_seen);
    let jobs2: Vec<serde_json::Value> =
        serde_json::from_slice(&cli_json(&home, &["list"]).stdout).unwrap();
    assert_eq!(jobs2.len(), 1);

    // 4. RSS 规则 JSON 导出 -> 导入 -> 非法规则拒绝
    let exported = cli_json(&home, &["rss", "export"]);
    assert!(exported.status.success());
    let rules_path = dir.path().join("exported.json");
    std::fs::write(&rules_path, &exported.stdout).unwrap();

    let imported = cli_json(&home, &["rss", "import", rules_path.to_str().unwrap()]);
    assert!(imported.status.success());

    let bad_path = dir.path().join("bad.json");
    std::fs::write(
        &bad_path,
        r#"{"version":1,"rules":[{"name":"bad","save_to_other":true,"save_folder":"relative/dir"}]}"#,
    )
    .unwrap();
    assert!(
        !cli_json(&home, &["rss", "import", bad_path.to_str().unwrap()])
            .status
            .success()
    );
}

#[cfg(feature = "bt")]
#[test]
fn rule_with_subfolder_content_layout_publishes_directory_for_single_file_bt() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("db");
    let seed_dir = dir.path().join("seed");
    let out_dir = dir.path().join("out");
    let rss_dir = dir.path().join("rss_out");
    std::fs::create_dir_all(&seed_dir).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&rss_dir).unwrap();

    let payload = vec![55u8; 192 * 1024 + 17];
    let media_file = seed_dir.join("One-Episode.mkv");
    std::fs::write(&media_file, &payload).unwrap();
    let seeder = seeder::Seeder::new(&seed_dir);
    let magnet = seeder.share(
        &media_file,
        &dir.path().join("one.torrent"),
        64 * 1024,
        Vec::new(),
    );

    let rss_xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0"><channel><title>BT Feed</title>
<item>
  <title>One-Episode.S01E01.1080p.mkv</title>
  <enclosure url="{}" type="application/x-bittorrent" />
</item>
</channel></rss>"#,
        magnet.replace('&', "&amp;")
    );
    let (proxy_port, _, _) = spawn_auth_proxy_rss(b64_encode(b"u:p"), rss_xml);

    let (tx, rx) = mpsc::channel();
    let service = Service::start(home.clone(), move |s| {
        let _ = tx.send(s);
    })
    .unwrap();
    service
        .listen(|_, reply| {
            let _ = reply.send(false);
        })
        .unwrap();

    let mut settings = Settings::default();
    settings.network.http_proxy_auth = true;
    let creds = ofdown::ProxyCredentials {
        http_username: "u".into(),
        http_password: "p".into(),
        ..Default::default()
    };
    service.send(Command::SaveProfile {
        settings,
        proxy: format!("http://127.0.0.1:{proxy_port}"),
        discovery: None,
        destinations: Box::new(SaveOptions {
            default_folder: Some(out_dir.clone()),
            ..Default::default()
        }),
        credentials: Box::new(creds),
        keep_http_password: false,
        keep_bt_password: false,
    });
    wait_for(&rx, |s| s.saved);

    let profile = AutomationProfile {
        rss: RssOptions {
            enabled: true,
            auto_download_enabled: true,
            feeds: vec![RssFeedConfig {
                id: "bt_f".into(),
                name: "BT 回环".into(),
                url: "http://127.0.0.1:9999/feed.xml".into(),
                enabled: true,
                auto_download: true,
            }],
            ..Default::default()
        },
        rules: vec![RssRule {
            id: "r_sub".into(),
            name: "子目录布局测试".into(),
            enabled: true,
            must_contain: "One-Episode".into(),
            category: "视频".into(),
            save_to_other: true,
            save_folder: Some(rss_dir.clone()),
            add_mode: RuleAddMode::StartImmediately,
            content_layout: TorrentContentLayout::Subfolder,
            ..Default::default()
        }],
        watch: WatchOptions::default(),
    };
    service.send(Command::SaveAutomation(Box::new(profile)));
    wait_for(&rx, |s| {
        s.automation
            .as_ref()
            .is_some_and(|a| a.last_notice == "自动化设置已加密保存")
    });

    let _ = rt
        .block_on(service.automation(AutomationControl::RefreshRss { run_rules: true }))
        .unwrap();

    // 等待 BT 下载完成，验证单文件在 Subfolder 策略下被封装进子目录内发布
    let snap = wait_for(&rx, |s| s.jobs.len() == 1 && s.jobs[0].phase == Phase::Done);
    let job = &snap.jobs[0];
    assert!(job.directory, "Subfolder 策略下应以子目录形式发布");
    let published_dir = job.target();
    assert!(published_dir.is_dir());
    let inner_file = published_dir.join("One-Episode.mkv");
    assert_eq!(std::fs::read(&inner_file).unwrap(), payload);
    drop(seeder);
}

#[test]
fn review_regressions_dirs_watch_cursor_dedupe_fair_cache_and_export_sanitization() {
    use ofdown::automation::{
        AutomationState, export_rules_json, import_rules_json, parse_feed_xml,
        plan_rule_downloads_for_articles, resolve_base_folder,
    };

    let tmp = tempfile::tempdir().unwrap();
    let fallback = tmp.path().join("fallback");
    std::fs::create_dir(&fallback).unwrap();
    let missing_dir = tmp.path().join("unplugged-drive");

    // 1. 问题 10：明确配置但已失效的默认目录/规则目录绝不静默改存备用目录
    let bad_dest = SaveOptions {
        default_folder: Some(missing_dir.clone()),
        ..Default::default()
    };
    assert!(resolve_base_folder(&bad_dest, &fallback).is_err());

    let feed = RssFeedConfig {
        id: "f1".into(),
        name: "测试源".into(),
        url: "https://example.org/rss.xml?token=SUPER_SECRET_TOK".into(),
        enabled: true,
        auto_download: true,
    };
    let rule = RssRule {
        id: "r1".into(),
        name: "剧集规则".into(),
        enabled: true,
        save_to_other: true,
        save_folder: Some(missing_dir),
        feed_urls: vec![feed.url.clone()],
        ..Default::default()
    };
    let profile = AutomationProfile {
        rss: RssOptions {
            enabled: true,
            auto_download_enabled: true,
            feeds: vec![feed.clone()],
            ..Default::default()
        },
        rules: vec![rule.clone()],
        watch: WatchOptions::default(),
    };
    let xml = r#"<rss version="2.0"><channel>
        <item><title>Show.S01E01</title><guid>ep-1</guid><enclosure url="https://cdn.example.org/ep1.torrent?sig=aaa"/></item>
        <item><title>Show.S01E01</title><guid>ep-1</guid><enclosure url="https://cdn.example.org/ep1.torrent?sig=bbb"/></item>
        <item><title>Show.S01E01.REPACK</title><guid>ep-1</guid><enclosure url="https://cdn.example.org/ep1-r.torrent?sig=ccc"/></item>
    </channel></rss>"#;
    let parsed = parse_feed_xml(&feed, xml, 50).unwrap();
    // 问题 12：同 GUID 仅更换 query 应去重，REPACK 更新应保留，.torrent 标为「种子附件」
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].protocol_label, "种子附件");
    let mut st = AutomationState::default();
    let (planned, errs) = plan_rule_downloads_for_articles(
        &profile,
        &parsed,
        &mut st,
        &SaveOptions::default(),
        &fallback,
        1_000_000,
    );
    assert!(planned.is_empty());
    assert_eq!(errs.len(), 1);
    assert!(errs[0].contains("剧集规则"));
    assert!(
        st.seen_entries.is_empty(),
        "目录失效跳过时不得提前写入去重状态"
    );

    // 2. 问题 16：导出规则绝不含查询参数中的明文令牌
    let mut exportable_rule = rule;
    exportable_rule.save_folder = Some(fallback.clone());
    let exported = export_rules_json(&[exportable_rule]).unwrap();
    assert!(!exported.contains("SUPER_SECRET_TOK"));
    let imported = import_rules_json(&exported).unwrap();
    assert!(imported[0].needs_feed_rebind);
    assert!(imported[0].feed_urls.is_empty());

    // 3. 问题 12：公平缓存裁切，3 个源各 500 条不得把第一个源挤成 0 条
    let mut cache = AutomationState::default();
    for fid in ["a", "b", "c"] {
        let arts: Vec<_> = (0..500)
            .map(|i| ofdown::automation::RssArticle {
                entry_key: format!("{fid}-{i}"),
                feed_id: fid.into(),
                feed_name: fid.into(),
                title: format!("Item {fid}-{i}"),
                download_url: format!("https://cdn.example.org/{fid}/{i}.zip"),
                source_label: "https://cdn.example.org".into(),
                protocol_label: "HTTP".into(),
                published_at: None,
                guid: format!("{fid}-{i}"),
            })
            .collect();
        cache.merge_feed_articles(fid, 1000, arts, 100);
    }
    assert!(cache.articles.iter().any(|a| a.feed_id == "a"));
    assert!(cache.articles.iter().any(|a| a.feed_id == "b"));
    assert!(cache.articles.iter().any(|a| a.feed_id == "c"));

    // 4. 问题 12：预编译正则性能验证（1000 条 × 8 条正则规则）
    let mut perf_rules = Vec::new();
    for i in 0..8 {
        perf_rules.push(RssRule {
            id: format!("pr-{i}"),
            name: format!("正则-{i}"),
            enabled: true,
            use_regex: true,
            must_contain: format!("never_match_{i}_[0-9]{{2,4}}"),
            ..Default::default()
        });
    }
    let perf_profile = AutomationProfile {
        rss: RssOptions {
            enabled: true,
            auto_download_enabled: true,
            feeds: vec![feed.clone()],
            ..Default::default()
        },
        rules: perf_rules,
        watch: WatchOptions::default(),
    };
    let mut perf_state = AutomationState::default();
    let t0 = Instant::now();
    let _ = plan_rule_downloads_for_articles(
        &perf_profile,
        &cache.articles,
        &mut perf_state,
        &SaveOptions::default(),
        &fallback,
        1_000_000,
    );
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "预编译正则评估 1000 条 × 8 条规则不应耗时过久，实际 {:?}",
        t0.elapsed()
    );

    // 5. 问题 11：监控目录有 512 个普通文件时，排在后方的 `.torrent` 必须被扫描发现
    #[cfg(feature = "bt")]
    {
        let watch_dir = tmp.path().join("watch");
        std::fs::create_dir(&watch_dir).unwrap();
        for i in 0..512 {
            std::fs::write(watch_dir.join(format!("aaa-{i:04}.txt")), b"noise").unwrap();
        }
        let seed_dir = tmp.path().join("seed");
        std::fs::create_dir(&seed_dir).unwrap();
        let src_file = seed_dir.join("cursor.bin");
        std::fs::write(&src_file, b"hello watch cursor").unwrap();
        let torrent_path = seed_dir.join("cursor.torrent");
        let seeder = seeder::Seeder::new(&seed_dir);
        let _ = seeder.share(&src_file, &torrent_path, 16 * 1024, Vec::new());
        let torrent_bytes = std::fs::read(&torrent_path).unwrap();
        std::fs::write(watch_dir.join("zzz-target.torrent"), torrent_bytes).unwrap();
        let watch_opts = WatchOptions {
            enabled: true,
            folders: vec![WatchFolder {
                id: "w1".into(),
                folder: watch_dir,
                save_folder: None,
                enabled: true,
                auto_start: false,
            }],
        };
        let mut ws = AutomationState::default();
        let cands = ofdown::automation::scan_watch_folders_cursor(
            &watch_opts,
            &mut ws,
            &std::collections::HashSet::new(),
        );
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].file_name, "zzz-target.torrent");
    }
}
