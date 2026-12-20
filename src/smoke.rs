//! Optional automated native UI smoke test. Never enabled in regular builds.
//! 验证全新无边框顶栏、多选批量操作、单/多选右键菜单以及独立全屏设置页面并保存截图。
use super::*;
use slint::{ComponentHandle, Model};
use std::{path::PathBuf, time::Duration};

pub fn start(ui: &App) {
    let Some(folder) = std::env::var_os("OFDOWN_SMOKE_DIR").map(PathBuf::from) else {
        return;
    };
    assert_eq!(
        std::env::var_os("OFDOWN_HOME").map(PathBuf::from),
        Some(folder.join("db"))
    );
    let mut step = 0;
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    let start = std::time::Instant::now();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(350),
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
            let pointer = |x: f32, y: f32, right: bool| {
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
            if start.elapsed().as_secs() > 75 {
                shot("error");
                let _ = slint::quit_event_loop();
                return;
            }
            match step {
                0 => {
                    // 1. 空状态主界面（浅色）
                    shot("empty");
                    ui.set_folder(folder.to_string_lossy().as_ref().into());
                    ui.invoke_execute("new".into(), "".into());
                }
                1 => {
                    // 2. 新建下载弹窗
                    assert_eq!(ui.get_modal(), 1);
                    ui.set_url(ofdown::sample::URL.into());
                    ui.invoke_execute("guess".into(), "".into());
                    ui.set_checksum(ofdown::sample::HASH.into());
                    shot("new-task");
                    // 切换到批量表单截图
                    ui.set_modal(4);
                    ui.set_batch_text("https://example.org/Annual-Report.pdf\nftp://example.org/Music.flac\nhttps://example.org/Film.m3u8\nmagnet:?xt=urn:btih:0011223344556677889900112233445566778899&dn=Archive.zip".into());
                    ui.invoke_execute("count".into(), "".into());
                }
                2 => {
                    shot("batch");
                    // 定时提交 4 个多协议示例任务
                    ui.invoke_execute("schedule".into(), "".into());
                    ui.invoke_execute("submit".into(), "".into());
                }
                3 if ui.get_modal() == 0 && ui.get_rows().row_count() >= 4 => {
                    // 3. 启动本地试下载
                    ui.set_folder(folder.to_string_lossy().as_ref().into());
                    ui.invoke_execute("sample".into(), "".into());
                    ui.invoke_execute("submit".into(), "".into());
                }
                4 if ui.get_rows().row_count() >= 5 && ui.get_current().ratio > 0.12 => {
                    // 4. 下载进行中单选界面（浅色）
                    shot("active");
                    // 暂停本地试下载（避免在后续截图时提前完成）
                    let key = ui.get_current().key;
                    ui.invoke_execute("act".into(), key);
                }
                5 if ui.get_current().group == 2 => {
                    // 5. 多选验证：勾选第 1、2、3 项（包含已暂停 + 定时等待）
                    let rows = ui.get_rows();
                    let k0 = rows.row_data(0).unwrap().key;
                    let k1 = rows.row_data(1).unwrap().key;
                    let k2 = rows.row_data(2).unwrap().key;
                    ui.invoke_execute("select".into(), k0);
                    ui.invoke_execute("toggle-check".into(), k1);
                    ui.invoke_execute("toggle-check".into(), k2);
                    assert_eq!(ui.get_checked_count(), 3);
                }
                6 => {
                    shot("multi-select");
                    // 按名称升序排序验证
                    ui.invoke_execute("sort".into(), "1".into());
                    assert_eq!(ui.get_sort_col(), 1);
                    assert!(!ui.get_sort_desc());
                    let first = ui.get_rows().row_data(0).unwrap().name;
                    assert_eq!(first, "Annual-Report.pdf");
                    // 切回按大小降序排序并截图
                    ui.invoke_execute("sort".into(), "2".into());
                    assert_eq!(ui.get_sort_col(), 2);
                    assert!(ui.get_sort_desc());
                    // 6. 多选右键菜单截图（右击第 1 行）
                    pointer(380., 166., true);
                    assert_eq!(ui.get_modal(), 6);
                }
                7 => {
                    shot("context-multi");
                    ui.set_modal(0);
                    // 验证单选右键菜单
                    let k0 = ui.get_rows().row_data(0).unwrap().key;
                    ui.invoke_execute("select".into(), k0);
                    assert_eq!(ui.get_checked_count(), 1);
                    pointer(380., 166., true);
                    assert_eq!(ui.get_modal(), 6);
                }
                8 => {
                    shot("context-single");
                    ui.set_modal(0);
                    // 7. 切换到深色主题并验证多协议混合列表
                    ui.set_dark(true);
                    ui.invoke_execute("theme".into(), "".into());
                }
                9 => {
                    shot("mixed-dark");
                    // 8. 验证 900x560 最小紧凑窗口布局
                    ui.window().set_size(slint::LogicalSize::new(900., 560.));
                }
                10 => {
                    shot("compact");
                    // 9. 多选后点击删除确认弹窗
                    ui.window().set_size(slint::LogicalSize::new(1240., 760.));
                    ui.set_dark(false);
                    ui.invoke_execute("theme".into(), "".into());
                    let rows = ui.get_rows();
                    // 取消其中两个定时等待任务前的多选：先暂停一个再测删除确认框
                    let paused_key = rows
                        .iter()
                        .find(|r| r.group == 2)
                        .unwrap()
                        .key;
                    let active_key = rows
                        .iter()
                        .find(|r| r.group == 1)
                        .unwrap()
                        .key;
                    ui.invoke_execute("select".into(), paused_key);
                    ui.invoke_execute("toggle-check".into(), active_key);
                    ui.invoke_execute("delete-selected".into(), "".into());
                    assert_eq!(ui.get_modal(), 2);
                }
                11 => {
                    shot("delete-confirm");
                    ui.set_modal(0);
                    // 10. 打开独立全屏设置页逐类截图
                    ui.invoke_execute("settings".into(), "".into());
                    assert_eq!(ui.get_modal(), 3);
                    assert_eq!(ui.get_section(), 15);
                }
                12 => {
                    shot("settings-general");
                    ui.set_section(0);
                }
                13 => {
                    shot("settings-download");
                    ui.set_section(6);
                }
                14 => {
                    shot("settings-folders");
                    ui.set_section(7);
                }
                15 => {
                    shot("settings-desktop");
                    ui.set_section(1);
                }
                16 => {
                    shot("settings-proxy");
                    ui.set_section(2);
                }
                17 => {
                    shot("settings-bt");
                    ui.set_section(4);
                }
                18 => {
                    shot("settings-bt-queue");
                    ui.set_section(12);
                }
                19 => {
                    shot("settings-seeding");
                    ui.invoke_execute("automation-open".into(), "".into());
                    assert_eq!(ui.get_modal(), 3);
                    assert_eq!(ui.get_section(), 13);
                }
                20 => {
                    shot("settings-rss");
                    ui.set_auto_tab(1);
                    ui.invoke_execute("rule-new".into(), "".into());
                }
                21 => {
                    shot("settings-rss-rules");
                    ui.set_auto_tab(2);
                }
                22 => {
                    shot("settings-watch");
                    ui.invoke_execute("web-open".into(), "".into());
                    assert_eq!(ui.get_modal(), 3);
                    assert_eq!(ui.get_section(), 14);
                }
                23 => {
                    shot("settings-web");
                    ui.set_web_tab(1);
                }
                24 => {
                    shot("settings-web-sec");
                    ui.set_section(11);
                }
                25 => {
                    shot("settings-log");
                    ui.set_section(16);
                }
                26 => {
                    shot("settings-about");
                    // 深色模式再看一眼设置页
                    ui.set_dark(true);
                    ui.set_section(0);
                }
                27 => {
                    shot("settings-download-dark");
                    ui.set_dark(false);
                    ui.invoke_execute("settings-back".into(), "".into());
                    assert_eq!(ui.get_modal(), 0);
                    // 恢复第 4 步暂停的本地试下载，等待其完成发布并校验 SHA-256。
                    if let Some(sample_row) = ui
                        .get_rows()
                        .iter()
                        .find(|r| r.name == "OFDown-Sample.bin" && r.group == 2)
                    {
                        ui.invoke_execute("act".into(), sample_row.key);
                    }
                }
                28 => {
                    if !folder.join("OFDown-Sample.bin").is_file() {
                        if start.elapsed() < Duration::from_secs(75) {
                            return;
                        }
                        shot("error");
                        panic!("样例下载未在超时内完成发布");
                    }
                    let _ = slint::quit_event_loop();
                }
                _ => return,
            }
            step += 1;
        },
    );
    timer.set_interval(Duration::from_millis(350));
    std::mem::forget(timer);
}
