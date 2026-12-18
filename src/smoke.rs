//! Optional automated native UI smoke test. Never enabled in regular builds.
use super::*;
#[cfg(feature = "bt")]
mod seeder;

#[cfg(feature = "bt")]
fn local_feed() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/list", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for data in [
            "https://tracker.example.org/announce\nudp://tracker.example.org:6969/announce\n",
            "<html>temporary error</html>",
        ] {
            let (mut s, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = s.read(&mut request);
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                data.len()
            )
            .unwrap();
        }
    });
    url
}

#[cfg(feature = "bt")]
fn local_rss() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}/rss.xml");
    std::thread::spawn(move || {
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><rss version=\"2.0\"><channel><title>Local</title>\
            <item><title>[OFDown] Galaxy.S01E01.1080p.WEB.mp4</title><enclosure url=\"http://127.0.0.1:{port}/ep01.mp4\" type=\"video/mp4\" /></item>\
            <item><title>[OFDown] Galaxy.S01E01.1080p.REPACK.mp4</title><enclosure url=\"http://127.0.0.1:{port}/ep01-repack.mp4\" type=\"video/mp4\" /></item>\
            <item><title>[OFDown] Galaxy.S01E02.720p.CAM.mkv</title><enclosure url=\"http://127.0.0.1:{port}/ep02.mkv\" type=\"video/x-matroska\" /></item>\
            </channel></rss>"
        );
        if let Ok((mut s, _)) = listener.accept() {
            let mut request = [0u8; 4096];
            let _ = s.read(&mut request);
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}
use slint::ComponentHandle;
use std::{path::PathBuf, time::Duration};

const BROWSER_URL: &str = "https://example.org/download/annual-report.pdf?edition=4";
fn handoff(result: std::sync::mpsc::Sender<String>) {
    std::thread::spawn(move || {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let host = std::env::current_exe()
            .unwrap()
            .with_file_name(format!("ofdown-host{}", std::env::consts::EXE_SUFFIX));
        let mut cmd = Command::new(host);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x08000000);
        let mut proc = cmd
            .arg(ofdown::bridge::ORIGIN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let body = serde_json::json!({"url": BROWSER_URL}).to_string();
        let mut input = proc.stdin.take().unwrap();
        input.write_all(&(body.len() as u32).to_le_bytes()).unwrap();
        input.write_all(body.as_bytes()).unwrap();
        drop(input);
        let reply = proc.wait_with_output().unwrap().stdout;
        let json: serde_json::Value = serde_json::from_slice(&reply[4..]).unwrap();
        result
            .send(json["status"].as_str().unwrap().to_string())
            .unwrap();
    });
}
pub fn start(ui: &App) {
    let Some(folder) = std::env::var_os("OFDOWN_SMOKE_DIR").map(PathBuf::from) else {
        return;
    };
    assert_eq!(
        std::env::var_os("OFDOWN_HOME").map(PathBuf::from),
        Some(folder.join("db"))
    );
    let mut step = 0;
    #[cfg(feature = "bt")]
    let mut peer = None;
    let (tx, rx) = std::sync::mpsc::channel();
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    let start = std::time::Instant::now();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(400),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let shot = |name: &str| {
                let frame = ui.window().take_snapshot().unwrap();
                let f = std::fs::File::create(folder.join(format!("{name}.png"))).unwrap();
                let mut encoder = png::Encoder::new(f, frame.width(), frame.height());
                encoder.set_color(png::ColorType::Rgba);
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(frame.as_bytes())
                    .unwrap();
            };
            let j = ui.get_current();
            let pointer = |x, y, right: bool| {
                use slint::{
                    LogicalPosition,
                    platform::{PointerEventButton, WindowEvent},
                };
                let position = LogicalPosition::new(x, y);
                let button = if right {
                    PointerEventButton::Right
                } else {
                    PointerEventButton::Left
                };
                for ev in [
                    WindowEvent::PointerMoved { position },
                    WindowEvent::PointerPressed { position, button },
                    WindowEvent::PointerReleased { position, button },
                ] {
                    ui.window().dispatch_event(ev);
                }
            };
            let click = |x, y| pointer(x, y, false);
            if start.elapsed().as_secs() > 75 || j.group == 3 {
                shot("error");
                let _ = slint::quit_event_loop();
                return;
            }
            match step {
                0 => {
                    shot("empty");
                    ui.set_folder(folder.to_string_lossy().as_ref().into());
                    click(90., 586.);
                }
                1 => {
                    shot("form");
                    click(817., 167.);
                    assert!(ui.get_single());
                    click(730., 167.);
                    assert!(!ui.get_single());
                    ui.set_task_ranges("33".into());
                    ui.invoke_execute("submit".into(), "".into());
                    assert!(!ui.get_busy() && ui.get_warning().contains("2–32"));
                    ui.set_task_ranges("2".into());
                    ui.set_warning("".into());
                    shot("http-lanes");
                    click(775., 573.);
                }
                2 if j.ratio > 0.15 && j.transfer.contains("智能分段") => {
                    shot("active");
                    click(878., 218.);
                }
                3 if j.group == 2 => {
                    click(1058., 35.);
                }
                4 => {
                    assert!(ui.get_dark());
                    shot("paused");
                    click(1140., 108.);
                }
                5 if j.manual => {
                    click(1140., 108.);
                }
                6 if !j.manual => {
                    click(1070., 606.);
                }
                7 if j.group == 4 => {
                    shot("done");
                    pointer(380., 212., true);
                    assert_eq!(ui.get_modal(), 6);
                    step = 70;
                    return;
                }
                70 => {
                    shot("done-menu");
                    click(680., 155.);
                    assert_eq!(ui.get_modal(), 0);
                    click(1058., 35.);
                    click(91., 337.);
                    ui.window().set_size(slint::LogicalSize::new(900., 560.));
                    step = 8;
                    return;
                }
                8 => {
                    assert_eq!(ui.get_selected_filter(), 4);
                    shot("compact");
                    click(770., 494.);
                }
                9 => {
                    assert_eq!(ui.get_modal(), 2);
                    shot("remove");
                    click(600., 351.);
                }
                10 if j.key.is_empty() => {
                    assert!(folder.join("OFDown-Sample.bin").is_file());
                    shot("removed");
                    ui.window().set_size(slint::LogicalSize::new(1230., 744.));
                }
                11 => {
                    click(683., 35.);
                    assert_eq!(ui.get_modal(), 3);
                    assert_eq!(ui.get_range_limit(), "4");
                    ui.set_speed_limit("".into());
                    ui.set_range_limit("".into());
                    ui.set_slots("".into());
                    ui.set_retries("".into());
                    for (x, y, value) in [(410., 244., "1024"), (810., 244., "8"), (410., 322., "2"), (810., 322., "2")] {
                        use slint::platform::WindowEvent;
                        click(x, y);
                        for ch in value.chars() {
                            ui.window().dispatch_event(WindowEvent::KeyPressed { text: ch.to_string().into() });
                            ui.window().dispatch_event(WindowEvent::KeyReleased { text: ch.to_string().into() });
                        }
                    }
                    assert_eq!(ui.get_speed_limit(), "1024");
                    assert_eq!(ui.get_slots(), "2");
                    assert_eq!(ui.get_retries(), "2");
                    assert_eq!(ui.get_range_limit(), "8");
                    ui.set_range_limit("33".into());
                    ui.invoke_execute("save".into(), "".into());
                    assert!(!ui.get_busy() && ui.get_warning().contains("32"));
                    ui.set_range_limit("8".into());
                    ui.set_warning("".into());
                    assert!(!ui.get_categorize() && ui.get_notify() && !ui.get_reveal());
                    click(815., 392.);
                    click(815., 434.);
                    click(815., 476.);
                    assert!(ui.get_categorize() && !ui.get_notify() && ui.get_reveal());
                    click(815., 476.);
                    click(815., 434.);
                    assert!(ui.get_notify() && !ui.get_reveal());
                }
                12 => {
                    shot("settings");
                    click(775., 573.);
                }
                13 if ui.get_modal() == 0 => {
                    assert!(ui.get_global_caption().contains("1024"));
                    click(753., 35.);
                    assert_eq!(ui.get_modal(), 4);
                    ui.set_batch_text("https://example.org/a.zip\ninvalid".into());
                    click(775., 573.);
                }
                14 if !ui.get_busy() => {
                    assert!(ui.get_warning().contains("第 2 行"));
                    shot("bad-batch");
                    let url = ofdown::sample::URL;
                    ui.set_batch_text(format!("{url}\n{url}#duplicate").into());
                    ui.invoke_execute("count".into(), "".into());
                }
                15 => {
                    shot("batch");
                    click(775., 573.);
                }
                16 if ui.get_modal() == 0 && j.group == 1 => {
                    assert!(j.place.ends_with("其他"));
                    pointer(380., 212., true);
                    assert_eq!(ui.get_modal(), 6);
                }
                17 => {
                    shot("menu");
                    click(460., 322.);
                    assert_eq!(ui.get_modal(), 5);
                    ui.set_speed_limit("512".into());
                }
                18 => {
                    shot("limit");
                    click(775., 479.);
                }
                19 if j.limit.contains("512") => {
                    shot("capped");
                    click(878., 218.);
                }
                20 if j.group == 2 => {
                    click(1058., 35.);
                    click(753., 35.);
                    let list = (1..=100)
                        .map(|i| format!("https://example.org/assets/part-{i:03}.zip"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    ui.set_batch_text(list.into());
                    ui.invoke_execute("count".into(), "".into());
                }
                21 => {
                    assert!(ui.get_warning().contains("100"));
                    shot("long-batch");
                    ui.window()
                        .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                            position: slint::LogicalPosition::new(528., 284.),
                            delta_x: 0.,
                            delta_y: -1800.,
                        });
                }
                22 => {
                    shot("scroll");
                    click(636., 573.);
                    assert_eq!(ui.get_modal(), 0);
                    ui.invoke_execute("paste-test".into(), "说明：[报告](https://example.org/a.pdf)；图片 https://example.org/b.png\nhttps://example.org/a.pdf#page=3".into());
                    assert_eq!(ui.get_modal(), 4);
                    assert_eq!(ui.get_batch_text().lines().count(), 2);
                    assert!(ui.get_warning().contains("去重 1"));
                    handoff(tx.clone());
                }
                23 => {
                    let Ok(status) = rx.try_recv() else { return; };
                    assert_eq!(status, "busy");
                    assert_eq!(ui.get_modal(), 4);
                    assert!(ui.get_batch_text().contains("a.pdf"));
                    shot("paste");
                    click(636., 573.);
                    click(1058., 35.);
                    handoff(tx.clone());
                }
                24 => {
                    let Ok(status) = rx.try_recv() else { return; };
                    assert_eq!(status, "accepted");
                    assert_eq!(ui.get_modal(), 1);
                    assert_eq!(ui.get_url(), BROWSER_URL);
                    assert_eq!(ui.get_filename(), "annual-report.pdf");
                    assert!(ui.get_warning().contains("来自浏览器"));
                    assert!(ui.get_categorize());
                    shot("browser");
                    click(636., 573.);
                    assert_eq!(ui.get_modal(), 0);
                    assert_eq!(ui.get_current().group, 2);
                    click(683.,35.);
                    assert_eq!(ui.get_modal(),3);
                    assert_eq!(ui.get_range_limit(),"8");
                    click(608.,165.);
                    assert_eq!(ui.get_section(),1);
                    click(773.,254.);
                    assert_eq!(ui.get_proxy_mode(),2);
                    ui.set_proxy("http://127.0.0.1:8080".into());
                }
                25=>{
                    shot("proxy");
                    ui.set_proxy("http://127.0.0.1/invalid".into());
                    click(775.,573.);
                }
                26 if !ui.get_busy()=>{
                    assert!(ui.get_warning().contains("代理"));
                    click(608.,255.);
                    assert_eq!(ui.get_proxy_mode(),1);
                    click(775.,573.);
                }
                27 if ui.get_modal()==0=>{
                    ui.invoke_execute("paste-test".into(),"magnet:?xt=urn:btih:0011223344556677889900112233445566778899&dn=Example.zip".into());
                    assert_eq!(ui.get_protocol(),"磁力链接");
                    assert_eq!(ui.get_filename(),"Example.zip");
                    assert!(ui.get_source_hint().contains("IP"));
                }
                28=>{
                    shot("magnet");
                    click(636.,573.);
                    click(753.,35.);
                    assert_eq!(ui.get_modal(),4);
                    ui.set_batch_text("https://example.org/Annual-Report.pdf\nftp://example.org/Music.flac\nhttps://example.org/Film.m3u8\nmagnet:?xt=urn:btih:0011223344556677889900112233445566778899&dn=Archive.zip".into());
                    ui.invoke_execute("count".into(),"".into());
                    click(436.,574.);
                    assert!(ui.get_scheduled());
                }
                29=>{
                    shot("schedule");
                    let future=ui.get_start_time();
                    ui.set_start_time("2020-01-01 12:00".into());
                    click(775.,573.);
                    assert!(!ui.get_busy() && ui.get_warning().contains("未来"));
                    ui.set_start_time(future);
                    click(775.,573.);
                }
                30 if ui.get_modal()==0 && j.state=="定时等待"=>{
                    assert_eq!(ui.get_pause_count(),4);
                    assert_eq!(ui.get_resume_count(),1);
                    shot("protocols");
                    let before=j.key;
                    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed{text:slint::platform::Key::DownArrow.into()});
                    ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased{text:slint::platform::Key::DownArrow.into()});
                    assert_ne!(before,ui.get_current().key);
                    click(663.,111.);
                    assert_eq!(ui.get_modal(),7);
                }
                31=>{
                    shot("categories");
                    click(682.,237.);
                    assert_eq!(ui.get_kind(),"视频");
                    assert_eq!(ui.get_pause_count(),1);
                    assert_eq!(ui.get_current().transfer,"HLS");
                    click(760.,113.);
                    assert_eq!(ui.get_modal(),8);
                }
                32=>{
                    shot("bulk");
                    click(738.,191.);
                    assert_eq!(ui.get_modal(),2);
                    assert!(ui.get_confirm_body().contains("1 项"));
                    click(773.,445.);
                    assert_eq!(ui.get_modal(),0);
                }
                33 if j.group==2=>{
                    assert_eq!(j.name,"Film.ts");
                    assert_eq!(ui.get_resume_count(),1);
                    ui.set_kind("".into());
                    ui.invoke_execute("filter".into(),"".into());
                    assert_eq!(ui.get_pause_count(),3);
                    assert_eq!(ui.get_resume_count(),2);
                    click(1058.,35.);
                }
                34=>{
                    shot("mixed-dark");
                    click(92.,33.);
                    assert_eq!(ui.get_modal(),9);
                }
                35=>{
                    shot("about");
                    click(775.,573.);
                    assert_eq!(ui.get_modal(),0);
                    if !cfg!(feature="bt"){let _=slint::quit_event_loop();return;}
                    click(683.,35.);
                    click(713.,165.);
                    assert_eq!(ui.get_section(),2);
                    assert_eq!(ui.get_dht_mode(),0);
                    assert!(!ui.get_local_peers() && !ui.get_subscribe());
                    ui.set_manual_trackers("udp://invalid.example".into());
                    click(775.,573.);
                    assert!(ui.get_warning().contains("第 1 行") && !ui.get_busy());
                    click(801.,215.);
                    click(812.,294.);
                    assert_eq!(ui.get_dht_mode(),2);
                    assert!(ui.get_local_peers());
                    ui.set_manual_trackers("udp://tracker.example.org:6969/announce\nhttps://bt.example.org/announce".into());
                }
                #[cfg(feature="bt")]
                36=>{
                    shot("bt-settings");
                    click(799.,165.);
                    assert_eq!(ui.get_section(),3);
                    click(812.,214.);
                    assert!(ui.get_subscribe());
                    ui.set_feed_url(local_feed().into());
                    ui.invoke_execute("feed-edit".into(),"".into());
                    click(799.,296.);
                    assert!(ui.get_refreshing());
                }
                #[cfg(feature="bt")]
                37 if !ui.get_refreshing()=>{
                    assert!(ui.get_feed_info().contains("2 条"));
                    assert_eq!(ui.get_feed_cache().lines().count(),2);
                    shot("bt-subscription");
                    click(799.,296.);
                }
                #[cfg(feature="bt")]
                38 if !ui.get_refreshing()=>{
                    assert!(ui.get_warning().contains("第 1 行"));
                    assert_eq!(ui.get_feed_cache().lines().count(),2);
                    shot("bt-fallback");
                    click(775.,573.);
                }
                #[cfg(feature="bt")]
                39 if ui.get_modal()==0=>{
                    click(683.,35.);
                    assert!(ui.get_subscribe() && ui.get_local_peers());
                    assert_eq!(ui.get_dht_mode(),2);
                    assert_eq!(ui.get_manual_trackers().lines().count(),2);
                    assert_eq!(ui.get_feed_cache().lines().count(),2);
                    // Leave no DNS, tracker or multicast activity enabled on the test job.
                    ui.set_manual_trackers("".into());
                    ui.set_subscribe(false);
                    ui.set_local_peers(false);
                    ui.set_categorize(false);
                    ui.set_notify(false);
                    click(775.,573.);
                }
                #[cfg(feature="bt")]
                40 if ui.get_modal()==0=>{
                    let (seeder,magnet)=seeder::interrupted(&folder);
                    peer=Some(seeder);
                    ui.invoke_execute("paste-test".into(),magnet.into());
                    assert!(!ui.get_public_magnet());
                    click(812.,482.);
                    assert!(ui.get_public_magnet());
                    ui.invoke_execute("guess".into(),"".into());
                    assert!(!ui.get_public_magnet());
                    ui.set_folder(folder.to_string_lossy().as_ref().into());
                    click(775.,573.);
                }
                #[cfg(feature="bt")]
                41 if ui.get_modal()==0 && !j.peers.is_empty() && !j.speed.is_empty()=>{
                    assert!(peer.is_some());
                    click(1085.,417.);
                    assert_eq!(ui.get_modal(),10);
                }
                #[cfg(feature="bt")]
                41 if ui.get_modal()==11=>{
                    if ui.get_torrent_ready() {
                        use slint::Model;
                        assert_eq!(ui.get_torrent_rows().row_count(),1);
                        ui.invoke_execute("torrent-start".into(), "".into());
                    }
                    return;
                }
                #[cfg(feature="bt")]
                42 if ui.get_bt_diagnosis().contains("等待数据") && j.speed.is_empty()=>{
                    assert!(ui.get_bt_counts().contains("1 已连接"));
                    assert!(ui.get_bt_sources().contains("DHT 关"));
                    shot("bt-waiting");
                }
                #[cfg(feature="bt")]
                43 if ui.get_bt_diagnosis().contains("正在接收") && ui.get_trend_count()>=7=>{
                    shot("bt-active");
                    click(775.,573.);
                    assert_eq!(ui.get_modal(),0);
                }
                #[cfg(feature="bt")]
                44 if j.group==4=>{
                    assert!(j.peers.is_empty());
                    assert_eq!(ui.get_trend_count(),0);
                    assert_eq!(std::fs::read(folder.join("Transfer-Sample.bin")).unwrap(),vec![49u8;4*1024*1024-137]);
                    drop(peer.take());
                    use slint::Model;
                    let scheduled=ui.get_rows().iter().find(|row|row.name=="Archive.zip").unwrap();
                    assert_eq!(scheduled.state,"定时等待");
                    ui.invoke_execute("act".into(),scheduled.key);
                }
                #[cfg(feature="bt")]
                45 if j.change_magnet && j.group==2=>{
                    assert!(!j.public_magnet);
                    click(1140.,108.);
                    assert_eq!(ui.get_modal(),2);
                    shot("bt-consent");
                    click(775.,445.);
                }
                #[cfg(feature="bt")]
                46 if j.public_magnet && j.group==2=>{
                    click(1140.,108.);
                }
                #[cfg(feature="bt")]
                47 if !j.public_magnet && j.group==2=>{
                    use std::fs;
                    let sample = folder.join("film-fixture");
                    fs::create_dir_all(sample.join("subtitles")).unwrap();
                    fs::write(sample.join("Local-Movie.mkv"), vec![84; 1_200_000]).unwrap();
                    fs::write(sample.join("Extras.bin"), vec![58; 312_000]).unwrap();
                    fs::write(sample.join("subtitles/中文.srt"), b"OFDown local subtitle test").unwrap();
                    let torrent = folder.join("Local-Movie.torrent");
                    let seeder = seeder::Seeder::new(&folder);
                    seeder.share(&sample, &torrent, 64 * 1024, Vec::new());
                    peer=Some(seeder);
                    ui.invoke_execute("new".into(), "".into());
                    ui.set_url(torrent.to_string_lossy().as_ref().into());
                    ui.invoke_execute("guess".into(), "".into());
                    ui.set_filename("仅下载字幕".into());
                    ui.invoke_execute("submit".into(),"".into());
                }
                #[cfg(feature="bt")]
                48 if ui.get_modal()==11 && ui.get_torrent_ready()=>{
                    use slint::Model;
                    assert_eq!(ui.get_torrent_rows().row_count(),3);
                    ui.invoke_execute("torrent-none".into(),"".into());
                    assert!(!ui.get_torrent_ready());
                    let subtitles=ui.get_torrent_rows().iter().find(|row|row.folder).unwrap();
                    ui.invoke_execute("torrent-folder".into(),subtitles.key);
                    let subtitle=ui.get_torrent_rows().row_data(0).unwrap();
                    assert_eq!(subtitle.name,"中文.srt");
                    ui.invoke_execute("torrent-file".into(),subtitle.key);
                    assert!(ui.get_torrent_ready());
                    ui.invoke_execute("torrent-parent".into(),"".into());
                    ui.set_torrent_query(".srt".into());
                    ui.invoke_execute("torrent-filter".into(),"".into());
                    let filtered=ui.get_torrent_rows().row_data(0).unwrap();
                    assert_eq!(ui.get_torrent_rows().row_count(),1);
                    assert!(filtered.name.ends_with("/中文.srt") && filtered.checked);
                    shot("bt-file-selection");
                    ui.invoke_execute("torrent-add".into(),"".into());
                }
                #[cfg(feature="bt")]
                49 if ui.get_modal()==0 && j.name=="仅下载字幕" && j.group==2=>{
                    assert!(peer.is_some());
                    assert!(!folder.join("仅下载字幕").exists());
                    shot("bt-file-paused");
                    click(682.,35.);
                    assert_eq!(ui.get_modal(),3);
                    click(678.,522.);
                    assert_eq!(ui.get_section(),4);
                    ui.set_bt_slots("1".into());
                    ui.set_probe_slots("0".into());
                    ui.invoke_execute("save".into(),"".into());
                    assert!(!ui.get_busy() && ui.get_warning().contains("磁链探测"));
                    ui.set_probe_slots("1".into());
                    ui.set_warning("".into());
                    ui.set_yield_slow(true);
                    shot("bt-queue");
                    click(655.,573.);
                    assert_eq!(ui.get_section(),0);
                    click(795.,522.);
                    assert_eq!(ui.get_section(),5);
                    ui.set_rate_mode(2);
                    ui.set_rate_from("10:00".into());
                    ui.set_rate_until("10:00".into());
                    ui.invoke_execute("save".into(),"".into());
                    assert!(!ui.get_busy() && ui.get_warning().contains("开始与结束"));
                    ui.set_rate_from("23:00".into());
                    ui.set_rate_until("07:00".into());
                    ui.set_warning("".into());
                    shot("rate-plan");
                    ui.set_rate_mode(1);
                    ui.set_alternate_kib("128".into());
                    ui.invoke_execute("save".into(),"".into());
                }
                #[cfg(feature="bt")]
                50 if ui.get_modal()==0=>{
                    assert_eq!(ui.get_global_caption(),"备用 128 KiB/s");
                    click(682.,35.);
                    assert!(ui.get_yield_slow());
                    assert_eq!(ui.get_bt_slots(),"1");
                    assert_eq!(ui.get_probe_slots(),"1");
                    assert_eq!(ui.get_rate_from(),"23:00");
                    assert_eq!(ui.get_rate_until(),"07:00");
                    assert_eq!(ui.get_rate_mode(),1);
                    ui.set_section(6);
                    ui.set_recent_limit("21".into());
                    ui.invoke_execute("save".into(),"".into());
                    assert!(!ui.get_busy() && ui.get_warning().contains("0–20"));
                    let dir = folder.join("默认保存");
                    std::fs::create_dir(&dir).unwrap();
                    ui.set_default_folder(dir.to_string_lossy().as_ref().into());
                    ui.set_archive_group("资料".into());
                    ui.set_recent_limit("3".into());
                    ui.set_categorize(true);
                    ui.set_warning("".into());
                    shot("save-folders");
                    ui.set_section(7);
                    ui.set_double_reveal(true);
                    ui.set_double_pause(true);
                    shot("desktop-behavior");
                    if cfg!(windows) {
                        ui.invoke_execute("system-status".into(),"".into());
                        ui.set_warning("".into());
                        ui.set_section(8);
                        shot("desktop-system");
                    }
                    ui.invoke_execute("save".into(),"".into());
                }
                #[cfg(feature="bt")]
                51 if ui.get_modal()==0=>{
                    ui.invoke_execute("new".into(),"".into());
                    assert_eq!(PathBuf::from(ui.get_folder().as_str()),folder.join("默认保存"));
                    assert_eq!(ui.get_archive_group(),"资料");
                    assert!(ui.get_categorize());
                    ui.set_modal(0);
                    ui.invoke_execute("settings".into(),"".into());
                    assert!(ui.get_double_pause() && ui.get_double_reveal());
                    assert_eq!(ui.get_recent_limit(),"3");
                    ui.set_section(9);
                    ui.set_bt_proxy_mode(2);
                    ui.set_bt_proxy_host("127.0.0.1".into());
                    ui.set_bt_proxy_port("1080".into());
                    ui.set_bind_ip("127.0.0.1".into());
                    shot("bt-proxy");
                    ui.set_bt_proxy_mode(0);
                    ui.set_bind_ip("".into());
                    ui.set_section(10);
                    ui.set_bt_global_limit_on(true);
                    ui.set_bt_global_limit("120".into());
                    ui.set_bt_peer_limit("24".into());
                    ui.set_ip_filter_on(true);
                    ui.set_blocked_ips("198.51.100.1\n192.0.2.0/24".into());
                    ui.invoke_execute("reload-ip-filter".into(),"".into());
                }
                #[cfg(feature="bt")]
                52 if ui.get_ip_filter_info().contains("2 条") && !ui.get_warning().contains("正在")=>{
                    shot("bt-connections-filter");
                    ui.set_ip_filter_on(false);
                    ui.set_blocked_ips("".into());
                    ui.set_warning("".into());
                    ui.set_section(11);
                    ui.set_log_enabled(true);
                    ui.set_log_max_kib("512".into());
                    shot("diagnostics-log");
                    ui.invoke_execute("save".into(),"".into());
                }
                #[cfg(feature="bt")]
                53 if ui.get_modal()==0=>{
                    ui.invoke_execute("settings".into(),"".into());
                    assert!(ui.get_log_enabled());
                    assert_eq!(ui.get_log_max_kib(),"512");
                    assert!(ui.get_bt_global_limit_on());
                    assert_eq!(ui.get_bt_global_limit(),"120");
                    assert_eq!(ui.get_bt_peer_limit(),"24");
                    ui.set_modal(0);
                    click(240.,35.);
                    assert_eq!(ui.get_modal(),13);
                    assert_eq!(ui.get_auto_tab(),0);
                    ui.set_rss_new_name("银河番剧预览".into());
                    ui.set_rss_new_url(local_rss().into());
                    ui.invoke_execute("rss-feed-add".into(),"".into());
                    ui.invoke_execute("rss-refresh".into(),"".into());
                }
                #[cfg(feature="bt")]
                54 if !ui.get_rss_fetching() && ui.get_modal()==13 && slint::Model::row_count(&ui.get_rss_article_rows())>=3=>{
                    use slint::Model;
                    assert_eq!(ui.get_rss_feed_rows().row_count(),1);
                    shot("rss-feeds");
                    ui.set_auto_tab(1);
                    ui.invoke_execute("rule-new".into(),"".into());
                    ui.set_rule_name("Galaxy 1080p 追番".into());
                    ui.set_rule_must("Galaxy 1080p".into());
                    ui.set_rule_must_not("CAM".into());
                    ui.set_rule_episodes("1x01-1x05;".into());
                    ui.set_rule_smart(true);
                    ui.invoke_execute("rule-cycle-cat".into(),"".into());
                    ui.invoke_execute("rule-cycle-cat".into(),"".into());
                    assert_eq!(ui.get_rule_category(),"视频");
                    ui.set_rule_add_mode(2);
                    ui.invoke_execute("auto-edit".into(),"".into());
                }
                #[cfg(feature="bt")]
                55 if ui.get_modal()==13 && slint::Model::row_count(&ui.get_rule_preview_rows())>=3=>{
                    use slint::Model;
                    let previews=ui.get_rule_preview_rows();
                    assert!(previews.iter().any(|r|r.matched));
                    assert!(previews.iter().any(|r|!r.matched));
                    shot("rss-rules");
                    let watch_dir=folder.join("watch-torrents");
                    std::fs::create_dir_all(&watch_dir).unwrap();
                    let watch_src=folder.join("Watch-Movie.mkv");
                    std::fs::write(&watch_src,vec![71u8;192*1024+17]).unwrap();
                    let watch_torrent=watch_dir.join("Watch-Movie.torrent");
                    let watch_seeder=seeder::Seeder::new(&folder);
                    watch_seeder.share(&watch_src,&watch_torrent,64*1024,Vec::new());
                    drop(watch_seeder);
                    ui.set_auto_tab(2);
                    ui.set_watch_new_dir(watch_dir.to_string_lossy().as_ref().into());
                    ui.set_watch_new_save(folder.join("默认保存").to_string_lossy().as_ref().into());
                    ui.invoke_execute("watch-add".into(),"".into());
                    ui.invoke_execute("watch-scan".into(),"".into());
                }
                #[cfg(feature="bt")]
                56 if ui.get_modal()==13 && slint::Model::row_count(&ui.get_watch_candidate_rows())>=1=>{
                    use slint::Model;
                    let row=ui.get_watch_candidate_rows().row_data(0).unwrap();
                    assert_eq!(row.title,"Watch-Movie.torrent");
                    assert!(!row.seen);
                    shot("watch-folders");
                    ui.invoke_execute("auto-save-close".into(),"".into());
                }
                #[cfg(feature="bt")]
                57 if ui.get_modal()==0=>{
                    use slint::Model;
                    ui.invoke_execute("automation-open".into(),"".into());
                    assert_eq!(ui.get_modal(),13);
                    assert_eq!(ui.get_rss_feed_rows().row_count(),1);
                    assert_eq!(ui.get_rss_rule_rows().row_count(),1);
                    assert_eq!(ui.get_watch_folder_rows().row_count(),1);
                    ui.invoke_execute("auto-back".into(),"".into());
                }
                #[cfg(feature="bt")]
                58 if ui.get_modal()==0=>{
                    click(340.,35.);
                    assert_eq!(ui.get_modal(),14);
                    ui.set_web_enabled(true);
                    ui.set_web_password("123".into());
                    ui.invoke_execute("web-save".into(),"".into());
                    assert!(!ui.get_busy());
                    assert!(ui.get_web_notice().contains("8"));
                    let port={
                        let l=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                        l.local_addr().unwrap().port()
                    };
                    ui.set_web_bind_ip("127.0.0.1".into());
                    ui.set_web_port(port.to_string().into());
                    ui.set_web_password("Ofd#Web826".into());
                    ui.set_web_notice("".into());
                    shot("web-general");
                }
                #[cfg(feature="bt")]
                59 if ui.get_modal()==14=>{
                    ui.set_web_tab(1);
                    ui.set_web_clickjacking(true);
                    ui.set_web_csrf(true);
                    ui.set_web_host_validation(true);
                    ui.set_web_server_domains("ofdown.local".into());
                    ui.set_web_custom_headers_on(true);
                    ui.set_web_custom_headers_text("X-OFDown-Mode: smoke".into());
                    shot("web-security");
                    ui.invoke_execute("web-save-close".into(),"".into());
                }
                #[cfg(feature="bt")]
                60 if ui.get_modal()==0 && !ui.get_busy()=>{
                    ui.invoke_execute("web-open".into(),"".into());
                    assert_eq!(ui.get_modal(),14);
                    assert!(ui.get_web_enabled());
                    assert!(ui.get_web_has_password());
                    assert!(ui.get_web_password().is_empty());
                    assert!(ui.get_web_status_line().contains("运行中"));
                    ui.set_web_enabled(false);
                    ui.invoke_execute("web-save-close".into(),"".into());
                }
                #[cfg(feature="bt")]
                61 if ui.get_modal()==0 && !ui.get_busy()=>{
                    ui.invoke_execute("settings".into(),"".into());
                    assert_eq!(ui.get_modal(),3);
                    assert!(!ui.get_seeding_enabled());
                    ui.set_section(2);
                    ui.set_section(12);
                    ui.set_seeding_enabled(true);
                    ui.set_seeding_while_dl(false);
                    ui.set_seeding_after_finish(true);
                    ui.set_seeding_upload_kib("512".into());
                    ui.set_seeding_alt_upload_kib("128".into());
                    ui.set_seeding_max_seeds("3".into());
                    ui.set_seeding_slow_kib("15".into());
                    ui.set_seeding_ratio_on(true);
                    ui.set_seeding_ratio("2.00".into());
                    ui.set_seeding_duration_on(true);
                    ui.set_seeding_duration_min("180".into());
                    ui.set_seeding_prevent_sleep(true);
                    ui.set_seeding_listen_on(true);
                    ui.set_seeding_listen_port("16881".into());
                    shot("seeding-settings");
                    ui.invoke_execute("save".into(),"".into());
                }
                #[cfg(feature="bt")]
                62 if ui.get_modal()==0 && !ui.get_busy()=>{
                    ui.invoke_execute("settings".into(),"".into());
                    assert_eq!(ui.get_modal(),3);
                    assert!(ui.get_seeding_enabled());
                    assert!(ui.get_seeding_after_finish());
                    assert_eq!(ui.get_seeding_upload_kib(),"512");
                    assert_eq!(ui.get_seeding_alt_upload_kib(),"128");
                    assert_eq!(ui.get_seeding_max_seeds(),"3");
                    assert_eq!(ui.get_seeding_slow_kib(),"15");
                    assert!(ui.get_seeding_ratio_on());
                    assert_eq!(ui.get_seeding_ratio(),"2.00");
                    assert!(ui.get_seeding_duration_on());
                    assert_eq!(ui.get_seeding_duration_min(),"180");
                    assert!(ui.get_seeding_prevent_sleep());
                    assert!(ui.get_seeding_listen_on());
                    assert_eq!(ui.get_seeding_listen_port(),"16881");
                    ui.set_seeding_enabled(false);
                    ui.invoke_execute("save".into(),"".into());
                }
                #[cfg(feature="bt")]
                63 if ui.get_modal()==0 && !ui.get_busy()=>{
                    let _=slint::quit_event_loop();
                }
                _ => return,
            }
            step += 1;
        },
    );
    timer.set_interval(Duration::from_millis(400));
    // The smoke process terminates when the event loop quits.
    std::mem::forget(timer);
}
