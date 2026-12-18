use ofdown::{Command, Job, Phase, Service, Snapshot, sample};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const LEN: usize = 8 * 1024 * 1024 + 139;

#[derive(Default)]
struct Stats {
    spans: Mutex<Vec<(usize, usize)>>,
    open: Mutex<Vec<usize>>,
    active: AtomicUsize,
    peak: AtomicUsize,
    completed: Mutex<Vec<usize>>,
}
struct Active(Arc<Stats>);
impl Drop for Active {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}
struct Server {
    url: String,
    data: Arc<Vec<u8>>,
    stats: Arc<Stats>,
}
impl Drop for Server {
    fn drop(&mut self) {
        let address = self
            .url
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap();
        // A final short connection wakes the listener after the test.
        let _ = std::net::TcpStream::connect(address);
    }
}
fn server(mode: &'static str) -> Server {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/large.bin", socket.local_addr().unwrap());
    let data = Arc::new(
        (0..LEN)
            .map(|n| ((n * 53 + n / 251) % 253) as u8)
            .collect::<Vec<_>>(),
    );
    let stats = Arc::new(Stats::default());
    let s = Server {
        url,
        data: data.clone(),
        stats: stats.clone(),
    };
    let alive = Arc::downgrade(&stats);
    drop(stats);
    thread::spawn(move || {
        for socket in socket.incoming() {
            let Some(stats) = alive.upgrade() else { break };
            let mut socket = socket.unwrap();
            let data = data.clone();
            thread::spawn(move || -> std::io::Result<()> {
                let mut header = vec![];
                while !header.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    socket.read_exact(&mut byte)?;
                    header.push(byte[0]);
                }
                let request = String::from_utf8(header).unwrap().to_lowercase();
                let range = request
                    .lines()
                    .find_map(|l| l.strip_prefix("range: bytes="));
                let (from, to) = range.unwrap_or("0-").split_once('-').unwrap();
                let mut a: usize = from.parse().unwrap();
                let mut b = if to.is_empty() {
                    LEN
                } else {
                    to.parse::<usize>().unwrap() + 1
                };
                let ranged = !to.is_empty();
                let nth = if ranged {
                    assert!(request.contains("if-range: \"original\""));
                    let mut spans = stats.spans.lock().unwrap();
                    spans.push((a, b));
                    spans.len()
                } else {
                    stats.open.lock().unwrap().push(a);
                    0
                };
                let mut partial = range.is_some();
                if mode == "ignored" && ranged {
                    a = 0;
                    b = LEN;
                    partial = false
                }
                if mode == "throttle" && nth == 2 {
                    write!(
                        socket,
                        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )?;
                    return Ok(());
                }
                let incorrect = nth == 2 && mode == "changed";
                let tag = if incorrect { "wrong" } else { "original" };
                if partial {
                    let low = if mode == "offset" && nth == 2 {
                        a + 1
                    } else {
                        a
                    };
                    write!(
                        socket,
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {low}-{}/{LEN}\r\n",
                        b - 1
                    )?;
                } else {
                    write!(socket, "HTTP/1.1 200 OK\r\n")?;
                }
                write!(
                    socket,
                    "Content-Length: {}\r\nETag: \"{tag}\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    b - a
                )?;
                let _active = if ranged {
                    let n = stats.active.fetch_add(1, Ordering::SeqCst) + 1;
                    stats.peak.fetch_max(n, Ordering::SeqCst);
                    Some(Active(stats.clone()))
                } else {
                    None
                };
                if mode == "reorder" && nth == 1 {
                    thread::sleep(Duration::from_millis(370));
                }
                if nth == 2 && mode == "truncated" {
                    b = a + 376
                }
                // Allow the client to receive the response header before the
                // initial speed sample. Buffered loopback data in a busy VM
                // can otherwise make the broken ranges look too fast to try.
                let delay = if !ranged && a == 0 && matches!(mode, "changed" | "offset") {
                    thread::sleep(Duration::from_millis(650));
                    Duration::from_millis(35)
                } else {
                    Duration::from_millis(18)
                };
                for chunk in data[a..b].chunks(65536) {
                    thread::sleep(delay);
                    socket.write_all(chunk)?;
                }
                if ranged {
                    stats.completed.lock().unwrap().push(a)
                }
                Ok(())
            });
        }
    });
    s
}
fn start(d: &TempDir) -> (Service, Receiver<Snapshot>) {
    let (tx, rx) = mpsc::channel();
    let s = Service::start(d.path().join("db"), move |snap| {
        let _ = tx.send(snap);
    })
    .unwrap();
    (s, rx)
}
fn add(s: &Service, d: &TempDir, url: &str, single: bool) {
    s.send(Command::Add {
        url: url.into(),
        expected: if url == sample::URL {
            sample::HASH.into()
        } else {
            String::new()
        },
        name: "".into(),
        folder: d.path().to_owned(),
        single,
    })
}
fn wait(rx: &Receiver<Snapshot>, test: impl Fn(&Job) -> bool) -> Job {
    let deadline = Instant::now() + Duration::from_secs(22);
    loop {
        let snap = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(snap.error.is_empty(), "{}", snap.error);
        if let Some(j) = snap.jobs.into_iter().next() {
            if test(&j) {
                return j;
            }
            assert!(
                !matches!(j.phase, Phase::Problem | Phase::Done),
                "{} {}",
                j.phase.label(),
                j.message
            )
        }
    }
}
fn finish(rx: &Receiver<Snapshot>, s: &Server) -> Job {
    let job = wait(rx, |j| j.phase == Phase::Done);
    assert_eq!(job.bytes, LEN as u64);
    assert_eq!(job.digest, format!("{:x}", Sha256::digest(&*s.data)));
    assert!(fs::read(job.target()).unwrap() == *s.data);
    job
}
#[test]
fn delayed_first_range_and_odd_tail() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("reorder");
    let (s, rx) = start(&d);
    add(&s, &d, &srv.url, false);
    let j = finish(&rx, &srv);
    assert!((2..=4).contains(&j.peak));
    let stats = &srv.stats;
    assert!((2..=4).contains(&stats.peak.load(Ordering::SeqCst)));
    let mut spans = stats.spans.lock().unwrap().clone();
    spans.sort_unstable();
    assert!(spans.len() >= 5);
    assert_ne!(stats.completed.lock().unwrap()[0], spans[0].0);
    for adjacent in spans.windows(2) {
        assert_eq!(adjacent[0].1, adjacent[1].0)
    }
    assert_eq!(spans.last().unwrap().1, LEN);
}
#[test]
fn probe_ignored_uses_original_response() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("ignored");
    let (s, rx) = start(&d);
    add(&s, &d, &srv.url, false);
    let job = finish(&rx, &srv);
    assert_eq!(job.peak, 1);
    assert!(job.strategy.contains("忽略分段"));
    assert_eq!(srv.stats.spans.lock().unwrap().len(), 1);
    assert_eq!(srv.stats.open.lock().unwrap().len(), 1);
}
#[test]
fn bounded_range_failure_cannot_corrupt_prefix() {
    for mode in ["changed", "offset"] {
        let d = tempfile::tempdir().unwrap();
        let srv = server(mode);
        let (s, rx) = start(&d);
        add(&s, &d, &srv.url, false);
        let bad = wait(&rx, |j| j.phase == Phase::Problem);
        assert!(bad.message.contains("不一致"));
        assert!(!bad.target().exists());
        assert!(fs::read(bad.part()).unwrap() == srv.data[..bad.bytes as usize]);
    }
}
#[test]
fn transient_failure_falls_back_to_conditional_stream() {
    for mode in ["throttle", "truncated"] {
        let d = tempfile::tempdir().unwrap();
        let srv = server(mode);
        let (s, rx) = start(&d);
        add(&s, &d, &srv.url, false);
        let job = finish(&rx, &srv);
        assert!(job.strategy.contains("回退单流"));
        let requests = srv.stats.open.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[1] > 0);
    }
}
#[test]
fn segmented_restart_starts_at_exact_durable_offset() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    add(&s, &d, &srv.url, false);
    let running = wait(&rx, |j| j.lanes >= 2 && j.bytes > 1024 * 1024);
    s.send(Command::Toggle(running.id));
    let paused = wait(&rx, |j| j.phase == Phase::Paused);
    drop(s);
    assert!(fs::read(paused.part()).unwrap() == srv.data[..paused.bytes as usize]);
    let (s, rx) = start(&d);
    let restored = wait(&rx, |j| j.phase == Phase::Paused);
    assert_eq!(restored.bytes, paused.bytes);
    s.send(Command::Toggle(restored.id));
    finish(&rx, &srv);
    assert_eq!(srv.stats.open.lock().unwrap()[1] as u64, paused.bytes)
}

#[test]
fn single_override_never_probes() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    add(&s, &d, &srv.url, true);
    let done = finish(&rx, &srv);
    assert_eq!(done.peak, 1);
    assert!(srv.stats.spans.lock().unwrap().is_empty());
}

#[test]
fn task_range_ceiling_applies_before_and_after_reopen() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    s.send(Command::AddHttp {
        range_limit: 2,
        url: srv.url.clone(),
        expected: format!("{:x}", Sha256::digest(&*srv.data)),
        name: String::new(),
        folder: d.path().to_owned(),
    });
    let running = wait(&rx, |j| j.lanes == 2);
    assert_eq!(running.range_limit, 2);
    s.send(Command::Toggle(running.id));
    let paused = wait(&rx, |j| j.phase == Phase::Paused);
    drop(s);
    let (s, rx) = start(&d);
    let stored = wait(&rx, |j| j.phase == Phase::Paused);
    assert_eq!(stored.id, paused.id);
    assert_eq!(stored.range_limit, 2);
    s.send(Command::Toggle(stored.id));
    assert_eq!(finish(&rx, &srv).peak, 2);
}

#[test]
fn paused_mode_change_survives_restart() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    add(&s, &d, &srv.url, false);
    let running = wait(&rx, |j| j.lanes >= 2 && j.bytes > 1024 * 1024);
    s.send(Command::Toggle(running.id));
    let paused = wait(&rx, |j| j.phase == Phase::Paused);
    s.send(Command::SetSingle(paused.id, true));
    wait(&rx, |j| j.single);
    drop(s);
    let before = srv.stats.spans.lock().unwrap().len();
    let (s, rx) = start(&d);
    let j = wait(&rx, |j| j.phase == Phase::Paused);
    assert!(j.single);
    s.send(Command::Toggle(j.id));
    finish(&rx, &srv);
    assert_eq!(srv.stats.spans.lock().unwrap().len(), before);
}

#[test]
fn competing_downloads_share_extra_slots() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    for _ in 0..3 {
        add(&s, &d, &srv.url, false);
    }
    let mut saw_queue = false;
    let deadline = Instant::now() + Duration::from_secs(18);
    loop {
        let snap = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(snap.error.is_empty());
        assert!(snap.jobs.iter().all(|j| j.phase != Phase::Problem));
        saw_queue |= snap.jobs.len() == 3 && snap.jobs.iter().any(|j| j.phase == Phase::Queued);
        if snap.jobs.len() == 3 && snap.jobs.iter().all(|j| j.phase == Phase::Done) {
            for job in snap.jobs {
                assert!(fs::read(job.target()).unwrap() == *srv.data);
            }
            break;
        }
    }
    assert!(saw_queue);
    // 2 same-host jobs plus at most 3 outstanding extra requests.
    assert!((2..=5).contains(&srv.stats.peak.load(Ordering::SeqCst)));
}

#[test]
#[ignore = "Timed comparison with the built-in rate-limited sample"]
fn compare_sample() {
    for single in [true, false] {
        let d = tempfile::tempdir().unwrap();
        let (s, rx) = start(&d);
        let t = Instant::now();
        add(&s, &d, sample::URL, single);
        let job = wait(&rx, |j| j.phase == Phase::Done);
        let secs = t.elapsed().as_secs_f64();
        println!(
            "single={single} seconds={secs:.3} MiB/s={:.2} peak={} digest={}",
            16. / secs,
            job.peak,
            job.digest
        );
        assert_eq!(job.digest, sample::HASH);
        if single {
            assert_eq!(job.peak, 1)
        } else {
            assert!(job.peak >= 2)
        }
    }
}

#[test]
fn limit_while_segmented_then_release() {
    let d = tempfile::tempdir().unwrap();
    let srv = server("normal");
    let (s, rx) = start(&d);
    add(&s, &d, &srv.url, false);
    let running = wait(&rx, |j| j.lanes >= 2);
    s.send(Command::Limit(running.id.clone(), 256));
    let limited = wait(&rx, |j| j.limit_kib == 256 && j.lanes == 1);
    let t = Instant::now();
    wait(&rx, |j| j.bytes > limited.bytes + 160 * 1024);
    assert!(t.elapsed() >= Duration::from_millis(400));
    s.send(Command::Limit(running.id, 0));
    finish(&rx, &srv);
}
