//! Loopback-only fixtures shared by the native smoke build and BT tests.
//! This module is excluded from normal release binaries.
use librqbit::{CreateTorrentOptions, ListenerOptions, Session, SessionOptions};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
pub struct Seeder {
    session: Arc<Session>,
    runtime: tokio::runtime::Runtime,
    pub port: u16,
}
impl Seeder {
    pub fn new(folder: &Path) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let session = runtime
            .block_on(Session::new_with_opts(
                folder.to_path_buf(),
                SessionOptions {
                    dht: None,
                    disable_local_service_discovery: true,
                    disable_trackers: true,
                    disable_upload: false,
                    listen: Some(ListenerOptions {
                        listen_addr: "127.0.0.1:0".parse().unwrap(),
                        enable_upnp_port_forwarding: false,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ))
            .unwrap();
        let port = session.listen_addr().unwrap().port();
        assert_ne!(port, 0);
        Self {
            session,
            runtime,
            port,
        }
    }
    pub fn share(&self, path: &Path, torrent: &Path, length: u32, trackers: Vec<String>) -> String {
        let (meta, handle) = self
            .runtime
            .block_on(self.session.create_and_serve_torrent(
                path,
                CreateTorrentOptions {
                    name: None,
                    trackers,
                    piece_length: Some(length),
                },
            ))
            .unwrap();
        self.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(8), handle.wait_until_completed())
                .await
                .unwrap()
                .unwrap();
        });
        fs::write(torrent, meta.as_bytes().unwrap()).unwrap();
        format!(
            "magnet:?xt=urn:btih:{}&x.pe=127.0.0.1:{}",
            meta.info_hash().as_string(),
            self.port
        )
    }
}
impl Drop for Seeder {
    fn drop(&mut self) {
        self.session.cancellation_token().cancel();
    }
}

/// Use a slow link with one controlled gap. Keep both TCP ends open and the
/// reverse direction flowing so the app observes an idle, connected peer.
pub fn interrupted(folder: &Path) -> (Seeder, String) {
    let seed = folder.join("controlled-peer");
    fs::create_dir(&seed).unwrap();
    let source = seed.join("Transfer-Sample.bin");
    fs::write(&source, vec![49u8; 4 * 1024 * 1024 - 137]).unwrap();
    let seeder = Seeder::new(&seed);
    let magnet = seeder.share(
        &source,
        &seed.join("original.torrent"),
        4 * 1024 * 1024,
        Vec::new(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let relay = listener.local_addr().unwrap();
    let port = seeder.port;
    let alive = Arc::downgrade(&seeder.session);
    thread::spawn(move || {
        let held = Arc::new(AtomicBool::new(false));
        while alive.strong_count() > 0 {
            let Ok((client, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            // Accepted sockets inherit the listener's nonblocking mode on Windows.
            client.set_nonblocking(false).unwrap();
            let Ok(peer) = TcpStream::connect(("127.0.0.1", port)) else {
                break;
            };
            let mut requests = client.try_clone().unwrap();
            let mut target = peer.try_clone().unwrap();
            thread::spawn(move || {
                let _ = std::io::copy(&mut requests, &mut target);
                let _ = target.shutdown(std::net::Shutdown::Write);
            });
            let held = held.clone();
            thread::spawn(move || {
                let mut sent = 0;
                let mut peer = peer;
                let mut client = client;
                let mut buf = [0u8; 16384];
                while let Ok(n) = peer.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if sent >= 1_572_864 && !held.swap(true, Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(7500));
                    }
                    if client.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    sent += n;
                    if n > 1024 {
                        thread::sleep(Duration::from_millis(28));
                    }
                }
                let _ = client.shutdown(std::net::Shutdown::Write);
            });
        }
    });
    (
        seeder,
        format!("{}&x.pe={relay}", magnet.split_once("&x.pe=").unwrap().0),
    )
}
