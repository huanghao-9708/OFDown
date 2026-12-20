//! Process-exit recovery matrix. Only linked into the test binary.
use super::*;
use std::{net::TcpListener, process::Command as Process, sync::mpsc, thread};

fn payload() -> Vec<u8> {
    (0..(512 * 1024 + 37))
        .map(|n| ((n * 17 + 13) % 251) as u8)
        .collect()
}
const CRASH_EXIT: i32 = 47;
const STAGES: u32 = 8;

#[test]
#[ignore = "Subprocess for recovery_matrix"]
fn interrupted_writer() {
    let Some(root) = std::env::var_os("OFDOWN_TEST_RECOVERY_ROOT").map(PathBuf::from) else {
        return;
    };
    let url = std::env::var("OFDOWN_TEST_URL").unwrap();
    let stage = std::env::var("OFDOWN_TEST_STAGE")
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let offset = std::env::var("OFDOWN_TEST_OFFSET")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let data = payload();
    let state = root.join("db");
    #[cfg(unix)]
    platform::private_folder(&state).unwrap();
    #[cfg(windows)]
    fs::create_dir(&state).unwrap();
    let db = Db::open(&state).unwrap();
    let mut j = Job::prepare(
        &url,
        "test.bin",
        &root,
        &hex(Sha256::new_with_prefix(&data)),
        false,
        &state,
        |_| false,
    )
    .unwrap();
    j.ranges = true;
    if stage == 7 {
        j.expected.clear();
    }
    if stage == 6 {
        j.ranges = false;
    }
    j.tag = Some("\"fixture\"".into());
    j.resource = hex(Sha256::new_with_prefix(url.as_bytes()));
    j.total = Some(data.len() as u64);
    j.phase = Phase::Running;
    let (_cancel, stop) = watch::channel(false);
    let (mut f, mut hash) = prepare(&db, &mut j, &stop, &|_| {}).unwrap();
    f.write_all(&data[..offset]).unwrap();
    hash.update(&data[..offset]);
    j.bytes = offset as u64;
    checkpoint(&db, &mut j, &f, &hash).unwrap();
    let end = if stage <= 2 {
        offset + 37_783
    } else {
        data.len()
    };
    f.write_all(&data[offset..end]).unwrap();
    hash.update(&data[offset..end]);
    j.bytes = end as u64;
    if stage == 0 {
        std::process::exit(CRASH_EXIT);
    }
    f.sync_all().unwrap();
    if stage == 1 {
        std::process::exit(CRASH_EXIT);
    }
    if (3..=5).contains(&stage) {
        j.eof = true;
        j.phase = Phase::Checking;
    }
    checkpoint(&db, &mut j, &f, &hash).unwrap();
    if !(4..=5).contains(&stage) {
        std::process::exit(CRASH_EXIT);
    }
    mark_internet(&j.part()).unwrap();
    j.phase = Phase::Publishing;
    db.save(&j).unwrap();
    if stage == 5 {
        rename_checked(&f, &j.part(), &j.target()).unwrap();
    }
    // Intentionally skip Rust destructors and SQLite shutdown.
    std::process::exit(CRASH_EXIT);
}

#[test]
#[ignore = "Starts 100 separate interrupted writer processes"]
fn recovery_matrix() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = listener.local_addr().unwrap();
    let url = format!("http://{socket}/test.bin");
    let (tx, rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let data = payload();
        for conn in listener.incoming() {
            let mut s = conn.unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut raw = vec![];
            while !raw.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                if s.read_exact(&mut b).is_err() {
                    return;
                }
                raw.push(b[0]);
                assert!(raw.len() < 8192);
            }
            let input = String::from_utf8(raw).unwrap().to_lowercase();
            let from: usize = input
                .lines()
                .find_map(|l| l.strip_prefix("range: bytes="))
                .unwrap()
                .trim_end_matches('-')
                .parse()
                .unwrap();
            assert!(input.contains("if-range: \"fixture\""));
            tx.send(from).unwrap();
            write!(s,"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{}/{}\r\nContent-Length: {}\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n",data.len()-1,data.len(),data.len()-from).unwrap();
            s.write_all(&data[from..]).unwrap();
        }
    });
    let mut seed = 0x0F_D0_00_01u32;
    let mut stages = [0; STAGES as usize];
    let data = payload();
    let expected = hex(Sha256::new_with_prefix(&data));
    for i in 0..100 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let stage = seed.rotate_left(13) % STAGES;
        let offset = (seed as usize % 400_000) + 100;
        stages[stage as usize] += 1;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let status = Process::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "engine::recovery_tests::interrupted_writer",
                "--ignored",
            ])
            .env("OFDOWN_TEST_RECOVERY_ROOT", root)
            .env("OFDOWN_TEST_URL", &url)
            .env("OFDOWN_TEST_STAGE", stage.to_string())
            .env("OFDOWN_TEST_OFFSET", offset.to_string())
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(CRASH_EXIT), "round {i}");
        let conflict = i % 3 == 0 && stage != 5;
        if conflict {
            fs::write(root.join("test.bin"), b"untouched").unwrap();
        }
        let (send, recv) = mpsc::channel();
        let mut svc = Service::start(root.join("db"), move |snap| {
            let _ = send.send(snap);
        })
        .unwrap();
        let mut job = recv
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .jobs
            .remove(0);
        if stage != 5 {
            assert_eq!(job.phase, Phase::Paused, "round {i}");
            svc.send(Command::Toggle(job.id.clone()));
            loop {
                let snap = recv.recv_timeout(Duration::from_secs(10)).unwrap();
                assert!(snap.error.is_empty(), "{}", snap.error);
                if let Some(done) = snap.finished {
                    job = *done;
                    break;
                }
            }
        }
        assert_eq!(job.phase, Phase::Done, "round {i}: {}", job.message);
        assert_eq!(job.digest, expected);
        assert_eq!(
            hex(Sha256::new_with_prefix(fs::read(job.target()).unwrap())),
            expected
        );
        assert!(!job.part().exists());
        if stage < 3 || stage == 7 {
            let actual = rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert_eq!(
                actual,
                match stage {
                    2 => offset + 37_783,
                    7 => data.len() - 1,
                    _ => offset,
                },
                "wrong resume offset round {i}"
            );
        }
        assert!(rx.try_recv().is_err());
        if conflict {
            assert_eq!(fs::read(root.join("test.bin")).unwrap(), b"untouched");
        }
        svc.shutdown();
    }
    drop(std::net::TcpStream::connect(socket).unwrap());
    server.join().unwrap();
    assert!(stages.iter().all(|&n| n > 0));
    eprintln!(
        "100 process exits verified at write, sync, commit, EOF, before/after rename, last byte with/without expected hash: {stages:?}"
    );
}
