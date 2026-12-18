use ofdown::{Phase, Service, Snapshot, control::Status};
use std::{
    path::Path,
    process::{Command, Output},
    sync::mpsc,
    time::{Duration, Instant},
};

fn cli(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ofdown-cli"))
        .env("OFDOWN_HOME", home)
        .arg("--json")
        .args(args)
        .output()
        .unwrap()
}
fn status(home: &Path, args: &[&str]) -> Status {
    let out = cli(home, args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("http://"));
    serde_json::from_str(&text).unwrap()
}
fn wait(rx: &mpsc::Receiver<Snapshot>, ok: impl Fn(&ofdown::Job) -> bool) -> ofdown::Job {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let snap = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(snap.error.is_empty(), "{}", snap.error);
        if let Some(j) = snap.jobs.into_iter().find(|j| ok(j)) {
            return j;
        }
    }
}

#[test]
fn separate_cli_process_controls_running_queue() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("db");
    let (tx, rx) = mpsc::channel();
    let service = Service::start(home.clone(), move |x| {
        let _ = tx.send(x);
    })
    .unwrap();
    service
        .listen(|_, reply| {
            let _ = reply.send(false);
        })
        .unwrap();
    let target = dir.path().to_str().unwrap();
    let first = status(
        &home,
        &[
            "download",
            ofdown::sample::URL,
            "--dir",
            target,
            "--detach",
            "--sha256",
            ofdown::sample::HASH,
        ],
    );
    wait(&rx, |j| j.phase == Phase::Running && j.bytes > 0);
    let paused = status(&home, &["pause", &first.id]);
    assert!(matches!(paused.phase, Phase::Pausing | Phase::Paused));
    wait(&rx, |j| j.phase == Phase::Paused);
    assert_eq!(status(&home, &["status", &first.id]).phase, Phase::Paused);
    let output = cli(&home, &["list"]);
    let items: Vec<Status> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].bytes > 0);
    status(&home, &["resume", &first.id, "--detach"]);
    let done = wait(&rx, |j| j.phase == Phase::Done);
    assert_eq!(done.digest, ofdown::sample::HASH);
    drop(service);
    let latest = status(&home, &["status", &first.id]);
    assert_eq!(latest.phase, Phase::Done);
    assert_eq!(latest.sha256.as_deref(), Some(ofdown::sample::HASH));
    assert!(
        !cli(&home, &["resume", &first.id, "--detach"])
            .status
            .success()
    );
}

#[test]
fn remote_transport_is_data_only_and_uses_the_same_queue() {
    use std::io::Write;
    use std::process::Stdio;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("db");
    let rpc = |action: serde_json::Value| {
        let data = serde_json::json!({"version":1,"json":true,"action":action});
        let mut child = Command::new(env!("CARGO_BIN_EXE_ofdown-cli"))
            .arg("rpc")
            .env("OFDOWN_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{data}").unwrap();
        child.wait_with_output().unwrap()
    };
    let future = (chrono::Local::now() + chrono::Duration::hours(2))
        .format("%Y-%m-%d %H:%M")
        .to_string();
    let input = serde_json::json!({"download":{"source":"https://example.org/test.bin?token=private-test-string&other=yes",
        "dir":temp.path(),"name":"test.bin","sha256":"","single":false,"detach":false,"at":future}});
    let service = Service::start(home.clone(), |_| {}).unwrap();
    service
        .listen(|_, reply| {
            let _ = reply.send(false);
        })
        .unwrap();
    let mut detached = input;
    detached["download"]["detach"] = true.into();
    let created = rpc(detached);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let item: Status = serde_json::from_slice(&created.stdout).unwrap();
    assert_eq!(item.phase, Phase::Scheduled);
    assert!(!String::from_utf8_lossy(&created.stdout).contains("private-test-string"));
    let list = rpc(serde_json::json!({"list":{"offset":0,"count":1}}));
    assert_eq!(
        serde_json::from_slice::<Vec<Status>>(&list.stdout).unwrap()[0].id,
        item.id
    );
    let paused = rpc(serde_json::json!({"pause":{"id":item.id}}));
    assert_eq!(
        serde_json::from_slice::<Status>(&paused.stdout)
            .unwrap()
            .phase,
        Phase::Paused
    );
    for disallowed in ["serve", "rpc", "unknown"] {
        assert!(!rpc(serde_json::json!(disallowed)).status.success());
    }
    let invalid = cli(&home, &["--remote=bad host", "list"]);
    assert!(!invalid.status.success() && String::from_utf8_lossy(&invalid.stderr).contains("SSH"));
    assert!(!cli(&home, &["--remote=-x", "list"]).status.success());
}

#[test]
fn offline_cli_bad_input_returns_error_without_exposing_data() {
    let d = tempfile::tempdir().unwrap();
    let output = cli(
        &d.path().join("store"),
        &[
            "download",
            "http://u:secret@example.invalid/",
            "--dir",
            d.path().to_str().unwrap(),
        ],
    );
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("secret"));
    assert!(
        serde_json::from_slice::<serde_json::Value>(&output.stderr).unwrap()["error"].is_string()
    );
}
