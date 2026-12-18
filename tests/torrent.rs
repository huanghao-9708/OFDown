#![cfg(feature = "bt")]
//! Only loopback is used. One local, deliberately enabled seeder supplies
//! deterministic synthetic data to the app's download-only engine.
#[path = "../src/smoke/seeder.rs"]
mod seeder;
use ofdown::{
    Command, Job, Phase, Service, Settings, Snapshot,
    discovery::{Dht, Discovery},
};
use seeder::Seeder;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Requests {
    original: AtomicUsize,
    backup: AtomicUsize,
    lists: AtomicUsize,
}

#[tokio::test]
async fn list_preview_checks_http_stream_limits_and_keeps_the_good_draft() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/list?token=private-token",
        socket.local_addr().unwrap()
    );
    let mut draft = Discovery::default();
    draft.feed.clone_from(&url);

    // No Content-Length on the valid body. The stream limit must also work
    // without an announced size, including across chunk boundaries.
    let socket = &socket;
    let serve = |response: Vec<u8>| async move {
        let (mut client, _) = tokio::time::timeout(Duration::from_secs(5), socket.accept())
            .await
            .unwrap()
            .unwrap();
        let mut request = vec![];
        while request.len() < 8192 && !request.ends_with(b"\r\n\r\n") {
            request.push(client.read_u8().await.unwrap());
        }
        assert!(request.starts_with(b"GET /list?token=private-token "));
        // A client rejecting the headers may close before consuming the body.
        let _ = client.write_all(&response).await;
    };
    let ok = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
    let good = [ok.as_slice(), b"# local\nhttps://example.org/announce\n"].concat();
    let (result, ()) = tokio::join!(draft.refresh(), serve(good));
    let draft = result.unwrap();
    assert_eq!(draft.cached(), ["https://example.org/announce"]);
    let updated = draft.updated_at().unwrap();
    let oversized = [
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n40000\r\n".as_slice(),
        &vec![b' '; 256 * 1024],
        b"\r\n1\r\nx\r\n0\r\n\r\n",
    ]
    .concat();
    let too_many = (0..129)
        .map(|n| format!("https://example.org/{n}\n"))
        .collect::<String>();
    let redirect = format!("HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\n\r\n");
    for (reply, expected) in [
        (redirect.into_bytes(), "HTTP 302"),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 262145\r\n\r\n".to_vec(),
            "256 KiB",
        ),
        (oversized, "256 KiB"),
        ([ok.as_slice(), too_many.as_bytes()].concat(), "128"),
        ([ok.as_slice(), b"\xff"].concat(), "UTF-8"),
        ([ok.as_slice(), b"# comment\n"].concat(), "为空"),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 512\r\n\r\nshort".to_vec(),
            "中断",
        ),
    ] {
        let (result, ()) = tokio::join!(draft.clone().refresh(), serve(reply));
        let error = result.err().expect("invalid list was accepted");
        assert!(
            error.contains(expected) && !error.contains("private-token"),
            "{error}"
        );
        assert_eq!(draft.cached(), ["https://example.org/announce"]);
        assert_eq!(draft.updated_at(), Some(updated));
    }
}

struct Swarm {
    advertised: Arc<AtomicU16>,
    requests: Arc<Requests>,
    seeder: Seeder,
    tracker: String,
    stop: Arc<AtomicBool>,
}
impl Swarm {
    fn new(folder: &Path) -> Self {
        let seeder = Seeder::new(folder);
        let advertised = Arc::new(AtomicU16::new(seeder.port));
        let peer_port = advertised.clone();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let tracker = format!("http://{}/announce", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let finished = stop.clone();
        let requests = Arc::new(Requests::default());
        let counts = requests.clone();
        let feed = format!("# local test\r\n{tracker}\r\n{tracker}\n");
        thread::spawn(move || {
            while !finished.load(Ordering::Relaxed) {
                let Ok((mut socket, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while request.len() < 8192 && !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n) = socket.read(&mut buf) else { break };
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                }
                if request.is_empty() {
                    continue;
                }
                let body = if request.starts_with(b"GET /list ") {
                    counts.lists.fetch_add(1, Ordering::SeqCst);
                    feed.as_bytes().to_vec()
                } else if request.starts_with(b"GET /unusable") {
                    counts.original.fetch_add(1, Ordering::SeqCst);
                    b"d8:intervali30e5:peers0:e".to_vec()
                } else {
                    counts.backup.fetch_add(1, Ordering::SeqCst);
                    [
                        b"d8:intervali30e5:peers6:".as_slice(),
                        &[127, 0, 0, 1],
                        &peer_port.load(Ordering::SeqCst).to_be_bytes(),
                        b"e",
                    ]
                    .concat()
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(&body);
            }
        });
        Self {
            advertised,
            requests,
            seeder,
            tracker,
            stop,
        }
    }
    fn empty_tracker(&self) -> String {
        self.tracker.replace("/announce", "/unusable")
    }
    fn break_original(&self, file: &Path, private: bool) {
        let mut bytes = fs::read(file).unwrap();
        let tr = self.tracker.as_bytes();
        let dead = self.empty_tracker();
        assert_eq!(tr.len(), dead.len());
        while let Some(i) = bytes.windows(tr.len()).position(|x| x == tr) {
            bytes[i..i + tr.len()].copy_from_slice(dead.as_bytes());
        }
        if private {
            mark_private(&mut bytes);
        }
        assert_eq!(
            librqbit::torrent_from_bytes(&bytes)
                .unwrap()
                .info
                .data
                .private,
            private
        );
        fs::write(file, bytes).unwrap();
    }
    fn seed(&self, path: &Path, torrent: &Path) -> String {
        self.seed_with_piece_length(path, torrent, 64 * 1024)
    }
    fn seed_with_piece_length(&self, path: &Path, torrent: &Path, length: u32) -> String {
        self.seeder
            .share(path, torrent, length, vec![self.tracker.clone()])
    }
}

/// The only peer returned by the tracker is an introducer with no data.
/// The peer that actually holds the file is mentioned only in a PeX message.
fn introduce(swarm: &Swarm, destination: u16) -> mpsc::Receiver<()> {
    extension_peer(
        swarm,
        [
            b"\x14\x00d1:md6:ut_pexi1eee".to_vec(),
            [
                b"\x14\x01d5:added6:\x7f\0\0\x01".as_slice(),
                &destination.to_be_bytes(),
                b"e",
            ]
            .concat(),
        ],
    )
}

fn extension_peer(swarm: &Swarm, messages: [Vec<u8>; 2]) -> mpsc::Receiver<()> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    swarm
        .advertised
        .store(listener.local_addr().unwrap().port(), Ordering::SeqCst);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut client, _) = listener.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut handshake = [0; 68];
        client.read_exact(&mut handshake).unwrap();
        assert_eq!(&handshake[1..20], b"BitTorrent protocol");
        assert_ne!(handshake[25] & 16, 0);
        handshake[20..28].fill(0);
        handshake[25] = 16;
        handshake[48..].copy_from_slice(b"-OD1100-0123456789ab");
        client.write_all(&handshake).unwrap();
        for payload in messages {
            client
                .write_all(&(payload.len() as u32).to_be_bytes())
                .unwrap();
            client.write_all(&payload).unwrap();
        }
        tx.send(()).unwrap();
        let _ = std::io::copy(&mut client, &mut std::io::sink());
    });
    rx
}

#[test]
fn local_discovery_receives_a_loopback_announcement_without_dht_or_trackers() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path();
    let seed = folder.join("origin");
    fs::create_dir(&seed).unwrap();
    let sample = seed.join("local.bin");
    let data = vec![37; 64 * 1024 + 11];
    fs::write(&sample, &data).unwrap();
    let seeder = Seeder::new(&seed);
    let torrent = folder.join("local.torrent");
    seeder.share(&sample, &torrent, 64 * 1024, Vec::new());
    let bytes = fs::read(&torrent).unwrap();
    let hash = librqbit::torrent_from_bytes(&bytes)
        .unwrap()
        .info_hash
        .as_string();
    let (app, rx) = start(folder);
    let mut prefs = Discovery::default();
    prefs.dht = Dht::Off;
    prefs.local = true;
    configure(&app, &rx, prefs);
    add(
        &app,
        folder,
        torrent.to_string_lossy().into(),
        String::new(),
    );
    let live = receive(&rx, |j| j.bt.is_some_and(|stats| stats.idle_seconds >= 1));
    let stats = live.bt.unwrap();
    assert!(
        !stats.dht
            && stats.local_discovery
            && stats.original_trackers == 0
            && stats.extra_trackers == 0
    );
    // Several clients can share this discovery port. Deliver the announcement
    // via the actual group on loopback, with TTL zero so it cannot leave the host.
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.set_multicast_ttl_v4(0).unwrap();
    sender.set_multicast_loop_v4(true).unwrap();
    let message = format!(
        "BT-SEARCH * HTTP/1.1\r\nHost: 239.192.152.143:6771\r\nPort: {}\r\nInfohash: {hash}\r\n\r\n\r\n",
        seeder.port
    );
    for _ in 0..3 {
        sender
            .send_to(message.as_bytes(), "239.192.152.143:6771")
            .unwrap();
        thread::sleep(Duration::from_millis(75));
    }
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(fs::read(done.target()).unwrap(), data);
}

#[test]
fn pex_is_the_only_path_to_payload_and_is_ignored_by_private_torrents() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path();
    let seed = folder.join("seed");
    fs::create_dir(&seed).unwrap();
    let data = vec![5; 256 * 1024 + 37];
    let file = seed.join("pex.bin");
    fs::write(&file, &data).unwrap();
    let torrent = folder.join("pex.torrent");
    let swarm = Swarm::new(&seed);
    swarm.seed(&file, &torrent);
    let (app, rx) = start(folder);
    let introduced = introduce(&swarm, swarm.seeder.port);
    add(
        &app,
        folder,
        torrent.to_string_lossy().into(),
        String::new(),
    );
    introduced.recv_timeout(Duration::from_secs(10)).unwrap();
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(fs::read(done.target()).unwrap(), data);
    let canary = TcpListener::bind("127.0.0.1:0").unwrap();
    canary.set_nonblocking(true).unwrap();
    let introduced = introduce(&swarm, canary.local_addr().unwrap().port());
    let mut bytes = fs::read(&torrent).unwrap();
    mark_private(&mut bytes);
    fs::write(&torrent, bytes).unwrap();
    add(
        &app,
        folder,
        torrent.to_string_lossy().into(),
        String::new(),
    );
    introduced.recv_timeout(Duration::from_secs(10)).unwrap();
    let private = receive(&rx, |j| {
        j.bt.is_some_and(|bt| bt.private && bt.idle_seconds >= 2)
    });
    assert_eq!(private.bytes, 0);
    assert_eq!(
        canary.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    app.send(Command::Toggle(private.id));
    receive(&rx, |j| j.phase == Phase::Paused);
}

fn mark_private(bytes: &mut Vec<u8>) {
    let mark = b"4:infod";
    let i = bytes.windows(mark.len()).position(|x| x == mark).unwrap() + mark.len();
    bytes.splice(i..i, b"7:privatei1e".iter().copied());
}

fn configure(app: &Service, rx: &mpsc::Receiver<Snapshot>, p: Discovery) {
    app.send(Command::Options(
        Settings::default(),
        "direct".into(),
        Box::new(p),
    ));
    loop {
        let s = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(s.error.is_empty(), "{}", s.error);
        if s.saved {
            break;
        }
    }
}

fn requested(counter: &AtomicUsize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while counter.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "no request to local endpoint");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn dead_original_uses_manual_or_subscribed_tracker_and_reuses_protected_cache() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path();
    let seed = folder.join("seed");
    fs::create_dir(&seed).unwrap();
    let data = (0..1_048_613).map(|n| (n % 251) as u8).collect::<Vec<_>>();
    let file = seed.join("public.bin");
    fs::write(&file, &data).unwrap();
    let torrent = folder.join("public.torrent");
    let swarm = Swarm::new(&seed);
    let magnet = swarm.seed(&file, &torrent);
    swarm.break_original(&torrent, false);
    let hash = format!("{:x}", Sha256::digest(&data));
    let old = swarm.empty_tracker();
    // There are no direct peers and DHT is disabled. The sole native
    // tracker returns an empty peer list. Only the extra can supply data.
    let (mut app, rx) = start(folder);
    let mut prefs = Discovery::default();
    prefs.dht = Dht::Off;
    prefs.subscribe = true;
    prefs.feed = swarm.tracker.replace("/announce", "/list");
    configure(&app, &rx, prefs);
    add(&app, folder, torrent.to_string_lossy().into(), hash.clone());
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(fs::read(done.target()).unwrap(), data);
    assert_eq!(done.digest, hash);
    requested(&swarm.requests.original);
    requested(&swarm.requests.backup);
    assert_eq!(swarm.requests.lists.load(Ordering::SeqCst), 1);
    app.shutdown();
    let (app, rx) = start(folder);
    let mut prefs = app.discovery().unwrap();
    assert_eq!(prefs.cached(), std::slice::from_ref(&swarm.tracker));
    assert!(prefs.updated_at().is_some() && !prefs.update_failed());
    let first = swarm.requests.backup.load(Ordering::SeqCst);
    let url = format!("{}&tr={old}", magnet.split_once("&x.pe=").unwrap().0);
    app.send(Command::PublicMagnet {
        url,
        name: "confirmed.bin".into(),
        folder: folder.into(),
        expected: hash.clone(),
    });
    receive(&rx, |j| j.public_magnet && j.phase != Phase::Done);
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(done.digest, hash);
    assert_eq!(fs::read(done.target()).unwrap(), data);
    assert!(swarm.requests.backup.load(Ordering::SeqCst) > first);
    assert_eq!(swarm.requests.lists.load(Ordering::SeqCst), 1);
    prefs.subscribe = false;
    prefs.manual = vec![old, swarm.tracker.clone(), swarm.tracker.clone()];
    configure(&app, &rx, prefs);
    let before = swarm.requests.backup.load(Ordering::SeqCst);
    add(&app, folder, torrent.to_string_lossy().into(), hash.clone());
    receive(&rx, |j| j.phase != Phase::Done);
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(fs::read(done.target()).unwrap(), data);
    assert!(swarm.requests.backup.load(Ordering::SeqCst) > before);
    assert_eq!(swarm.requests.lists.load(Ordering::SeqCst), 1);
}

#[test]
fn private_torrent_and_unconfirmed_magnet_do_not_contact_backup_or_feed() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path();
    let seed = folder.join("seed");
    fs::create_dir(&seed).unwrap();
    let name = seed.join("private.bin");
    fs::write(&name, vec![9; 256 * 1024 + 17]).unwrap();
    let torrent = folder.join("private.torrent");
    let swarm = Swarm::new(&seed);
    let magnet = swarm.seed(&name, &torrent);
    swarm.break_original(&torrent, true);
    let (app, rx) = start(folder);
    let mut prefs = Discovery::default();
    prefs.dht = Dht::Public;
    prefs.local = true;
    prefs.subscribe = true;
    prefs.manual = vec![swarm.tracker.clone()];
    prefs.feed = swarm.tracker.replace("/announce", "/list");
    configure(&app, &rx, prefs);
    add(
        &app,
        folder,
        torrent.to_string_lossy().into(),
        String::new(),
    );
    let private = receive(&rx, |j| j.bt.is_some_and(|bt| bt.idle_seconds >= 1));
    let bt = private.bt.unwrap();
    assert!(bt.private && !bt.dht && !bt.local_discovery);
    assert_eq!((bt.original_trackers, bt.extra_trackers), (1, 0));
    assert_eq!(bt.activity, ofdown::BtActivity::Searching);
    assert_eq!(bt.received_bytes, 0);
    requested(&swarm.requests.original);
    app.send(Command::Toggle(private.id));
    receive(&rx, |j| j.phase == Phase::Paused);
    swarm.requests.original.store(0, Ordering::SeqCst);
    let url = format!(
        "{}&tr={}",
        magnet.split_once("&x.pe=").unwrap().0,
        swarm.empty_tracker()
    );
    add(&app, folder, url, String::new());
    let resolving = receive(&rx, |j| {
        j.protocol == ofdown::Protocol::Magnet && j.phase == Phase::Connecting
    });
    requested(&swarm.requests.original);
    app.send(Command::Toggle(resolving.id));
    let paused = receive(&rx, |j| j.phase == Phase::Paused);
    assert_eq!(paused.bt, None);
    assert!(!paused.public_magnet);
    assert_eq!(swarm.requests.lists.load(Ordering::SeqCst), 0);
    assert_eq!(swarm.requests.backup.load(Ordering::SeqCst), 0);

    // The *same* paused task can opt in once the user confirms it is public.
    // No new task, new file name or DHT bootstrap is needed to recover it.
    let mut prefs = app.discovery().unwrap();
    prefs.dht = Dht::Off;
    prefs.local = false;
    configure(&app, &rx, prefs);
    app.send(Command::SetPublicMagnet(paused.id.clone(), true));
    let opted = receive(&rx, |j| j.public_magnet);
    assert_eq!(opted.phase, Phase::Paused);
    app.send(Command::Toggle(paused.id.clone()));
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(done.id, paused.id);
    assert_eq!(fs::read(done.target()).unwrap(), fs::read(name).unwrap());
    assert_eq!(swarm.requests.lists.load(Ordering::SeqCst), 1);
    assert!(swarm.requests.backup.load(Ordering::SeqCst) > 0);
}

#[test]
fn private_metadata_revokes_mistaken_consent_and_stays_private_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path();
    let swarm = Swarm::new(folder);
    // The regular test seeder correctly refuses to exchange private metadata.
    // Simulate a peer that sends it anyway. The only path to this peer is
    // through the configured, loopback-only list. No payload is ever served.
    let info = b"d6:lengthi1e4:name9:probe.bin12:piece lengthi16384e6:pieces20:123456789012345678907:privatei1ee";
    let bytes = [b"d4:info".as_slice(), info, b"e"].concat();
    let meta = librqbit::torrent_from_bytes(&bytes).unwrap();
    assert!(meta.info.data.private);
    let url = format!("magnet:?xt=urn:btih:{}", meta.info_hash.as_string());
    let len = info.len();
    let sent = extension_peer(
        &swarm,
        [
            format!("\x14\x00d1:md11:ut_metadatai3ee13:metadata_sizei{len}ee").into_bytes(),
            [
                format!("\x14\x03d8:msg_typei1e5:piecei0e10:total_sizei{len}ee").as_bytes(),
                info,
            ]
            .concat(),
        ],
    );
    let (mut app, rx) = start(folder);
    let mut p = Discovery::default();
    p.dht = Dht::Off;
    p.subscribe = true;
    p.feed = swarm.tracker.replace("/announce", "/list");
    configure(&app, &rx, p);
    app.send(Command::PublicMagnet {
        url,
        name: "protected.bin".into(),
        folder: folder.into(),
        expected: String::new(),
    });
    sent.recv_timeout(Duration::from_secs(10)).unwrap();
    let problem = receive(&rx, |j| j.phase == Phase::Problem);
    assert!(problem.message.contains("私有种子"), "{}", problem.message);
    assert!(!problem.public_magnet && !problem.can_change_magnet_sources());
    assert!(problem.bt.is_none() && problem.bytes == 0 && !problem.target().exists());
    assert_eq!(swarm.requests.lists.load(Ordering::SeqCst), 1);
    app.shutdown();

    let (app, rx) = start(folder);
    let restored = receive(&rx, |j| j.id == problem.id);
    assert!(!restored.public_magnet && !restored.can_change_magnet_sources());
    // Changing to a fresh feed avoids mistaking a cache hit for privacy.
    let other = Swarm::new(folder);
    let mut prefs = app.discovery().unwrap();
    prefs.feed = other.tracker.replace("/announce", "/list");
    prefs.manual = vec![other.tracker.clone()];
    prefs.local = true;
    prefs.dht = Dht::Public;
    configure(&app, &rx, prefs);
    app.send(Command::Toggle(restored.id.clone()));
    receive(&rx, |j| j.phase != Phase::Problem);
    let stopped = receive(&rx, |j| j.phase == Phase::Problem);
    assert_eq!(stopped.id, restored.id);
    assert!(stopped.message.contains("私有磁链缺少原始来源"));
    assert_eq!(other.requests.lists.load(Ordering::SeqCst), 0);
    assert_eq!(other.requests.backup.load(Ordering::SeqCst), 0);
}

impl Drop for Swarm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn receive(rx: &mpsc::Receiver<Snapshot>, until: impl Fn(&Job) -> bool) -> Job {
    let end = Instant::now() + Duration::from_secs(30);
    let mut last = None;
    loop {
        let snap = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|e| panic!("no progress: {e:?}, last state {last:?}"));
        assert!(snap.error.is_empty(), "{}", snap.error);
        if let Some(job) = snap.jobs.into_iter().next() {
            last = Some((job.phase, job.bytes, job.total, job.strategy.clone()));
            if until(&job) {
                return job;
            }
            assert_ne!(job.phase, Phase::Problem, "{}", job.message);
        }
    }
}

fn start(folder: &Path) -> (Service, mpsc::Receiver<Snapshot>) {
    let (tx, rx) = mpsc::channel();
    let app = Service::start(folder.join("db"), move |s| {
        let _ = tx.send(s);
    })
    .unwrap();
    (app, rx)
}
fn add(app: &Service, folder: &Path, input: String, expected: String) {
    app.send(Command::Add {
        single: false,
        url: input,
        name: String::new(),
        folder: folder.to_owned(),
        expected,
    });
}

fn queue_snapshot(rx: &mpsc::Receiver<Snapshot>, condition: impl Fn(&[Job]) -> bool) -> Vec<Job> {
    let end = Instant::now() + Duration::from_secs(30);
    let mut last = Vec::new();
    loop {
        let snap = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|e| panic!("{e}: {last:?}"));
        assert!(snap.error.is_empty(), "{}", snap.error);
        assert!(
            snap.jobs.iter().all(|j| j.phase != Phase::Problem),
            "{:?}",
            snap.jobs
                .iter()
                .map(|j| (&j.name, &j.message))
                .collect::<Vec<_>>()
        );
        if condition(&snap.jobs) {
            return snap.jobs;
        }
        last = snap
            .jobs
            .iter()
            .map(|j| {
                (
                    j.name.clone(),
                    j.phase,
                    j.bytes,
                    j.bt.map(|bt| bt.idle_seconds),
                )
            })
            .collect();
    }
}

#[test]
fn stalled_bt_yields_one_slot_after_caps_end_and_automatically_resumes() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path();
    let seed = folder.join("seed");
    fs::create_dir(&seed).unwrap();
    let file = seed.join("stalled.bin");
    let data = vec![71u8; 256 * 1024 + 17];
    fs::write(&file, &data).unwrap();
    let digest = format!("{:x}", Sha256::digest(&data));
    let swarm = Swarm::new(&seed);
    let torrent = folder.join("stalled.torrent");
    swarm.seed(&file, &torrent);
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    swarm
        .advertised
        .store(silent.local_addr().unwrap().port(), Ordering::SeqCst);
    let (app, rx) = start(folder);
    let settings = Settings {
        concurrent: 1,
        queue: ofdown::QueueOptions {
            yield_slow: true,
            slow_secs: 5,
            ..Default::default()
        },
        rate_plan: ofdown::RateOptions {
            mode: ofdown::RateMode::Alternate,
            alternate_kib: 256,
            ..Default::default()
        },
        ..Default::default()
    };
    let settings_next = settings.clone();
    app.send(Command::Configure(settings));
    add(
        &app,
        folder,
        torrent.to_string_lossy().into(),
        digest.clone(),
    );
    let first = queue_snapshot(&rx, |jobs| jobs.first().is_some_and(|j| j.bt.is_some()));
    let id = first[0].id.clone();
    add(
        &app,
        folder,
        ofdown::sample::URL.into(),
        ofdown::sample::HASH.into(),
    );
    let capped = queue_snapshot(&rx, |jobs| {
        jobs.first().is_some_and(|j| j.phase == Phase::Queued)
            && jobs
                .get(1)
                .and_then(|j| j.bt)
                .is_some_and(|bt| bt.idle_seconds >= 6)
    });
    assert_eq!(capped[1].phase, Phase::Running);
    app.send(Command::Limit(id.clone(), 128));
    app.send(Command::Configure(Settings {
        rate_plan: ofdown::RateOptions::default(),
        ..settings_next
    }));
    let local_cap = queue_snapshot(&rx, |jobs| {
        jobs.get(1)
            .is_some_and(|j| j.limit_kib == 128 && j.bt.is_some_and(|bt| bt.idle_seconds >= 12))
    });
    assert_eq!(local_cap[0].phase, Phase::Queued);
    app.send(Command::Limit(id.clone(), 0));
    let wait = queue_snapshot(&rx, |jobs| {
        jobs.get(1)
            .is_some_and(|j| j.phase == Phase::RetryWait && j.yielded)
    });
    assert_eq!(wait[1].id, id);
    assert!(wait[1].bt.is_none() && wait[1].part().is_file());
    assert!(wait[1].remaining <= 5 && wait[1].remaining > 0);
    swarm.advertised.store(swarm.seeder.port, Ordering::SeqCst);
    let completed = queue_snapshot(&rx, |jobs| {
        jobs.len() == 2 && jobs.iter().all(|j| j.phase == Phase::Done)
    });
    let resumed = completed.iter().find(|j| j.id == id).unwrap();
    assert_eq!(resumed.digest, digest);
    assert_eq!(fs::read(resumed.target()).unwrap(), data);
    assert!(!resumed.part().exists());
    assert_eq!(
        completed.iter().find(|j| j.id != id).unwrap().digest,
        ofdown::sample::HASH
    );
}

#[test]
fn magnet_probe_limit_leaves_capacity_for_other_protocols() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path();
    let seed = folder.join("seed");
    fs::create_dir(&seed).unwrap();
    let file = seed.join("probe.bin");
    fs::write(&file, vec![1u8; 128 * 1024 + 19]).unwrap();
    let torrent = folder.join("probe.torrent");
    let swarm = Swarm::new(&seed);
    let magnet = swarm.seed(&file, &torrent);
    let stalled = format!(
        "{}&tr={}",
        magnet.split_once("&x.pe=").unwrap().0,
        swarm.empty_tracker()
    );
    let (app, rx) = start(folder);
    app.send(Command::Configure(Settings {
        concurrent: 3,
        queue: ofdown::QueueOptions {
            magnet_probes: 1,
            ..Default::default()
        },
        ..Settings::default()
    }));
    add(&app, folder, stalled, String::new());
    let first = queue_snapshot(&rx, |jobs| {
        jobs.first().is_some_and(|j| j.phase == Phase::Connecting)
    });
    requested(&swarm.requests.original);
    add(&app, folder, magnet, String::new());
    add(
        &app,
        folder,
        ofdown::sample::URL.into(),
        ofdown::sample::HASH.into(),
    );
    let completed = queue_snapshot(&rx, |jobs| jobs.len() == 3 && jobs[0].phase == Phase::Done);
    assert_eq!(completed[1].phase, Phase::Queued);
    assert_eq!(completed[2].phase, Phase::Connecting);
    app.send(Command::Toggle(first[0].id.clone()));
    let released = queue_snapshot(&rx, |jobs| jobs.len() == 3 && jobs[1].phase == Phase::Done);
    assert_eq!(released[2].phase, Phase::Paused);
    assert_eq!(
        fs::read(released[1].target()).unwrap(),
        fs::read(file).unwrap()
    );
}

#[test]
fn torrent_and_magnet_download_verified_content_without_clobbering() {
    let d = tempfile::tempdir().unwrap();
    let folder = d.path();
    let seeding = folder.join("seed");
    fs::create_dir(&seeding).unwrap();
    let src = seeding.join("sample.bin");
    let out = folder.join("demo.torrent");
    let data = (0..512 * 1024 + 17)
        .map(|n| (n % 251) as u8)
        .collect::<Vec<_>>();
    fs::write(&src, &data).unwrap();
    let swarm = Swarm::new(&seeding);
    let magnet = swarm.seed(&src, &out);
    let original = folder.join("sample.bin");
    fs::write(&original, b"existing").unwrap();
    let (app, rx) = start(folder);
    let on_add = folder.join("received");
    let on_done = folder.join("verified");
    fs::create_dir(&on_add).unwrap();
    fs::create_dir(&on_done).unwrap();
    app.send(Command::Profile(
        Settings::default(),
        "direct".into(),
        None,
        Box::new(ofdown::SaveOptions {
            torrent_on_add: Some(on_add.clone()),
            torrent_on_finish: Some(on_done.clone()),
            ..Default::default()
        }),
    ));
    loop {
        let settings = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(settings.error.is_empty(), "{}", settings.error);
        if settings.saved {
            break;
        }
    }
    let torrent_bytes = fs::read(&out).unwrap();
    let sha = format!("{:x}", Sha256::digest(&data));
    for url in [out.to_str().unwrap().to_string(), magnet] {
        add(&app, folder, url, sha.clone());
        receive(&rx, |j| j.phase != Phase::Done);
        let done = receive(&rx, |j| j.phase == Phase::Done);
        assert_eq!(fs::read(done.target()).unwrap(), data);
        assert_eq!(done.digest, sha);
        assert!(!done.part().exists());
        assert_eq!(fs::read(&original).unwrap(), b"existing");
        if done.protocol == ofdown::Protocol::Torrent {
            for folder in [&on_add, &on_done] {
                assert_eq!(
                    fs::read(folder.join(format!("{}.torrent", done.id))).unwrap(),
                    torrent_bytes
                );
            }
        }
    }
    assert_eq!(fs::read_dir(&on_add).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&on_done).unwrap().count(), 1);
    assert_eq!(fs::read(&out).unwrap(), torrent_bytes);
}

#[test]
fn multiple_files_keep_directories_and_verify_before_publication() {
    let d = tempfile::tempdir().unwrap();
    let folder = d.path();
    let seed = folder.join("bundle");
    fs::create_dir_all(seed.join("nested")).unwrap();
    fs::write(seed.join("first.bin"), vec![71; 91003]).unwrap();
    fs::write(seed.join("nested/second.bin"), vec![81; 222047]).unwrap();
    let swarm = Swarm::new(&seed);
    let torrent = folder.join("tree.torrent");
    swarm.seed(&seed, &torrent);
    let (app, rx) = start(folder);
    add(
        &app,
        folder,
        torrent.to_string_lossy().into_owned(),
        String::new(),
    );
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert!(done.directory);
    assert_ne!(done.target(), seed);
    for name in ["first.bin", "nested/second.bin"] {
        assert_eq!(
            fs::read(done.target().join(name)).unwrap(),
            fs::read(seed.join(name)).unwrap()
        );
    }
    assert!(!done.part().exists());
    app.send(Command::Remove(done.id.clone()));
    while !rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .jobs
        .is_empty()
    {}
    assert!(done.target().join("nested/second.bin").is_file());
}

#[test]
fn select_files_reuses_verified_boundary_pieces_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path();
    let seed = folder.join("fixture");
    fs::create_dir_all(seed.join("media")).unwrap();
    fs::write(seed.join("a-extra.bin"), vec![7; 8 * 1024 * 1024 + 13]).unwrap();
    fs::write(seed.join("z-extra.bin"), vec![33; 12 * 1024 * 1024 + 9]).unwrap();
    let video: Vec<u8> = (0..2 * 1024 * 1024 + 19)
        .map(|i| (i % 251 + 1) as u8)
        .collect();
    let subtitles = b"OFDown subtitle fixture\n".repeat(913);
    fs::write(seed.join("media/video.mkv"), &video).unwrap();
    fs::write(seed.join("media/zh.srt"), &subtitles).unwrap();
    let torrent = folder.join("fixture.torrent");
    let swarm = Swarm::new(&seed);
    let magnet = swarm.seed(&seed, &torrent);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let preview = rt
        .block_on(ofdown::preview_bt(
            &folder.join("db"),
            torrent.to_str().unwrap(),
            false,
        ))
        .unwrap();
    let from_magnet = rt
        .block_on(ofdown::preview_bt(&folder.join("db"), &magnet, false))
        .unwrap();
    assert_eq!(preview.info_hash, from_magnet.info_hash);
    assert_eq!(preview.files.len(), 4);
    assert!(
        preview
            .files
            .iter()
            .zip(from_magnet.files)
            .all(|(a, b)| a.index == b.index && a.path == b.path && a.bytes == b.bytes)
    );
    assert!(!folder.join("db").exists());

    let mut expected = Sha256::new();
    let mut files = Vec::new();
    for entry in preview.files {
        if entry.path.ends_with("/video.mkv") {
            expected.update(&video);
        } else if entry.path.ends_with("/zh.srt") {
            expected.update(&subtitles);
        } else {
            continue;
        }
        files.push(entry.index);
    }
    assert_eq!(files.len(), 2);
    let digest = format!("{:x}", expected.finalize());
    let published_bytes = (video.len() + subtitles.len()) as u64;
    let (mut app, rx) = start(folder);
    app.send(Command::Configure(Settings {
        global_kib: 192,
        notify: false,
        ..Settings::default()
    }));
    app.send(Command::AddBt {
        url: torrent.to_string_lossy().into(),
        name: "Selected".into(),
        folder: folder.into(),
        expected: digest.clone(),
        selection: ofdown::BtSelection {
            info_hash: preview.info_hash,
            files,
        },
        public: false,
        paused: true,
    });
    let added = receive(&rx, |j| j.phase == Phase::Paused);
    assert!(!added.part().exists() && !added.target().exists());
    app.send(Command::Toggle(added.id.clone()));
    let live = receive(&rx, |j| j.phase == Phase::Running && j.bytes >= 64 * 1024);
    assert_eq!(live.total, Some(published_bytes));
    app.send(Command::Toggle(added.id.clone()));
    let paused = receive(&rx, |j| j.phase == Phase::Paused);
    assert!(paused.bytes < published_bytes);
    let stage_size = fs::metadata(paused.part()).unwrap().len();
    assert!((published_bytes..=published_bytes + 4 * 64 * 1024).contains(&stage_size));
    app.shutdown();
    let original = fs::read(&torrent).unwrap();
    let mut changed = original.clone();
    mark_private(&mut changed);
    fs::write(&torrent, &changed).unwrap();

    let (app, rx) = start(folder);
    let reopened = receive(&rx, |j| j.phase == Phase::Paused);
    assert_eq!(
        (reopened.id, reopened.bytes),
        (paused.id.clone(), paused.bytes)
    );
    app.send(Command::Toggle(paused.id.clone()));
    receive(&rx, |j| j.phase != Phase::Paused);
    let blocked = receive(&rx, |j| j.phase == Phase::Problem);
    assert!(blocked.message.contains("信息哈希已变化"));
    assert_eq!(fs::metadata(blocked.part()).unwrap().len(), stage_size);
    fs::write(&torrent, &original).unwrap();
    fs::create_dir(folder.join("Selected")).unwrap();
    fs::write(folder.join("Selected/existing.txt"), b"keep me").unwrap();
    configure(&app, &rx, Discovery::default());
    app.send(Command::Toggle(paused.id.clone()));
    receive(&rx, |j| j.phase != Phase::Problem);
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(done.id, paused.id);
    assert_eq!(done.bytes, published_bytes);
    assert_eq!(done.digest, digest);
    assert_eq!(done.name, "Selected (1)");
    assert_eq!(
        fs::read(done.target().join("media/video.mkv")).unwrap(),
        video
    );
    assert_eq!(
        fs::read(done.target().join("media/zh.srt")).unwrap(),
        subtitles
    );
    assert_eq!(fs::read_dir(done.target()).unwrap().count(), 1);
    assert_eq!(
        fs::read_dir(done.target().join("media")).unwrap().count(),
        2
    );
    assert_eq!(
        fs::read(folder.join("Selected/existing.txt")).unwrap(),
        b"keep me"
    );
    assert!(!done.part().exists());
}

#[test]
fn torrent_restart_rejects_changed_metadata_and_repairs_bad_pieces() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    let seed = folder.join("seed");
    fs::create_dir(&seed).unwrap();
    let src = seed.join("resume.bin");
    let torrent = folder.join("original.torrent");
    let data: Vec<u8> = (0..4 * 1024 * 1024 + 137)
        .map(|n| (n % 251 + 1) as u8)
        .collect();
    let expected = format!("{:x}", Sha256::digest(&data));
    fs::write(&src, &data).unwrap();
    let peers = Swarm::new(&seed);
    peers.seed(&src, &torrent);
    let original = fs::read(&torrent).unwrap();
    let (app, rx) = start(folder);
    app.send(Command::Configure(Settings {
        global_kib: 512,
        notify: false,
        ..Settings::default()
    }));
    add(
        &app,
        folder,
        torrent.to_string_lossy().into_owned(),
        expected.clone(),
    );
    let partial = receive(&rx, |j| j.phase == Phase::Running && j.bytes >= 256 * 1024);
    app.send(Command::Toggle(partial.id.clone()));
    let paused = receive(&rx, |j| j.phase == Phase::Paused);
    assert!(paused.bytes >= partial.bytes && paused.bytes < data.len() as u64);
    assert_eq!((paused.rate, paused.bt), (0., None));
    assert!(!paused.target().exists());
    drop(app);

    let before = fs::read(paused.part()).unwrap();
    let replacement = seed.join("replacement.bin");
    fs::write(&replacement, vec![42; 100003]).unwrap();
    peers.seed(&replacement, &torrent);
    let (app, rx) = start(folder);
    let stored = receive(&rx, |j| j.phase == Phase::Paused);
    assert_eq!(
        (stored.id.as_str(), stored.bytes),
        (paused.id.as_str(), paused.bytes)
    );
    app.send(Command::Configure(Settings {
        notify: false,
        ..Settings::default()
    }));
    app.send(Command::Toggle(stored.id.clone()));
    let refused = receive(&rx, |j| j.phase == Phase::Problem);
    assert!(
        refused.message.contains("哈希已变化"),
        "{}",
        refused.message
    );
    assert_eq!(fs::read(paused.part()).unwrap(), before);
    assert!(!paused.target().exists());

    fs::write(&torrent, original).unwrap();
    // Damage one actual downloaded piece, keeping the same inode and length.
    let mut damaged = before;
    let completed = damaged
        .as_chunks_mut::<65536>()
        .0
        .iter_mut()
        .zip(data.as_chunks::<65536>().0)
        .find(|(disk, original)| disk == original)
        .expect("expected a verified piece")
        .0;
    completed[99] ^= 0x55;
    fs::write(paused.part(), damaged).unwrap();
    app.send(Command::Toggle(stored.id.clone()));
    receive(&rx, |j| j.phase.group() == 1);
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(done.id, stored.id);
    assert_eq!(done.digest, expected);
    assert_eq!(fs::read(done.target()).unwrap(), data);
    assert!(!done.part().exists());
}

#[test]
fn connected_peer_can_stall_and_resume_without_advancing_verified_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path();
    let (_peer, magnet) = seeder::interrupted(folder);
    let hash = format!("{:x}", Sha256::digest(vec![49u8; 4 * 1024 * 1024 - 137]));
    let (app, rx) = start(folder);
    add(&app, folder, magnet, hash.clone());
    let flow = receive(&rx, |j| j.bt.is_some_and(|b| b.received_bytes > 500_000));
    assert!(flow.rate > 0. && flow.bytes == 0);
    let waiting = receive(&rx, |j| j.bt.is_some_and(|b| b.idle_seconds >= 5));
    let bt = waiting.bt.unwrap();
    assert_eq!(bt.activity, ofdown::BtActivity::Waiting);
    assert_eq!(bt.active_peers, 0);
    assert!(bt.connected_peers > 0 && bt.received_bytes > 0);
    assert_eq!((waiting.rate, waiting.bytes), (0., 0));
    assert_eq!(bt.recent_bps.last(), Some(&0));
    assert!(bt.recent_bps.iter().any(|v| *v > 0));
    let recovered = receive(&rx, |j| {
        j.bt.is_some_and(|b| b.received_bytes > bt.received_bytes)
    });
    assert_eq!(
        recovered.bt.unwrap().activity,
        ofdown::BtActivity::Receiving
    );
    assert!(recovered.rate > 0. && recovered.bt.unwrap().idle_seconds < 2);
    eprintln!(
        "connected stall {}s, {} fetched, {} verified, recovered {:.0} B/s",
        bt.idle_seconds, bt.received_bytes, waiting.bytes, recovered.rate
    );
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(done.digest, hash);
    assert_eq!((done.rate, done.bt), (0., None));
}

#[test]
fn four_mib_piece_reports_traffic_before_verification() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    let seed = folder.join("peer");
    fs::create_dir(&seed).unwrap();
    let sample = seed.join("single-piece.bin");
    let torrent = folder.join("slow.torrent");
    // A single nearly full 4 MiB piece, just like a final short torrent piece.
    // Verified bytes should remain zero until we have the entire payload.
    let data: Vec<u8> = (0..4 * 1024 * 1024 - 137)
        .map(|n| (n % 249 + 1) as u8)
        .collect();
    let digest = format!("{:x}", Sha256::digest(&data));
    fs::write(&sample, &data).unwrap();
    let swarm = Swarm::new(&seed);
    let magnet = swarm.seed_with_piece_length(&sample, &torrent, 4 * 1024 * 1024);
    let (app, rx) = start(folder);
    app.send(Command::Configure(Settings {
        global_kib: 512,
        notify: false,
        ..Settings::default()
    }));
    for source in [magnet, torrent.to_string_lossy().into_owned()] {
        let start = Instant::now();
        add(&app, folder, source, digest.clone());
        receive(&rx, |j| j.phase != Phase::Done);
        let mut samples = Vec::new();
        let mut saw_supplier = false;
        let mut last_received = 0;
        let end = start + Duration::from_secs(45);
        let done = loop {
            let event = rx
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .unwrap();
            assert!(event.error.is_empty(), "{}", event.error);
            let Some(j) = event.jobs.into_iter().next() else {
                continue;
            };
            assert_ne!(j.phase, Phase::Problem, "{}", j.message);
            if j.phase == Phase::Done {
                break j;
            }
            if let Some(bt) = j.bt {
                assert_eq!(j.phase, Phase::Running);
                assert!(bt.active_peers <= bt.connected_peers);
                saw_supplier |= bt.active_peers != 0;
                assert!(bt.received_bytes >= last_received);
                if bt.received_bytes > last_received && j.bytes == 0 {
                    assert!(j.rate > 0.);
                    samples.push(j.rate as u64);
                    let status = ofdown::control::Status::from(&j);
                    assert_eq!(status.bytes_per_second, j.rate as u64);
                    assert_eq!(status.bt, Some(bt));
                    assert!(
                        !serde_json::to_string(&status)
                            .unwrap()
                            .contains("127.0.0.1")
                    );
                    assert!(
                        !serde_json::to_string(&j)
                            .unwrap()
                            .contains("received_bytes")
                    );
                }
                last_received = bt.received_bytes;
            }
        };
        eprintln!(
            "{:?} 4 MiB piece, {} positive samples before verification, {:.1}s elapsed, peak {:.1} KiB/s",
            done.protocol,
            samples.len(),
            start.elapsed().as_secs_f64(),
            samples.iter().max().copied().unwrap_or(0) as f64 / 1024.
        );
        assert!(
            samples.len() >= 5,
            "no intermediate speed reports: {samples:?}"
        );
        assert!(saw_supplier);
        assert_eq!((done.rate, done.bt), (0., None));
        assert_eq!(done.digest, digest);
        assert_eq!(done.bytes, data.len() as u64);
        assert_eq!(fs::read(done.target()).unwrap(), data);
    }
}

fn socks5_auth_proxy(
    expected_user: &'static str,
    expected_pass: &'static str,
) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let forwarded = Arc::new(AtomicUsize::new(0));
    let count = forwarded.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut client) = stream else { break };
            let count = count.clone();
            thread::spawn(move || {
                let mut hdr = [0u8; 2];
                if client.read_exact(&mut hdr).is_err() || hdr[0] != 5 {
                    return;
                }
                let mut methods = vec![0u8; hdr[1] as usize];
                if client.read_exact(&mut methods).is_err() {
                    return;
                }
                if !methods.contains(&2) {
                    let _ = client.write_all(&[5, 0xff]);
                    return;
                }
                if client.write_all(&[5, 2]).is_err() {
                    return;
                }
                let mut ver_ulen = [0u8; 2];
                if client.read_exact(&mut ver_ulen).is_err() || ver_ulen[0] != 1 {
                    return;
                }
                let mut user = vec![0u8; ver_ulen[1] as usize];
                if client.read_exact(&mut user).is_err() {
                    return;
                }
                let mut plen = [0u8; 1];
                if client.read_exact(&mut plen).is_err() {
                    return;
                }
                let mut pass = vec![0u8; plen[0] as usize];
                if client.read_exact(&mut pass).is_err() {
                    return;
                }
                if user != expected_user.as_bytes() || pass != expected_pass.as_bytes() {
                    let _ = client.write_all(&[1, 1]);
                    return;
                }
                if client.write_all(&[1, 0]).is_err() {
                    return;
                }
                let mut req = [0u8; 4];
                if client.read_exact(&mut req).is_err() || req[0] != 5 || req[1] != 1 {
                    return;
                }
                let dest = match req[3] {
                    1 => {
                        let mut ip = [0u8; 4];
                        let mut p = [0u8; 2];
                        if client.read_exact(&mut ip).is_err() || client.read_exact(&mut p).is_err()
                        {
                            return;
                        }
                        std::net::SocketAddr::from((ip, u16::from_be_bytes(p)))
                    }
                    4 => {
                        let mut ip = [0u8; 16];
                        let mut p = [0u8; 2];
                        if client.read_exact(&mut ip).is_err() || client.read_exact(&mut p).is_err()
                        {
                            return;
                        }
                        std::net::SocketAddr::from((ip, u16::from_be_bytes(p)))
                    }
                    _ => return,
                };
                let Ok(mut remote) = std::net::TcpStream::connect(dest) else {
                    let _ = client.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]);
                    return;
                };
                if client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).is_err() {
                    return;
                }
                count.fetch_add(1, Ordering::SeqCst);
                let mut c_r = client.try_clone().unwrap();
                let mut r_w = remote.try_clone().unwrap();
                let t = thread::spawn(move || {
                    let _ = std::io::copy(&mut c_r, &mut r_w);
                    let _ = r_w.shutdown(std::net::Shutdown::Write);
                });
                let _ = std::io::copy(&mut remote, &mut client);
                let _ = client.shutdown(std::net::Shutdown::Write);
                let _ = t.join();
            });
        }
    });
    (port, forwarded)
}

#[test]
fn bt_socks5_proxy_enforces_no_udp_dht_or_lsd_leak_and_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    let seed = folder.join("seed");
    fs::create_dir(&seed).unwrap();
    let file = seed.join("Proxied.bin");
    let data = vec![77u8; 320 * 1024 + 17];
    let digest = format!("{:x}", Sha256::digest(&data));
    fs::write(&file, &data).unwrap();

    // 诱饵 UDP Tracker，如果在代理模式下发送了 UDP 报文则会立即记录
    let udp_trap = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp_trap.set_nonblocking(true).unwrap();
    let udp_url = format!("udp://{}/announce", udp_trap.local_addr().unwrap());

    let swarm = Swarm::new(&seed);
    let torrent = folder.join("proxied.torrent");
    swarm.seeder.share(
        &file,
        &torrent,
        64 * 1024,
        vec![udp_url, swarm.tracker.clone()],
    );

    let (socks_port, forwarded) = socks5_auth_proxy("btuser", "btpass");
    let (app, rx) = start(folder);
    let mut settings = Settings {
        notify: false,
        global_kib: 192,
        ..Settings::default()
    };
    settings.network.bt_proxy = ofdown::BtProxyMode::Socks5;
    settings.network.bt_proxy_host = "127.0.0.1".into();
    settings.network.bt_proxy_port = socks_port;
    settings.network.bt_proxy_auth = true;
    settings.network.bt_global_limit_enabled = true;
    settings.network.bt_global_limit = 60;
    settings.network.bt_peer_limit = 16;

    // 刻意同时打开 DHT=Public 与局域网发现，验证启用代理时会被强制禁用以防止真实 IP 泄漏
    let mut discovery = Discovery::default();
    discovery.dht = Dht::Public;
    discovery.local = true;
    discovery.manual = vec!["udp://127.0.0.1:65432/announce".into()];
    app.send(Command::SaveProfile {
        settings,
        proxy: "direct".into(),
        discovery: Some(Box::new(discovery)),
        destinations: Box::default(),
        credentials: Box::new(ofdown::ProxyCredentials {
            bt_username: "btuser".into(),
            bt_password: "btpass".into(),
            ..Default::default()
        }),
        keep_http_password: false,
        keep_bt_password: false,
    });
    loop {
        let s = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(s.error.is_empty(), "{}", s.error);
        if s.saved {
            break;
        }
    }

    add(
        &app,
        folder,
        torrent.to_string_lossy().into(),
        digest.clone(),
    );
    let mut saw_proxied_stats = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    let done = loop {
        let snap = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(snap.error.is_empty(), "{}", snap.error);
        if let Some(j) = snap.jobs.first() {
            assert_ne!(j.phase, Phase::Problem, "{}", j.message);
            if let Some(bt) = j.bt {
                assert_eq!(j.name, "Proxied.bin");
                assert!(!bt.dht && !bt.local_discovery);
                assert!(bt.proxied);
                assert_eq!(bt.original_trackers, 1);
                assert_eq!(bt.extra_trackers, 0);
                saw_proxied_stats = true;
            }
            if j.phase == Phase::Done {
                assert_eq!(j.name, "Proxied.bin");
                break j.clone();
            }
        }
    };
    assert_eq!(done.digest, digest);
    assert_eq!(fs::read(done.target()).unwrap(), data);
    assert!(saw_proxied_stats);
    assert!(forwarded.load(Ordering::SeqCst) >= 2);
    let mut trap_buf = [0u8; 64];
    assert!(udp_trap.recv(&mut trap_buf).is_err());
}

#[test]
fn ip_filter_blocks_matching_peer_until_reloaded_off() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    let seed = folder.join("seed");
    fs::create_dir(&seed).unwrap();
    let file = seed.join("Filtered.bin");
    let data = vec![55u8; 192 * 1024 + 17];
    let digest = format!("{:x}", Sha256::digest(&data));
    fs::write(&file, &data).unwrap();

    let swarm = Swarm::new(&seed);
    let torrent = folder.join("filtered.torrent");
    swarm
        .seeder
        .share(&file, &torrent, 64 * 1024, vec![swarm.tracker.clone()]);

    let filter_file = folder.join("block.p2p");
    fs::write(&filter_file, "loopback:127.0.0.1-127.0.0.1\n").unwrap();

    let (app, rx) = start(folder);
    let mut settings = Settings {
        notify: false,
        global_kib: 192,
        ..Settings::default()
    };
    settings.network.ip_filter_enabled = true;
    settings.network.ip_filter_trackers = true;
    settings.network.ip_filter_path = Some(filter_file);
    app.send(Command::SaveProfile {
        settings: settings.clone(),
        proxy: "direct".into(),
        discovery: None,
        destinations: Box::default(),
        credentials: Box::default(),
        keep_http_password: false,
        keep_bt_password: false,
    });
    let saved = loop {
        let s = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if s.saved {
            break s;
        }
    };
    assert_eq!(saved.ip_filter_count, 1);

    // 屏蔽 127.0.0.1 时应无法连接到本机 Tracker/Peer，处于寻找/等待状态
    add(
        &app,
        folder,
        torrent.to_string_lossy().into(),
        digest.clone(),
    );
    let blocked = receive(&rx, |j| j.bt.is_some());
    assert_eq!(blocked.bt.unwrap().connected_peers, 0);
    assert_eq!(swarm.requests.original.load(Ordering::SeqCst), 0);

    // 暂停后关闭 IP 过滤并重载生效，重新继续即顺利完成
    app.send(Command::Toggle(blocked.id.clone()));
    receive(&rx, |j| j.phase == Phase::Paused);
    settings.network.ip_filter_enabled = false;
    app.send(Command::SaveProfile {
        settings,
        proxy: "direct".into(),
        discovery: None,
        destinations: Box::default(),
        credentials: Box::default(),
        keep_http_password: false,
        keep_bt_password: false,
    });
    loop {
        let s = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if s.saved {
            assert_eq!(s.ip_filter_count, 0);
            break;
        }
    }
    app.send(Command::Toggle(blocked.id));
    let done = receive(&rx, |j| j.phase == Phase::Done);
    assert_eq!(done.digest, digest);
    assert_eq!(fs::read(done.target()).unwrap(), data);
}
