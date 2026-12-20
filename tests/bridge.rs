//! Exercise real native-messaging frames against the compiled host and a
//! temporary OFDown instance. Nothing is registered in the browser or registry.
use ofdown::{Service, bridge};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

fn host(root: &Path, origin: &str, data: &[u8], expected: &str) {
    call_host(root, origin, "--parent-window=0", data, expected)
}
fn call_host(root: &Path, origin: &str, caller: &str, data: &[u8], expected: &str) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ofdown-host"))
        .arg(origin)
        .arg(caller)
        .env("OFDOWN_HOME", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(data);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let body = format!(r#"{{"status":"{expected}"}}"#);
    assert_eq!(&output.stdout[..4], &(body.len() as u32).to_le_bytes());
    assert_eq!(&output.stdout[4..], body.as_bytes());
}
fn frame(input: &str) -> Vec<u8> {
    let mut bytes = (input.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(input.as_bytes());
    bytes
}

#[test]
fn host_only_accepts_one_bounded_url_from_our_extension() {
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    let valid = frame(r#"{"url":"https://example.org/a?secret=private-value"}"#);
    host(p, bridge::ORIGIN, &valid, "offline");
    host(p, bridge::ORIGIN, &frame(r#"{"probe":true}"#), "offline");
    host(p, "chrome-extension://wrong/", &valid, "invalid");
    for bad in [
        frame(r#"{"url":"file:///C:/secret"}"#),
        frame(r#"{"url":"https://user:secret@host"}"#),
        frame(r#"{"url":"https://example.org","headers":{"Cookie":"test"}}"#),
        frame(r#"{"url":"https://example.org","url":"https://other"}"#),
        frame(r#"{"url":"https://example.org","probe":true}"#),
        frame(r#"{"probe":false}"#),
        frame("not JSON"),
        u32::MAX.to_le_bytes().to_vec(),
        vec![12, 0, 0, 0, 0],
        vec![],
    ] {
        host(p, bridge::ORIGIN, &bad, "invalid");
    }
    assert_eq!(std::fs::read_dir(p).unwrap().count(), 0);
}

#[test]
fn desktop_acknowledges_only_after_the_dialog_accepts() {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("db");
    let p = db.as_path();
    let (tx, rx) = mpsc::channel();
    let app = Service::start(p.to_owned(), |_| {}).unwrap();
    app.listen(move |url, reply| {
        let accepted = !url.ends_with("/busy");
        tx.send(url).unwrap();
        let _ = reply.send(accepted);
    })
    .unwrap();
    assert!(app.listen(|_, _| {}).is_err());
    host(p, bridge::ORIGIN, &frame(r#"{"probe":true}"#), "ready");
    assert!(rx.try_recv().is_err());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let local = p.join("本地 测试.torrent");
    assert!(rt.block_on(bridge::open_bt(p, local.to_str().unwrap())));
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        local.to_str().unwrap()
    );
    assert!(!rt.block_on(bridge::open_bt(p, "https://example.org/file.zip")));
    assert!(rx.try_recv().is_err());
    for filename in ["org.ofdown.bridge.firefox.json", "org.ofdown.bridge.json"] {
        let manifest = p.join(filename);
        let url = "https://example.org/from-firefox.zip";
        let data = frame(&format!(r#"{{"url":"{url}"}}"#));
        call_host(
            p,
            manifest.to_str().unwrap(),
            "wrong@example.org",
            &data,
            "invalid",
        );
        call_host(
            p,
            manifest.to_str().unwrap(),
            bridge::FIREFOX_ORIGIN,
            &data,
            "accepted",
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), url);
    }
    for (url, expected) in [
        (
            "https://example.org/a.zip?sig=X+y%2Fc&k=1#remove",
            "accepted",
        ),
        ("https://example.org/busy", "busy"),
        ("http://localhost:9000/again", "accepted"),
    ] {
        host(
            p,
            bridge::ORIGIN,
            &frame(&format!(r#"{{"url":"{url}"}}"#)),
            expected,
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            url.trim_end_matches("#remove")
        );
    }
    drop(app);
    host(
        p,
        bridge::ORIGIN,
        &frame(r#"{"url":"https://example.org/"}"#),
        "offline",
    );
    let db = rusqlite::Connection::open(p.join("tasks.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn structured_browser_download_validates_metadata_and_rejects_headers() {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("db");
    let p = db.as_path();
    let (tx, rx) = mpsc::channel();
    let app = Service::start(p.to_owned(), |_| {}).unwrap();
    app.listen_browser(move |incoming, reply| {
        let accepted = match &incoming {
            bridge::Incoming::Download(item) => !item.url.ends_with("/busy"),
            _ => true,
        };
        tx.send(incoming).unwrap();
        let _ = reply.send(accepted);
    })
    .unwrap();
    for bad in [
        frame(r#"{"url":"https://example.org/a.zip","filename":"../evil.exe"}"#),
        frame(r#"{"url":"https://example.org/a.zip","filename":"dir/a.zip"}"#),
        frame(r#"{"url":"https://example.org/a.zip","referrer":"file:///C:/secret"}"#),
        frame(r#"{"url":"https://example.org/a.zip","referrer":"https://u:p@example.org/"}"#),
        frame(r#"{"url":"https://example.org/a.zip","cookie":"sid=123"}"#),
        frame(r#"{"url":"https://example.org/a.zip","headers":{"Cookie":"sid=123"}}"#),
    ] {
        host(p, bridge::ORIGIN, &bad, "invalid");
    }
    assert!(rx.try_recv().is_err());
    let payload = r#"{"url":"https://cdn.example.org/dl?id=1#frag","filename":"archive.zip","referrer":"https://example.org/list#top","mime":"application/zip","fileSize":2048,"autoStart":true}"#;
    host(p, bridge::ORIGIN, &frame(payload), "accepted");
    match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        bridge::Incoming::Download(item) => {
            assert_eq!(item.url, "https://cdn.example.org/dl?id=1");
            assert_eq!(item.filename.as_deref(), Some("archive.zip"));
            assert_eq!(item.referrer.as_deref(), Some("https://example.org/list"));
            assert_eq!(item.mime.as_deref(), Some("application/zip"));
            assert_eq!(item.file_size, Some(2048));
            assert!(item.auto_start);
        }
        other => panic!("unexpected incoming: {other:?}"),
    }
    let busy = r#"{"url":"https://cdn.example.org/busy","filename":"busy.zip"}"#;
    host(p, bridge::ORIGIN, &frame(busy), "busy");
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        bridge::Incoming::Download(_)
    ));
}
