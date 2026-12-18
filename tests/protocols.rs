//! Deterministic loopback fixtures, no credentials and no third-party servers.
use ofdown::{Command, Job, Phase, Service, Snapshot};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

struct Fixture {
    base: String,
    commands: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}
impl Fixture {
    fn new(ftp: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!(
            "{}://{}",
            if ftp { "ftp" } else { "http" },
            listener.local_addr().unwrap()
        );
        listener.set_nonblocking(true).unwrap();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let Ok((client, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                client.set_nonblocking(false).unwrap();
                let log = log.clone();
                thread::spawn(move || {
                    let _ = client.set_read_timeout(Some(Duration::from_secs(5)));
                    if ftp {
                        let _ = ftp_server(client, &log);
                    } else {
                        let _ = hls_server(client, &log);
                    }
                });
            }
        });
        Self {
            base,
            commands,
            stop,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn reply(stream: &mut TcpStream, status: &str, extra: &str, data: &[u8]) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
        data.len()
    )?;
    stream.write_all(data)
}
const HEAD: &str = "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:3\n";
fn hls_server(mut s: TcpStream, log: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(s.try_clone()?);
    let mut request = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        request.push_str(&line);
    }
    let path = request.split_whitespace().nth(1).unwrap_or("");
    log.lock().unwrap().push(request.clone());
    let list=match path {
        "/master.m3u8"=>"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2000\nvideo/index.m3u8\n".to_owned(),
        "/video/index.m3u8"=>format!("{HEAD}#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\n#EXT-X-BYTERANGE:3@1\nclip.mp4\n#EXTINF:2,\n#EXT-X-BYTERANGE:3\nclip.mp4\n#EXT-X-ENDLIST\n"),
        "/video/init.mp4"=>return reply(&mut s,"200 OK","","init".as_bytes()),
        "/video/clip.mp4"=>{
            let from=if request.to_lowercase().contains("range: bytes=1-3"){1}else{4};
            return reply(&mut s,"206 Partial Content",&format!("Content-Range: bytes {from}-{}/8\r\n",from+2),&b"XabcdefY"[from..from+3]);
        }
        "/slow.m3u8"=>format!("{HEAD}#EXTINF:2,\nfirst.ts\n#EXTINF:2,\nsecond.ts\n#EXT-X-ENDLIST\n"),
        "/first.ts"=>return reply(&mut s,"200 OK","",b"first"),
        "/second.ts"=>{
            write!(s,"HTTP/1.1 200 OK\r\nContent-Length: 524288\r\nConnection: close\r\n\r\n")?;
            for _ in 0..64 {s.write_all(&[17;8192])?;thread::sleep(Duration::from_millis(8));}
            return Ok(());
        }
        "/bad.m3u8"=>format!("{HEAD}#EXTINF:3,\n#EXT-X-BYTERANGE:3@0\nfirst.ts\n#EXT-X-ENDLIST\n"),
        "/encrypted.m3u8"=>format!("{HEAD}#EXT-X-KEY:METHOD=AES-128,URI=\"secret.key\"\n#EXTINF:1,\nfirst.ts\n#EXT-X-ENDLIST\n"),
        "/live.m3u8"=>format!("{HEAD}#EXTINF:2,\nfirst.ts\n"),
        _=>return reply(&mut s,"404 Not Found","",b"unknown"),
    };
    reply(&mut s, "200 OK", "", list.as_bytes())
}

fn ftp_bytes() -> Vec<u8> {
    (0..512 * 1024 + 7).map(|v| (v % 251) as u8).collect()
}

fn ftp_server(mut s: TcpStream, log: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let reader = BufReader::new(s.try_clone()?);
    s.write_all(b"220 local test server\r\n")?;
    let mut data = None;
    let mut from = 0;
    let body = ftp_bytes();
    for line in reader.lines() {
        let cmd = line?;
        log.lock().unwrap().push(cmd.clone());
        match cmd.split_whitespace().next().unwrap_or("") {
            "USER" => s.write_all(b"331 enter password\r\n")?,
            "PASS" => s.write_all(b"230 accepted\r\n")?,
            "TYPE" => s.write_all(b"200 type set\r\n")?,
            "SIZE" => write!(s, "213 {}\r\n", body.len())?,
            "PASV" => {
                let listener = TcpListener::bind("127.0.0.1:0")?;
                let port = listener.local_addr()?.port();
                write!(
                    s,
                    "227 Entering Passive Mode (127,0,0,1,{},{})\r\n",
                    port >> 8,
                    port & 255
                )?;
                data = Some(listener);
            }
            "REST" => {
                from = cmd[5..].parse().unwrap();
                s.write_all(b"350 restart accepted\r\n")?;
            }
            "RETR" => {
                s.write_all(b"150 opening data connection\r\n")?;
                let (mut transfer, _) = data.take().unwrap().accept()?;
                for chunk in body[from..].chunks(8192) {
                    transfer.write_all(chunk)?;
                    thread::sleep(Duration::from_millis(8));
                }
                drop(transfer);
                if cmd.contains("reject.bin") {
                    s.write_all(b"426 transfer aborted\r\n")?;
                } else {
                    s.write_all(b"226 transfer complete\r\n")?;
                }
            }
            "QUIT" => {
                s.write_all(b"221 bye\r\n")?;
                return Ok(());
            }
            _ => s.write_all(b"502 unsupported\r\n")?,
        }
    }
    Ok(())
}

fn start(root: &Path) -> (Service, mpsc::Receiver<Snapshot>) {
    let (tx, rx) = mpsc::channel();
    let s = Service::start(root.join("db"), move |snap| {
        let _ = tx.send(snap);
    })
    .unwrap();
    (s, rx)
}
fn add(s: &Service, folder: &Path, url: String, expected: String) {
    s.send(Command::Add {
        url,
        name: String::new(),
        single: false,
        folder: folder.to_path_buf(),
        expected,
    });
}
fn wait(rx: &mpsc::Receiver<Snapshot>, ok: impl Fn(&Job) -> bool) -> Job {
    let end = Instant::now() + Duration::from_secs(12);
    loop {
        let snapshot = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(snapshot.error.is_empty(), "{}", snapshot.error);
        let Some(job) = snapshot.jobs.into_iter().next() else {
            continue;
        };
        if ok(&job) {
            return job;
        }
        assert_ne!(job.phase, Phase::Problem, "{}", job.message);
    }
}

#[test]
fn hls_resolves_relative_master_init_and_implicit_byte_ranges() {
    let d = tempfile::tempdir().unwrap();
    let http = Fixture::new(false);
    let (s, rx) = start(d.path());
    add(
        &s,
        d.path(),
        format!("{}/master.m3u8", http.base),
        format!("{:x}", Sha256::digest(b"initabcdef")),
    );
    let job = wait(&rx, |j| j.phase == Phase::Done);
    assert_eq!(job.name, "master.mp4");
    assert_eq!(fs::read(job.target()).unwrap(), b"initabcdef");
    assert_eq!(job.units_done, 3);
    let log = http.commands.lock().unwrap();
    assert_eq!(log.len(), 5);
    assert!(log[4].to_lowercase().contains("range: bytes=4-6"));
}
#[test]
fn hls_interruption_restarts_only_unfinished_units() {
    let d = tempfile::tempdir().unwrap();
    let http = Fixture::new(false);
    let (s, rx) = start(d.path());
    add(
        &s,
        d.path(),
        format!("{}/slow.m3u8", http.base),
        String::new(),
    );
    let running = wait(&rx, |j| {
        j.phase == Phase::Running && j.units_done == 1 && j.bytes > 5
    });
    s.send(Command::Toggle(running.id));
    let paused = wait(&rx, |j| j.phase == Phase::Paused);
    assert_eq!(fs::read(paused.part()).unwrap(), b"first");
    drop(s);
    let (s, rx) = start(d.path());
    s.send(Command::Toggle(paused.id));
    let done = wait(&rx, |j| j.phase == Phase::Done);
    assert_eq!(
        fs::read(done.target()).unwrap(),
        [b"first".as_slice(), &vec![17u8; 524288]].concat()
    );
    assert_eq!(
        http.commands
            .lock()
            .unwrap()
            .iter()
            .filter(|cmd| cmd.contains("/first.ts"))
            .count(),
        1
    );
}
#[test]
fn hls_rejects_live_encrypted_and_incorrect_ranges() {
    let http = Fixture::new(false);
    for (name, reason) in [
        ("live", "直播"),
        ("encrypted", "未加密"),
        ("bad", "分片响应"),
    ] {
        let d = tempfile::tempdir().unwrap();
        let (s, rx) = start(d.path());
        add(
            &s,
            d.path(),
            format!("{}/{name}.m3u8", http.base),
            String::new(),
        );
        let job = wait(&rx, |j| j.phase == Phase::Problem);
        assert!(job.message.contains(reason), "{}", job.message);
        assert!(!job.target().exists());
        assert_eq!(job.bytes, 0);
    }
    assert!(
        http.commands
            .lock()
            .unwrap()
            .iter()
            .all(|s| !s.contains("secret.key"))
    );
}
#[test]
fn ftp_resume_uses_rest_only_with_full_trusted_digest() {
    for trusted in [true, false] {
        let d = tempfile::tempdir().unwrap();
        let ftp = Fixture::new(true);
        let (s, rx) = start(d.path());
        let url = format!("{}/sample%20file.bin", ftp.base);
        let expected = if trusted {
            format!("{:x}", Sha256::digest(ftp_bytes()))
        } else {
            String::new()
        };
        add(&s, d.path(), url, expected);
        let running = wait(&rx, |j| j.phase == Phase::Running && j.bytes > 0);
        s.send(Command::Toggle(running.id));
        let held = wait(&rx, |j| j.phase == Phase::Paused);
        s.send(Command::Toggle(held.id));
        let done = wait(&rx, |j| j.phase == Phase::Done);
        assert_eq!(fs::read(done.target()).unwrap(), ftp_bytes());
        let log = ftp.commands.lock().unwrap();
        assert!(log.contains(&"RETR /sample file.bin".to_owned()));
        assert_eq!(log.contains(&format!("REST {}", held.bytes)), trusted);
    }
}
#[test]
fn ftp_requires_final_success_from_control_channel() {
    let d = tempfile::tempdir().unwrap();
    let ftp = Fixture::new(true);
    let (s, rx) = start(d.path());
    add(
        &s,
        d.path(),
        format!("{}/reject.bin", ftp.base),
        String::new(),
    );
    let failed = wait(&rx, |j| j.phase == Phase::Problem);
    assert!(!failed.target().exists());
    assert!(
        failed.message.contains("未确认传输"),
        "{} · {:?}",
        failed.message,
        ftp.commands.lock().unwrap()
    );
}
