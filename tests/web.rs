//! 第八阶段可选受控 Web 管理集成测试：
//! 覆盖密码未设禁止启用、PBKDF2 认证、暴力破解 IP 封禁、Cookie 会话与安全属性、
//! CSRF / Origin / Clickjacking / Host 重绑定校验、自定义安全头白名单、
//! 内核 peer_addr 真实 IP 判定（不信任伪造转发头）、受控默认目录入队及任务控制、
//! P-256 自签证书链 HTTPS + Secure Cookie，以及 ofdown-cli web 全链路命令。
use ofdown::{
    Command, Phase, SaveOptions, Service, Settings, Snapshot, WebControl, WebOptions, WebStatus,
};
use reqwest::header::{COOKIE, HOST, ORIGIN, SET_COOKIE};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use std::{
    collections::HashSet,
    fs,
    net::{SocketAddr, TcpListener},
    path::PathBuf,
    process::{Command as Process, Stdio},
    sync::{Mutex, OnceLock, mpsc},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn free_port() -> u16 {
    static USED: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();
    let used = USED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = used.lock().unwrap();
    let mut held = Vec::new();
    for _ in 0..64 {
        let l = TcpListener::bind("127.0.0.1:0").expect("分配本地测试空闲端口");
        let port = l.local_addr().unwrap().port();
        if guard.insert(port) {
            return port;
        }
        held.push(l);
    }
    panic!("无法分配不冲突的测试空闲端口");
}

fn wait_for<F>(rx: &mpsc::Receiver<Snapshot>, mut pred: F) -> Snapshot
where
    F: FnMut(&Snapshot) -> bool,
{
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) {
        if let Ok(snap) = rx.recv_timeout(rem)
            && pred(&snap)
        {
            return snap;
        }
    }
    panic!("等待后台状态快照超时");
}

fn start_service(root: PathBuf) -> (Service, mpsc::Receiver<Snapshot>) {
    let (tx, rx) = mpsc::channel();
    let svc = Service::incremental(root, move |s| {
        let _ = tx.send(s);
    })
    .expect("启动服务实例");
    let _ = wait_for(&rx, |s| s.web.is_some());
    (svc, rx)
}

fn der_len(len: usize, out: &mut Vec<u8>) {
    if len < 128 {
        out.push(len as u8);
    } else if len < 256 {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + content.len());
    out.push(tag);
    der_len(content.len(), &mut out);
    out.extend_from_slice(content);
    out
}

fn der_seq(items: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = items.iter().map(|i| i.len()).sum();
    let mut body = Vec::with_capacity(total);
    for item in items {
        body.extend_from_slice(item);
    }
    der_tlv(0x30, &body)
}

fn der_set(items: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = items.iter().map(|i| i.len()).sum();
    let mut body = Vec::with_capacity(total);
    for item in items {
        body.extend_from_slice(item);
    }
    der_tlv(0x31, &body)
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(1 + bytes.len());
    body.push(0x00);
    body.extend_from_slice(bytes);
    der_tlv(0x03, &body)
}

fn der_name(cn: &str) -> Vec<u8> {
    let cn_oid = der_tlv(0x06, &[0x55, 0x04, 0x03]);
    let cn_val = der_tlv(0x0C, cn.as_bytes());
    let attr = der_seq(&[cn_oid, cn_val]);
    der_seq(&[der_set(&[attr])])
}

fn der_ext(oid: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    let mut items = vec![der_tlv(0x06, oid)];
    if critical {
        items.push(der_tlv(0x01, &[0xFF]));
    }
    items.push(der_tlv(0x04, value));
    der_seq(&items)
}

fn b64_pem(label: &str, der: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::with_capacity(der.len().div_ceil(3) * 4);
    for chunk in der.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = *chunk.get(1).unwrap_or(&0) as usize;
        let b2 = *chunk.get(2).unwrap_or(&0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        b64.push(TBL[(n >> 18) & 63] as char);
        b64.push(TBL[(n >> 12) & 63] as char);
        b64.push(if chunk.len() > 1 {
            TBL[(n >> 6) & 63] as char
        } else {
            '='
        });
        b64.push(if chunk.len() > 2 {
            TBL[n & 63] as char
        } else {
            '='
        });
    }
    let mut pem = format!("-----BEGIN {label}-----\n");
    for line in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).unwrap());
        pem.push('\n');
    }
    pem.push_str(&format!("-----END {label}-----\n"));
    pem
}

fn build_cert(
    rng: &SystemRandom,
    issuer: &str,
    subject: &str,
    serial: u8,
    subject_pub: &[u8],
    issuer_key: &EcdsaKeyPair,
    exts: Vec<Vec<u8>>,
) -> Vec<u8> {
    let sig_alg = der_seq(&[der_tlv(
        0x06,
        &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02],
    )]);
    let spki = der_seq(&[
        der_seq(&[
            der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01]),
            der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]),
        ]),
        der_bit_string(subject_pub),
    ]);
    let validity = der_seq(&[
        der_tlv(0x17, b"200101000000Z"),
        der_tlv(0x17, b"350101000000Z"),
    ]);
    let version = der_tlv(0xA0, &der_tlv(0x02, &[0x02]));
    let serial_der = der_tlv(0x02, &[serial]);
    let ext_seq = der_tlv(0xA3, &der_seq(&exts));
    let tbs = der_seq(&[
        version,
        serial_der,
        sig_alg.clone(),
        der_name(issuer),
        validity,
        der_name(subject),
        spki,
        ext_seq,
    ]);
    let sig = issuer_key.sign(rng, &tbs).expect("P-256 证书签名");
    der_seq(&[tbs, sig_alg, der_bit_string(sig.as_ref())])
}

/// 纯离线签发自签 Root CA 与 Leaf 服务器 X.509 v3 PEM 证书链（P-256 + PKCS#8）。
fn generate_test_ca_and_server_pem() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let rng = SystemRandom::new();
    let ca_pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let ca_pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, ca_pkcs8.as_ref(), &rng).unwrap();
    let srv_pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let srv_pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, srv_pkcs8.as_ref(), &rng)
            .unwrap();

    let ca_der = build_cert(
        &rng,
        "OFDown Test CA",
        "OFDown Test CA",
        1,
        ca_pair.public_key().as_ref(),
        &ca_pair,
        vec![
            der_ext(
                &[0x55, 0x1D, 0x13],
                true,
                &der_seq(&[der_tlv(0x01, &[0xFF])]),
            ),
            der_ext(&[0x55, 0x1D, 0x0F], true, &der_tlv(0x03, &[0x01, 0x06])),
        ],
    );
    let srv_der = build_cert(
        &rng,
        "OFDown Test CA",
        "localhost",
        2,
        srv_pair.public_key().as_ref(),
        &ca_pair,
        vec![
            der_ext(&[0x55, 0x1D, 0x13], false, &der_seq(&[])),
            der_ext(&[0x55, 0x1D, 0x0F], true, &der_tlv(0x03, &[0x07, 0x80])),
            der_ext(
                &[0x55, 0x1D, 0x25],
                false,
                &der_seq(&[der_tlv(
                    0x06,
                    &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01],
                )]),
            ),
            der_ext(
                &[0x55, 0x1D, 0x11],
                false,
                &der_seq(&[der_tlv(0x82, b"localhost"), der_tlv(0x87, &[127, 0, 0, 1])]),
            ),
        ],
    );

    let ca_pem = b64_pem("CERTIFICATE", &ca_der);
    let chain_pem = format!("{}{ca_pem}", b64_pem("CERTIFICATE", &srv_der));
    let key_pem = b64_pem("PRIVATE KEY", srv_pkcs8.as_ref());
    (
        ca_pem.into_bytes(),
        chain_pem.into_bytes(),
        key_pem.into_bytes(),
    )
}

fn client_no_proxy() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

fn parse_cookie_kv(raw: &str) -> String {
    raw.split(';').next().unwrap_or("").trim().to_string()
}

#[test]
fn web_lifecycle_password_gate_and_port_release() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    fs::create_dir_all(&root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let port = free_port();
    let (mut svc, rx) = start_service(root.clone());

    let st = rt.block_on(svc.web(WebControl::Status)).unwrap();
    assert!(!st.options.enabled);
    assert!(!st.listening);
    assert!(!st.has_password);

    // 未设置强密码拒绝启用
    let err = rt
        .block_on(svc.web(WebControl::SetEnabled(true)))
        .unwrap_err();
    assert!(err.contains("密码"));

    // 设置密码但保持关闭：仍未监听
    let st = rt
        .block_on(svc.web(WebControl::SetPassword("Str0ng#WebPw!".into())))
        .unwrap();
    assert!(st.has_password);
    assert!(!st.listening);

    // 启用指定端口并真实绑定
    let mut opts = st.options;
    opts.enabled = true;
    opts.port = port;
    let st = rt
        .block_on(svc.web(WebControl::SaveProfile {
            options: Box::new(opts),
            new_password: None,
        }))
        .unwrap();
    assert!(st.listening);
    assert_eq!(st.listen_addr, format!("127.0.0.1:{port}"));
    assert!(TcpListener::bind(format!("127.0.0.1:{port}")).is_err());

    // 停用后应立即释放监听端口
    let st = rt.block_on(svc.web(WebControl::SetEnabled(false))).unwrap();
    assert!(!st.listening);
    let rebound = TcpListener::bind(format!("127.0.0.1:{port}")).expect("停用后端口应立即释放");
    drop(rebound);

    // 再次开启并测试服务 shutdown() 后也应释放端口
    let st = rt.block_on(svc.web(WebControl::SetEnabled(true))).unwrap();
    assert!(st.listening);
    svc.shutdown();
    drop(rx);
    let rebound = TcpListener::bind(format!("127.0.0.1:{port}")).expect("退出后端口应立即释放");
    drop(rebound);

    // 重启后从 SQLite 加密库读取并自动恢复监听
    let (mut svc2, _rx2) = start_service(root);
    let st2 = rt.block_on(svc2.web(WebControl::Status)).unwrap();
    assert!(st2.options.enabled && st2.has_password && st2.listening);
    assert_eq!(st2.listen_addr, format!("127.0.0.1:{port}"));
    svc2.shutdown();
}

#[test]
fn web_security_headers_csrf_host_ban_and_task_control() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let dl_dir = dir.path().join("secret_isolation_downloads");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&dl_dir).unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // 校验覆盖内置安全头会被配置检查直接拒绝
    let bad_opts = WebOptions {
        custom_headers_enabled: true,
        custom_headers: vec!["X-Frame-Options: ALLOWALL".into()],
        ..Default::default()
    };
    assert!(bad_opts.normalized(true).is_err());

    let (mut svc, rx) = start_service(root);
    svc.send(Command::SaveProfile {
        settings: Settings::default(),
        proxy: String::new(),
        discovery: None,
        destinations: Box::new(SaveOptions {
            default_folder: Some(dl_dir.clone()),
            ..Default::default()
        }),
        credentials: Box::default(),
        keep_http_password: true,
        keep_bt_password: true,
    });
    wait_for(&rx, |s| s.saved);

    // 先测白名单和封禁：失败 2 次即触发 429
    let ban_port = free_port();
    let ban_opts = WebOptions {
        enabled: true,
        port: ban_port,
        ban_max_failures: 2,
        ban_minutes: 15,
        custom_headers_enabled: true,
        custom_headers: vec!["X-OFDown-Env: studio".into()],
        server_domains: "nas.local".into(),
        ..Default::default()
    };
    let st = rt
        .block_on(svc.web(WebControl::SaveProfile {
            options: Box::new(ban_opts),
            new_password: Some("Good#Pass99!".into()),
        }))
        .unwrap();
    assert!(st.listening);

    let client = client_no_proxy();
    let base = format!("http://127.0.0.1:{ban_port}");

    rt.block_on(async {
        // 1. 响应安全头、点击劫持与自定义头
        let home = client.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(home.status(), 200);
        assert_eq!(
            home.headers()
                .get("x-frame-options")
                .and_then(|v| v.to_str().ok()),
            Some("DENY")
        );
        let csp = home
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert!(csp.contains("frame-ancestors 'none'"));
        assert_eq!(
            home.headers()
                .get("x-ofdown-env")
                .and_then(|v| v.to_str().ok()),
            Some("studio")
        );

        // 2. Host 防重绑定拦截非法 Host，允许配置的域名 nas.local
        let evil_host = client
            .get(format!("{base}/api/session"))
            .header(HOST, "evil.attacker.example")
            .send()
            .await
            .unwrap();
        assert_eq!(evil_host.status(), 403);
        let domain_ok = client
            .get(format!("{base}/api/session"))
            .header(HOST, "nas.local")
            .send()
            .await
            .unwrap();
        assert_eq!(domain_ok.status(), 200);

        // 3. 未登录查任务返回 401
        let unauth = client
            .get(format!("{base}/api/tasks"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), 401);

        // 4. 首次失败返回 401，第 2 次达到阈值立即返回 429 触发封禁，此后即使正确密码也被拒
        let bad1 = client
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({"username":"admin","password":"wrong-password"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad1.status(), 401);
        let bad2 = client
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({"username":"admin","password":"wrong-password"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad2.status(), 429);
        let banned = client
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({"username":"admin","password":"Good#Pass99!"}))
            .send()
            .await
            .unwrap();
        assert_eq!(banned.status(), 429);
    });

    // 通过调整配置重建服务端清零临时内存封禁，验证正常会话、CSRF 与隔离受控下载
    let work_port = free_port();
    let work_opts = WebOptions {
        enabled: true,
        port: work_port,
        ban_max_failures: 5,
        ..Default::default()
    };
    let st = rt
        .block_on(svc.web(WebControl::SaveProfile {
            options: Box::new(work_opts),
            new_password: None,
        }))
        .unwrap();
    assert!(st.listening);
    let base = format!("http://127.0.0.1:{work_port}");

    // 启动本地 HTTP Mock 文件源（慢速分片响应以便暂停/继续控制）
    let mock_addr: SocketAddr = rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let payload = vec![b'O'; 2 * 1024 * 1024];
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let data = payload.clone();
                tokio::spawn(async move {
                    let mut req = [0u8; 2048];
                    let _ = sock.read(&mut req).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    if sock.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    for chunk in data.chunks(32 * 1024) {
                        if sock.write_all(chunk).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(60)).await;
                    }
                });
            }
        });
        addr
    });

    let job_id = rt.block_on(async {
        let login = client
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({"username":"admin","password":"Good#Pass99!"}))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), 200);
        let set_cookie = login
            .headers()
            .get(SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap()
            .to_string();
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        assert!(!set_cookie.contains("Secure"));
        let cookie_kv = parse_cookie_kv(&set_cookie);
        let login_json: serde_json::Value = login.json().await.unwrap();
        let csrf = login_json["csrf_token"].as_str().unwrap().to_string();

        // 缺少 CSRF 头应返回 403
        let no_csrf = client
            .post(format!("{base}/api/tasks/add"))
            .header(COOKIE, &cookie_kv)
            .json(&serde_json::json!({"url": format!("http://{mock_addr}/report.bin"), "single": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(no_csrf.status(), 403);

        // 恶意跨源 Origin 应返回 403
        let cross_origin = client
            .post(format!("{base}/api/tasks/add"))
            .header(COOKIE, &cookie_kv)
            .header("x-ofdown-csrf", &csrf)
            .header(ORIGIN, "https://evil.example")
            .json(&serde_json::json!({"url": format!("http://{mock_addr}/report.bin"), "single": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(cross_origin.status(), 403);

        // 拒绝网页递交本地 file:// 与本地路径
        let bad_file = client
            .post(format!("{base}/api/tasks/add"))
            .header(COOKIE, &cookie_kv)
            .header("x-ofdown-csrf", &csrf)
            .header(ORIGIN, &base)
            .json(&serde_json::json!({"url": "file:///C:/Windows/win.ini", "single": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_file.status(), 400);

        // 通过受控默认目录添加 HTTP 下载任务
        let added = client
            .post(format!("{base}/api/tasks/add"))
            .header(COOKIE, &cookie_kv)
            .header("x-ofdown-csrf", &csrf)
            .header(ORIGIN, &base)
            .json(&serde_json::json!({"url": format!("http://{mock_addr}/web-pack.bin"), "single": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(added.status(), 200);
        let add_json: serde_json::Value = added.json().await.unwrap();
        let id = add_json["id"].as_str().unwrap().to_string();

        // 查询脱敏任务列表并确认未暴露服务端完整目录绝对路径
        let tasks_resp = client
            .get(format!("{base}/api/tasks?q=web-pack"))
            .header(COOKIE, &cookie_kv)
            .send()
            .await
            .unwrap();
        assert_eq!(tasks_resp.status(), 200);
        let body_text = tasks_resp.text().await.unwrap();
        assert!(body_text.contains("web-pack.bin"));
        assert!(!body_text.contains("secret_isolation_downloads"));

        // 执行暂停操作
        let paused = client
            .post(format!("{base}/api/tasks/{id}/pause"))
            .header(COOKIE, &cookie_kv)
            .header("x-ofdown-csrf", &csrf)
            .header(ORIGIN, &base)
            .send()
            .await
            .unwrap();
        assert_eq!(paused.status(), 200);
        id
    });

    let snap = wait_for(&rx, |s| {
        s.jobs
            .iter()
            .find(|j| j.id == job_id)
            .is_some_and(|j| j.phase == Phase::Paused)
    });
    let job = snap.jobs.iter().find(|j| j.id == job_id).unwrap();
    assert_eq!(job.folder, dl_dir);
    svc.shutdown();
}

#[test]
fn web_bypass_trusts_kernel_peer_ip_never_spoofed_headers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    fs::create_dir_all(&root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let port = free_port();
    let (mut svc, _rx) = start_service(root);
    let client = client_no_proxy();
    let base = format!("http://127.0.0.1:{port}");

    // 先仅开放 10.0.0.0/8 子网免密（不含 127.0.0.1），并校验伪造代理头无效
    let opts = WebOptions {
        enabled: true,
        port,
        bypass_localhost: false,
        bypass_subnet_auth: true,
        auth_subnet_whitelist: vec!["10.0.0.0/8".into()],
        ..Default::default()
    };
    rt.block_on(svc.web(WebControl::SaveProfile {
        options: Box::new(opts.clone()),
        new_password: Some("Bypass#Check88!".into()),
    }))
    .unwrap();

    rt.block_on(async {
        let spoofed = client
            .get(format!("{base}/api/tasks"))
            .header("x-forwarded-for", "10.1.2.3")
            .header("x-real-ip", "10.1.2.3")
            .send()
            .await
            .unwrap();
        assert_eq!(spoofed.status(), 401);
    });

    // 显式开启真实本机回环免密
    let mut local_opts = opts;
    local_opts.bypass_localhost = true;
    local_opts.bypass_subnet_auth = false;
    rt.block_on(svc.web(WebControl::SaveProfile {
        options: Box::new(local_opts),
        new_password: None,
    }))
    .unwrap();

    rt.block_on(async {
        let sess = client
            .get(format!("{base}/api/session"))
            .send()
            .await
            .unwrap();
        assert_eq!(sess.status(), 200);
        let bypass_cookie = parse_cookie_kv(
            sess.headers()
                .get(SET_COOKIE)
                .and_then(|v| v.to_str().ok())
                .unwrap(),
        );
        let sess_json: serde_json::Value = sess.json().await.unwrap();
        assert_eq!(sess_json["auth_bypass"], true);
        let csrf = sess_json["csrf_token"].as_str().unwrap().to_string();

        let tasks = client
            .get(format!("{base}/api/tasks"))
            .header(COOKIE, &bypass_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(tasks.status(), 200);

        // 免密写入同样强制校验 CSRF 令牌
        let no_csrf = client
            .post(format!("{base}/api/tasks/add"))
            .header(COOKIE, &bypass_cookie)
            .header(ORIGIN, &base)
            .json(&serde_json::json!({"url": "https://example.org/test.bin", "single": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(no_csrf.status(), 403);

        let with_csrf = client
            .post(format!("{base}/api/tasks/add"))
            .header(COOKIE, &bypass_cookie)
            .header("x-ofdown-csrf", &csrf)
            .header(ORIGIN, &base)
            .json(&serde_json::json!({"url": "https://example.org/test.bin", "single": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(with_csrf.status(), 200);
    });

    svc.shutdown();
}

#[test]
fn web_https_pem_chain_and_secure_cookie() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    fs::create_dir_all(&root).unwrap();
    let (ca_pem, chain_pem, key_pem) = generate_test_ca_and_server_pem();
    let cert_path = dir.path().join("server-chain.pem");
    let key_path = dir.path().join("server-key.pem");
    fs::write(&cert_path, chain_pem).unwrap();
    fs::write(&key_path, key_pem).unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let port = free_port();
    let (mut svc, _rx) = start_service(root);

    let opts = WebOptions {
        enabled: true,
        port,
        https: true,
        cert_path: Some(cert_path),
        key_path: Some(key_path),
        secure_cookie: true,
        ..Default::default()
    };
    let st = rt
        .block_on(svc.web(WebControl::SaveProfile {
            options: Box::new(opts),
            new_password: Some("Tls#Secret123!".into()),
        }))
        .unwrap();
    assert!(st.listening && st.scheme == "https");

    let ca_cert = reqwest::Certificate::from_pem(&ca_pem).unwrap();
    let https_client = reqwest::Client::builder()
        .no_proxy()
        .tls_backend_rustls()
        .tls_certs_only([ca_cert])
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let base = format!("https://127.0.0.1:{port}");
    rt.block_on(async {
        let login = https_client
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({"username":"admin","password":"Tls#Secret123!"}))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), 200);
        let set_cookie = login
            .headers()
            .get(SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap()
            .to_string();
        assert!(set_cookie.contains("Secure"));
        assert!(set_cookie.contains("HttpOnly"));
        let cookie_kv = parse_cookie_kv(&set_cookie);

        let tasks = https_client
            .get(format!("{base}/api/tasks"))
            .header(COOKIE, &cookie_kv)
            .send()
            .await
            .unwrap();
        assert_eq!(tasks.status(), 200);
    });

    svc.shutdown();
}

#[test]
fn cli_web_commands_enforces_security_and_persists_json() {
    let cli = env!("CARGO_BIN_EXE_ofdown-cli");
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();

    let run = |args: &[&str], stdin_data: Option<&str>| -> std::process::Output {
        let mut cmd = Process::new(cli);
        cmd.env("OFDOWN_HOME", &home).args(args);
        if stdin_data.is_some() {
            cmd.stdin(Stdio::piped());
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        if let Some(data) = stdin_data {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(data.as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    };

    // 1. 初始状态未开启、无密码
    let out = run(&["--json", "web", "status"], None);
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let st: WebStatus = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!st.options.enabled && !st.has_password);

    // 2. 未设密码直接启用必须返回错误
    let fail = run(&["--json", "web", "enable"], None);
    assert!(!fail.status.success());

    // 3. 通过标准输入写入强密码，绝不回显在 JSON 中
    let pw_out = run(
        &["--json", "web", "set-password", "-"],
        Some("Cli#Web888!\n"),
    );
    assert!(
        pw_out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&pw_out.stderr)
    );
    let pw_text = String::from_utf8(pw_out.stdout.clone()).unwrap();
    assert!(!pw_text.contains("Cli#Web888!"));
    let st: WebStatus = serde_json::from_slice(&pw_out.stdout).unwrap();
    assert!(st.has_password);

    // 4. 配置参数并开启，再次 status 验证持久化与真实绑定验证通过
    let port = free_port();
    let port_str = port.to_string();
    let cfg_out = run(
        &[
            "--json",
            "web",
            "config",
            "--port",
            &port_str,
            "--bypass-localhost",
            "false",
            "--clickjacking",
            "true",
            "--csrf",
            "true",
            "--custom-headers-enabled",
            "true",
            "--custom-header",
            "X-OFDown-Cli: ok",
            "--enable",
            "true",
        ],
        None,
    );
    assert!(
        cfg_out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&cfg_out.stderr)
    );
    let st: WebStatus = serde_json::from_slice(&cfg_out.stdout).unwrap();
    assert!(st.options.enabled);
    assert_eq!(st.options.port, port);
    assert_eq!(st.options.custom_headers, vec!["x-ofdown-cli: ok"]);

    let st2_out = run(&["--json", "web", "status"], None);
    assert!(st2_out.status.success());
    let st2: WebStatus = serde_json::from_slice(&st2_out.stdout).unwrap();
    assert!(st2.options.enabled && st2.has_password && st2.options.port == port);
}

#[test]
fn web_ui_preserves_csrf_header_and_serve_queries_sqlite_history_across_pages() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    fs::create_dir_all(&root).unwrap();
    let dl_dir = dir.path().join("dl");
    fs::create_dir_all(&dl_dir).unwrap();

    // 预置 105 条已完成历史记录（覆盖超过单页 100 条的分页与跨页搜索）
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let port = free_port();
    let mut svc = Service::serve(root.clone()).unwrap();
    rt.block_on(svc.web(WebControl::SetPassword("Hist#Pass99!".into())))
        .unwrap();
    let mut opts = WebOptions {
        enabled: true,
        port,
        ..Default::default()
    };
    opts.csrf_protection = true;
    rt.block_on(svc.web(WebControl::SaveProfile {
        options: Box::new(opts),
        new_password: None,
    }))
    .unwrap();
    svc.shutdown();

    let conn = rusqlite::Connection::open(root.join("tasks.sqlite3")).unwrap();
    for i in 0..105 {
        let mut job = ofdown::Job::create(
            &format!("http://127.0.0.1:9/item-{i}.bin"),
            &format!("history-file-{i:03}.bin"),
            &dl_dir,
            "",
        )
        .unwrap();
        job.phase = Phase::Done;
        job.completed_at = Some(1_700_000_000 + i);
        let data = serde_json::to_string(&job).unwrap();
        let name_key = job.name.to_lowercase();
        conn.execute(
            "INSERT INTO tasks(id,data,name_key,kind) VALUES(?1,?2,?3,?4)",
            rusqlite::params![job.id, data, name_key, ofdown::category(&job.name)],
        )
        .unwrap();
    }
    drop(conn);

    // 使用无界面 serve 模式启动，验证 Web 历史直接查询 SQLite 而非空内存列表
    let mut serve = Service::serve(root).unwrap();
    let client = client_no_proxy();
    let base = format!("http://127.0.0.1:{port}");
    rt.block_on(async {
        let html = client
            .get(&base)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            html.contains(r#"Object.assign({ credentials: "same-origin" }, opts, { headers })"#),
            "Web 前端 fetch 选项合并不得覆盖 X-OFDown-CSRF 请求头"
        );
        let login = client
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({"username":"admin","password":"Hist#Pass99!"}))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), 200);
        let cookie_kv = parse_cookie_kv(login.headers().get(SET_COOKIE).unwrap().to_str().unwrap());
        let csrf = login.json::<serde_json::Value>().await.unwrap()["csrf_token"]
            .as_str()
            .unwrap()
            .to_string();

        let p0: serde_json::Value = client
            .get(format!("{base}/api/tasks?group=4&page=0"))
            .header(COOKIE, &cookie_kv)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(p0["history_total"], 105);
        assert_eq!(p0["pages"], 2);
        assert_eq!(p0["tasks"].as_array().unwrap().len(), 100);

        let p1: serde_json::Value = client
            .get(format!("{base}/api/tasks?group=4&page=1"))
            .header(COOKIE, &cookie_kv)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(p1["tasks"].as_array().unwrap().len(), 5);

        let found: serde_json::Value = client
            .get(format!(
                "{base}/api/tasks?group=4&page=0&q=history-file-001"
            ))
            .header(COOKIE, &cookie_kv)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(found["tasks"].as_array().unwrap().len(), 1);
        let del_id = found["tasks"][0]["id"].as_str().unwrap().to_string();

        let removed = client
            .post(format!("{base}/api/tasks/{del_id}/remove"))
            .header(COOKIE, &cookie_kv)
            .header("x-ofdown-csrf", &csrf)
            .header(ORIGIN, &base)
            .send()
            .await
            .unwrap();
        assert_eq!(removed.status(), 200);
        let after: serde_json::Value = client
            .get(format!("{base}/api/tasks?group=4&page=0"))
            .header(COOKIE, &cookie_kv)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(after["history_total"], 104);
    });
    serve.shutdown();
}
