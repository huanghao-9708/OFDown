use ofdown::{Command, Phase, Service, Snapshot};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

#[test]
#[ignore = "Optional HTTPS connectivity check"]
fn public_https() {
    let d = tempfile::tempdir().unwrap();
    let (service, rx) = start(&d);
    service.send(Command::Add {
        single: false,
        url: "https://example.com/".into(),
        name: "test.html".into(),
        folder: d.path().to_path_buf(),
        expected: String::new(),
    });
    let result = wait(&rx, |s| {
        s.jobs
            .first()
            .is_some_and(|j| matches!(j.phase, Phase::Done | Phase::Problem))
    });
    let j = &result.jobs[0];
    assert_eq!(j.phase, Phase::Done, "{}", j.message);
    assert!(
        fs::read_to_string(j.target())
            .unwrap()
            .contains("Example Domain")
    );
}

struct Server {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    body: Arc<Vec<u8>>,
}
fn server(mode: &'static str) -> Server {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/sample.bin?secret=private-value",
        socket.local_addr().unwrap()
    );
    let body = Arc::new((0..1_048_576).map(|i| (i % 251) as u8).collect::<Vec<_>>());
    let requests = Arc::new(Mutex::new(vec![]));
    let srv = Server {
        url,
        requests: requests.clone(),
        body: body.clone(),
    };
    thread::spawn(move || {
        for s in socket.incoming() {
            let mut s = s.unwrap();
            let body = body.clone();
            let requests = requests.clone();
            thread::spawn(move || {
                let mut bytes = vec![];
                while !bytes.ends_with(b"\r\n\r\n") {
                    let mut b = [0];
                    if s.read_exact(&mut b).is_err() {
                        return;
                    }
                    bytes.push(b[0]);
                }
                let text = String::from_utf8(bytes).unwrap().to_lowercase();
                let offset = text
                    .lines()
                    .find_map(|l| l.strip_prefix("range: bytes="))
                    .map(|s| s.trim_end_matches('-').parse::<usize>().unwrap())
                    .unwrap_or(0);
                requests.lock().unwrap().push(text);
                let len = body.len();
                let tag = if mode == "changed" && offset > 0 {
                    "v2"
                } else {
                    "v1"
                };
                let mut start = offset;
                let header = match mode {
                    "busy" => {
                        "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nRetry-After: 3\r\n".into()
                    }
                    "empty" => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n".into(),
                    "error" => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n".into(),
                    "chunked" => "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n".into(),
                    "range416" if offset > 0 => format!(
                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\n"
                    ),
                    _ if offset > 0 && mode != "ignore" => {
                        let reported = if mode == "wrong" { offset - 1 } else { offset };
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {reported}-{}/{len}\r\nContent-Length: {}\r\n",
                            len - 1,
                            len - offset
                        )
                    }
                    _ => {
                        start = 0;
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n")
                    }
                };
                let validator = if mode == "weak" {
                    "ETag: W/\"weak\"\r\n".into()
                } else {
                    format!("ETag: \"{tag}\"\r\n")
                };
                if write!(
                    s,
                    "{header}{validator}Accept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                )
                .is_err()
                {
                    return;
                }
                if mode == "chunked" {
                    let _ = s.write_all(b"4\r\ntest\r\n0\r\n\r\n");
                    return;
                }
                if mode == "empty" || mode == "error" || mode == "busy" {
                    return;
                }
                let end = if mode == "short" && offset == 0 {
                    len / 3
                } else {
                    len
                };
                for chunk in body[start..end].chunks(16384) {
                    if s.write_all(chunk).is_err() {
                        return;
                    }
                    if mode == "crash" && offset == 0 {
                        thread::sleep(Duration::from_millis(60))
                    }
                    if mode == "slow"
                        || mode == "weak"
                        || mode == "ignore"
                        || mode == "wrong"
                        || mode == "range416"
                        || mode == "changed"
                    {
                        thread::sleep(Duration::from_millis(9))
                    }
                }
            });
        }
    });
    srv
}
fn start(dir: &TempDir) -> (Service, Receiver<Snapshot>) {
    let (tx, rx) = mpsc::channel();
    (
        Service::start(dir.path().join("db"), move |s| {
            let _ = tx.send(s);
        })
        .unwrap(),
        rx,
    )
}
fn wait(rx: &Receiver<Snapshot>, ok: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let s = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(s.error.is_empty(), "{}", s.error);
        if ok(&s) {
            return s;
        }
    }
}
fn phase(rx: &Receiver<Snapshot>, p: Phase) -> ofdown::Job {
    wait(rx, |s| s.jobs.first().is_some_and(|j| j.phase == p))
        .jobs
        .remove(0)
}
fn add(s: &Service, d: &TempDir, srv: &Server, hash: String) {
    s.send(Command::Add {
        single: false,
        url: srv.url.clone(),
        name: String::new(),
        folder: d.path().into(),
        expected: hash,
    });
}
fn pause(s: &Service, rx: &Receiver<Snapshot>) -> ofdown::Job {
    let j = wait(rx, |s| {
        s.jobs
            .first()
            .is_some_and(|j| j.phase == Phase::Running && j.bytes > 0)
    })
    .jobs
    .remove(0);
    s.send(Command::Toggle(j.id));
    phase(rx, Phase::Paused)
}
#[test]
fn verify_no_overwrite_and_remove() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    fs::write(d.path().join("sample.bin"), b"keep").unwrap();
    add(&s, &d, &srv, format!("{:x}", Sha256::digest(&*srv.body)));
    let j = phase(&rx, Phase::Done);
    assert_eq!(j.name, "sample (1).bin");
    assert_eq!(fs::read(j.target()).unwrap(), *srv.body);
    assert_eq!(fs::read(d.path().join("sample.bin")).unwrap(), b"keep");
    s.send(Command::Remove(j.id.clone()));
    wait(&rx, |s| s.jobs.is_empty());
    assert!(j.target().exists());
    assert!(!j.part().exists());
}
#[test]
fn resume_after_restart() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("slow");
    let (s, rx) = start(&d);
    assert!(Service::start(d.path().join("db"), |_| {}).is_err());
    add(&s, &d, &srv, String::new());
    let j = pause(&s, &rx);
    drop(s);
    assert_eq!(j.bytes, j.part().metadata().unwrap().len());
    let db = fs::read(d.path().join("db/tasks.sqlite3")).unwrap();
    assert!(!String::from_utf8_lossy(&db).contains("private-value"));
    fs::OpenOptions::new()
        .append(true)
        .open(j.part())
        .unwrap()
        .write_all(b"uncommitted")
        .unwrap();
    let (s, rx) = start(&d);
    let restored = phase(&rx, Phase::Paused);
    assert_eq!(restored.bytes, j.bytes);
    s.send(Command::Toggle(j.id));
    let done = phase(&rx, Phase::Done);
    assert_eq!(fs::read(done.target()).unwrap(), *srv.body);
    let r = srv.requests.lock().unwrap();
    assert!(r[1].contains(&format!("range: bytes={}-", j.bytes)));
    assert!(r[1].contains("if-range: \"v1\""));
}
#[test]
fn corrupt_responses_never_append() {
    for mode in ["ignore", "wrong", "changed", "range416"] {
        let d = tempfile::tempdir().unwrap();
        let srv = server(mode);
        let (s, rx) = start(&d);
        add(&s, &d, &srv, String::new());
        let j = pause(&s, &rx);
        let original = fs::read(j.part()).unwrap();
        s.send(Command::Toggle(j.id));
        let bad = phase(&rx, Phase::Problem);
        assert!(!bad.target().exists());
        assert_eq!(fs::read(bad.part()).unwrap(), original);
        s.send(Command::Remove(bad.id.clone()));
        wait(&rx, |s| s.jobs.is_empty());
        assert!(!bad.part().exists());
    }
}
#[test]
fn modified_partial_rejected() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("slow");
    let (s, rx) = start(&d);
    add(&s, &d, &srv, String::new());
    let j = pause(&s, &rx);
    fs::OpenOptions::new()
        .write(true)
        .open(j.part())
        .unwrap()
        .write_all(b"tamper")
        .unwrap();
    s.send(Command::Toggle(j.id));
    let bad = phase(&rx, Phase::Problem);
    assert!(bad.message.contains("内容已变化"));
    assert_eq!(srv.requests.lock().unwrap().len(), 1)
}
#[test]
fn truncated_response_can_recover() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("short");
    let (s, rx) = start(&d);
    add(&s, &d, &srv, String::new());
    let j = phase(&rx, Phase::RetryWait);
    assert!(!j.target().exists());
    let done = phase(&rx, Phase::Done);
    assert_eq!(done.attempts, 1);
    assert_eq!(fs::read(done.target()).unwrap(), *srv.body);
}
#[test]
fn failed_http_and_hash() {
    for mode in ["error", "normal"] {
        let d = tempfile::tempdir().unwrap();
        let srv = server(mode);
        let (s, rx) = start(&d);
        add(&s, &d, &srv, "0".repeat(64));
        let bad = phase(&rx, Phase::Problem);
        assert!(!bad.target().exists());
        assert_eq!(bad.needs_restart(), mode == "normal");
        assert!(
            bad.message
                .contains(if mode == "error" { "404" } else { "SHA-256" })
        );
    }
}
#[test]
fn unknown_length_and_empty() {
    for mode in ["empty", "chunked"] {
        let d = tempfile::tempdir().unwrap();
        let srv = server(mode);
        let (s, rx) = start(&d);
        add(&s, &d, &srv, String::new());
        let j = phase(&rx, Phase::Done);
        assert_eq!(j.bytes, if mode == "empty" { 0 } else { 4 });
    }
}
#[test]
fn queue_limit_and_weak_validator() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("weak");
    let (s, rx) = start(&d);
    for _ in 0..3 {
        add(&s, &d, &srv, String::new())
    }
    let queued = wait(&rx, |s| s.jobs.len() == 3);
    assert_eq!(queued.jobs[0].phase, Phase::Queued);
    let running = wait(&rx, |s| s.jobs.iter().any(|j| j.bytes > 0));
    let active = running.jobs.iter().find(|j| j.bytes > 0).unwrap();
    assert!(active.needs_restart());
    s.send(Command::Toggle(active.id.clone()));
    wait(&rx, |s| {
        s.jobs[0].phase == Phase::Running && s.jobs.iter().any(|j| j.phase == Phase::Paused)
    });
}
#[test]
fn reject_unsafe_input() {
    let d = tempfile::tempdir().unwrap();
    for n in [
        "CON.txt",
        "../file",
        "folder\\x",
        "a:stream",
        "NUL",
        "a.",
        "COM1.txt",
    ] {
        assert!(ofdown::Job::create("https://example.org/a", n, d.path(), "").is_err());
    }
    for raw in [
        "file:///C:/a",
        "http://u:p@example.org/a",
        "https://a\nhttp://b",
        "",
    ] {
        assert!(ofdown::address(raw).is_err())
    }
}

#[test]
fn shutdown_and_name_race() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("slow");
    let (s, rx) = start(&d);
    add(&s, &d, &srv, String::new());
    let running = wait(&rx, |s| {
        s.jobs
            .first()
            .is_some_and(|j| j.phase == Phase::Running && j.bytes > 0)
    });
    let original = running.jobs[0].target();
    fs::write(&original, b"keep original").unwrap();
    drop(s);
    let (s, rx) = start(&d);
    let j = phase(&rx, Phase::Paused);
    assert!(j.bytes > 0);
    s.send(Command::Toggle(j.id));
    let done = phase(&rx, Phase::Done);
    assert_ne!(done.target(), original);
    assert_eq!(fs::read(done.target()).unwrap(), *srv.body);
    assert_eq!(fs::read(original).unwrap(), b"keep original");
}

#[test]
fn abrupt_process_recovery() {
    // Exit a child without dropping the service so no graceful pause runs.
    if let Some(root) = std::env::var_os("OFDOWN_TEST_CHILD_DIR") {
        let dir = std::path::PathBuf::from(root);
        let (tx, rx) = mpsc::channel();
        let s = Service::start(dir.join("db"), move |snap| tx.send(snap).unwrap()).unwrap();
        s.send(Command::Add {
            single: false,
            url: std::env::var("OFDOWN_TEST_CHILD_SOURCE").unwrap(),
            folder: dir,
            name: "interrupted.bin".into(),
            expected: String::new(),
        });
        wait(&rx, |s| {
            s.jobs
                .first()
                .is_some_and(|j| j.phase == Phase::Running && j.bytes > 700_000)
        });
        std::process::exit(45)
    }
    let d = tempfile::tempdir().unwrap();
    let srv = server("crash");
    let code = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "abrupt_process_recovery"])
        .env("OFDOWN_TEST_CHILD_DIR", d.path())
        .env("OFDOWN_TEST_CHILD_SOURCE", &srv.url)
        .status()
        .unwrap();
    assert_eq!(code.code(), Some(45));
    let (s, rx) = start(&d);
    let j = phase(&rx, Phase::Paused);
    assert!(j.bytes > 0 && j.bytes < j.part().metadata().unwrap().len());
    assert_eq!(srv.requests.lock().unwrap().len(), 1);
    s.send(Command::Toggle(j.id));
    let done = phase(&rx, Phase::Done);
    assert_eq!(fs::read(done.target()).unwrap(), *srv.body);
}

#[test]
fn do_not_delete_replaced_file() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("slow");
    let (s, rx) = start(&d);
    add(&s, &d, &srv, String::new());
    let j = pause(&s, &rx);
    fs::rename(j.part(), d.path().join("elsewhere")).unwrap();
    fs::write(j.part(), b"unrelated").unwrap();
    s.send(Command::Remove(j.id.clone()));
    let err = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(err.error.contains("替换"), "{}", err.error);
    assert_eq!(fs::read(j.part()).unwrap(), b"unrelated");
}

#[test]
fn batch_validates_before_creation_and_deduplicates() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    rx.recv().unwrap();
    let batch = |urls: String| {
        s.send(Command::Batch {
            urls,
            folder: d.path().into(),
            single: false,
        })
    };
    batch(format!("{}\ninvalid", srv.url));
    let bad = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(bad.jobs.is_empty());
    assert!(bad.error.contains("第 2 行"));
    assert!(srv.requests.lock().unwrap().is_empty());
    batch(format!(" {} \n\n{}#skip\r\n{}2", srv.url, srv.url, srv.url));
    let done = wait(&rx, |s| {
        s.jobs.len() == 2 && s.jobs.iter().all(|j| j.phase == Phase::Done)
    });
    assert_ne!(done.jobs[0].target(), done.jobs[1].target());
    assert_eq!(srv.requests.lock().unwrap().len(), 2);
    for j in done.jobs {
        assert_eq!(fs::read(j.target()).unwrap(), *srv.body);
    }
    let huge = (0..101)
        .map(|n| format!("http://example.org/{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(ofdown::batch_urls(&huge).is_err());
}

#[test]
fn category_uses_final_name_and_restart_does_not_replay_completion() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    let cfg = ofdown::Settings {
        categorize: true,
        reveal: true,
        notify: false,
        ..Default::default()
    };
    s.send(Command::Configure(cfg.clone()));
    wait(&rx, |snap| snap.saved);
    let root = d.path().join("说明.PDF");
    fs::write(&root, b"original").unwrap();
    s.send(Command::Add {
        single: true,
        url: srv.url.clone(),
        name: "说明.PDF".into(),
        folder: d.path().into(),
        expected: String::new(),
    });
    let done = wait(&rx, |snap| snap.finished.is_some());
    assert_eq!(
        done.finished.as_deref().map(|j| j.id.as_str()),
        Some(done.jobs[0].id.as_str())
    );
    assert_eq!(done.jobs[0].target(), d.path().join("文档/说明.PDF"));
    assert_eq!(fs::read(done.jobs[0].target()).unwrap(), *srv.body);
    assert_eq!(fs::read(root).unwrap(), b"original");
    drop(s);
    let (s, rx) = start(&d);
    let loaded = rx.recv().unwrap();
    assert!(loaded.finished.is_none());
    assert_eq!(loaded.jobs[0].target(), done.jobs[0].target());
    assert_eq!(loaded.settings, cfg);
    let zip = srv.url.replace("sample.bin", "文件.ZIP");
    let png = srv.url.replace("sample.bin", "image.png");
    s.send(Command::Batch {
        urls: format!("{zip}\n{zip}2\n{png}"),
        folder: d.path().into(),
        single: true,
    });
    let all = wait(&rx, |snap| {
        snap.jobs.len() == 4 && snap.jobs.iter().all(|j| j.phase == Phase::Done)
    });
    for path in ["压缩包/文件.ZIP", "压缩包/文件 (1).ZIP", "图片/image.png"] {
        assert_eq!(fs::read(d.path().join(path)).unwrap(), *srv.body);
    }
    assert_eq!(all.jobs[3].target(), loaded.jobs[0].target());
}

#[test]
fn unusable_category_rejects_whole_batch_before_http() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    s.send(Command::Configure(ofdown::Settings {
        categorize: true,
        ..Default::default()
    }));
    wait(&rx, |snap| snap.saved);
    fs::write(d.path().join("图片"), b"existing").unwrap();
    s.send(Command::Batch {
        urls: format!(
            "{}\n{}",
            srv.url,
            srv.url.replace("sample.bin", "image.png")
        ),
        folder: d.path().into(),
        single: true,
    });
    let snap = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(snap.error.contains("分类目录"));
    assert!(snap.jobs.is_empty());
    assert_eq!(fs::read(d.path().join("图片")).unwrap(), b"existing");
    assert!(srv.requests.lock().unwrap().is_empty());
}

#[test]
fn settings_and_shared_bucket() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let cfg = ofdown::Settings {
        global_kib: 1024,
        concurrent: 2,
        retries: 1,
        single: true,
        ..Default::default()
    };
    let (s, rx) = start(&d);
    s.send(Command::Configure(cfg.clone()));
    wait(&rx, |s| s.saved && s.settings == cfg);
    drop(s);
    let (s, rx) = start(&d);
    assert_eq!(rx.recv().unwrap().settings, cfg);
    let t = Instant::now();
    add(&s, &d, &srv, String::new());
    add(&s, &d, &srv, String::new());
    wait(&rx, |s| {
        s.jobs.len() == 2 && s.jobs.iter().all(|j| j.phase == Phase::Running)
    });
    let done = wait(&rx, |s| {
        s.jobs.len() == 2 && s.jobs.iter().all(|j| j.phase == Phase::Done)
    });
    let elapsed = t.elapsed().as_secs_f64();
    println!("2 MiB aggregate at 1024 KiB/s: {elapsed:.3}s");
    assert!((1.87..4.).contains(&elapsed));
    for j in done.jobs {
        assert_eq!(fs::read(j.target()).unwrap(), *srv.body);
    }
}

#[test]
fn task_cap_live_updates_and_restart() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("slow");
    let (s, rx) = start(&d);
    add(&s, &d, &srv, String::new());
    let j = phase(&rx, Phase::Running);
    s.send(Command::Limit(j.id.clone(), 128));
    let before = wait(&rx, |s| s.saved).jobs.remove(0);
    let t = Instant::now();
    let after = wait(&rx, |s| s.jobs[0].bytes > before.bytes + 90 * 1024)
        .jobs
        .remove(0);
    assert!(t.elapsed() >= Duration::from_millis(480));
    assert_eq!(after.limit_kib, 128);
    s.send(Command::Toggle(j.id.clone()));
    phase(&rx, Phase::Paused);
    drop(s);
    let (s, rx) = start(&d);
    assert_eq!(phase(&rx, Phase::Paused).limit_kib, 128);
    s.send(Command::Toggle(j.id.clone()));
    phase(&rx, Phase::Running);
    s.send(Command::Limit(j.id, 0));
    let done = phase(&rx, Phase::Done);
    assert_eq!(done.limit_kib, 0);
    assert_eq!(fs::read(done.target()).unwrap(), *srv.body);
}

#[test]
fn retry_wait_frees_slot_and_can_be_paused() {
    let d = tempfile::tempdir().unwrap();
    let a = server("busy");
    let b = server("normal");
    let (s, rx) = start(&d);
    s.send(Command::Configure(ofdown::Settings {
        concurrent: 1,
        ..Default::default()
    }));
    wait(&rx, |s| s.saved);
    add(&s, &d, &a, String::new());
    let mut waiting = wait(&rx, |snap| {
        snap.jobs
            .first()
            .is_some_and(|j| j.phase == Phase::RetryWait)
    });
    assert!(waiting.finished.is_none());
    let j = waiting.jobs.remove(0);
    assert_eq!(j.remaining, 3);
    add(&s, &d, &b, String::new());
    wait(&rx, |s| {
        s.jobs.len() == 2 && s.jobs[0].phase == Phase::Done && s.jobs[1].phase == Phase::RetryWait
    });
    s.send(Command::Toggle(j.id));
    wait(&rx, |s| s.jobs[1].phase == Phase::Paused);
    thread::sleep(Duration::from_millis(3250));
    assert_eq!(a.requests.lock().unwrap().len(), 1);
}

#[test]
fn honors_retry_after_and_budget() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("busy");
    let (s, rx) = start(&d);
    s.send(Command::Configure(ofdown::Settings {
        retries: 1,
        ..Default::default()
    }));
    wait(&rx, |s| s.saved);
    let t = Instant::now();
    add(&s, &d, &srv, String::new());
    let mut final_state = wait(&rx, |snap| snap.finished.is_some());
    let failed = final_state.jobs.remove(0);
    assert_eq!(failed.phase, Phase::Problem);
    assert!(t.elapsed() >= Duration::from_secs(3));
    assert_eq!(failed.attempts, 1);
    assert_eq!(srv.requests.lock().unwrap().len(), 2);
}

#[test]
fn no_retries_when_disabled() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("short");
    let (s, rx) = start(&d);
    s.send(Command::Configure(ofdown::Settings {
        retries: 0,
        ..Default::default()
    }));
    wait(&rx, |s| s.saved);
    add(&s, &d, &srv, String::new());
    let bad = phase(&rx, Phase::Problem);
    assert_eq!(bad.attempts, 0);
    assert!(!bad.target().exists());
    s.send(Command::Toggle(bad.id));
    let done = phase(&rx, Phase::Done);
    assert_eq!(fs::read(done.target()).unwrap(), *srv.body);
}

#[test]
fn browser_html_login_page_rejected_and_referer_minimized_and_cleaned() {
    use std::io::{BufRead, BufReader};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_referers = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_clone = seen_referers.clone();
    thread::spawn(move || {
        for _ in 0..4 {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let mut req = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                req.push_str(&line);
            }
            for line in req.lines() {
                if line.to_ascii_lowercase().starts_with("referer:") {
                    seen_clone.lock().unwrap().push(line.to_owned());
                }
            }
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            if path == "/login.zip" {
                let html = b"<html>login</html>";
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    html.len()
                );
                let _ = s.write_all(html);
            } else if path == "/real.html" {
                let html = b"<html>ok</html>";
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    html.len()
                );
                let _ = s.write_all(html);
            } else {
                let body = b"PK\x03\x04zipdata";
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(body);
            }
        }
    });

    let d = tempfile::tempdir().unwrap();
    let (s, rx) = start(&d);

    // 1. 问题 06：登录页 HTML 伪装成 login.zip 必须被拒绝且不发布成品
    s.send(Command::AddBrowser {
        single: true,
        url: format!("http://{addr}/login.zip"),
        name: "login.zip".into(),
        folder: d.path().to_owned(),
        expected: String::new(),
        referrer: "https://portal.example.org/secret/path?token=REF_SECRET_999".to_string(),
        full_referrer: false,
        expected_mime: "application/zip".into(),
        expected_size: Some(2048),
    });
    let bad = phase(&rx, Phase::Problem);
    assert!(bad.message.contains("text/html"), "{}", bad.message);
    assert!(!bad.target().exists());

    // 检查 SQLite：未完成任务中绝不得明文保存 referrer
    let conn = rusqlite::Connection::open(d.path().join("db/tasks.sqlite3")).unwrap();
    let raw_before: String = conn
        .query_row("SELECT data FROM tasks WHERE id=?1", [&bad.id], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(!raw_before.contains("REF_SECRET_999"));
    assert!(!raw_before.contains(r#""referrer":"#));

    // 2. 问题 07：真实下载仅发送 Origin（去路径与查询参数），完成后彻底清理 referrer_sealed
    s.send(Command::AddBrowser {
        single: true,
        url: format!("http://{addr}/ok.zip"),
        name: "ok.zip".into(),
        folder: d.path().to_owned(),
        expected: String::new(),
        referrer: format!("http://{addr}/private/page?token=TOK_HIDE_ME"),
        full_referrer: false,
        expected_mime: "application/zip".into(),
        expected_size: Some(11),
    });
    let done = wait(&rx, |snap| {
        snap.jobs
            .iter()
            .any(|j| j.name == "ok.zip" && j.phase == Phase::Done)
    });
    let ok_job = done.jobs.iter().find(|j| j.name == "ok.zip").unwrap();
    let raw_after: String = conn
        .query_row("SELECT data FROM tasks WHERE id=?1", [&ok_job.id], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(!raw_after.contains("TOK_HIDE_ME"));
    assert!(!raw_after.contains("referrer_sealed"));
    let refs = seen_referers.lock().unwrap();
    let ok_ref = refs
        .iter()
        .find(|r| r.contains(&addr.to_string()))
        .expect("应发送 Origin Referer");
    assert!(!ok_ref.contains("/private/page"));
    assert!(!ok_ref.contains("TOK_HIDE_ME"));

    // 3. 真实 HTML 文件下载正常完成
    s.send(Command::AddBrowser {
        single: true,
        url: format!("http://{addr}/real.html"),
        name: "real.html".into(),
        folder: d.path().to_owned(),
        expected: String::new(),
        referrer: String::new(),
        full_referrer: false,
        expected_mime: "text/html".into(),
        expected_size: None,
    });
    let _ = wait(&rx, |snap| {
        snap.jobs
            .iter()
            .any(|j| j.name == "real.html" && j.phase == Phase::Done)
    });
}
