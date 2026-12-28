mod advanced_settings;
mod automation;
mod discovery;
mod preferences;
mod seeding_settings;
mod torrent;
mod transfer_settings;
mod web_settings;
#[cfg(windows)]
mod windows_integration;
use crate::{App, Filter, Task, completion};
use ofdown::{
    Bulk, History, HistoryFilter, Protocol, SaveOptions, Settings, WindowClose, batch_urls,
    parse_source,
};
use ofdown::{Command, Job, Phase, Service, Snapshot, sample, suggested_name};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{
    cell::RefCell,
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};
#[cfg(windows)]
use tray_icon::{
    MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};

fn size(n: u64) -> String {
    if n < 1000 {
        format!("{n} B")
    } else if n < 1_000_000 {
        format!("{:.1} KB", n as f64 / 1000.)
    } else if n < 1_000_000_000 {
        format!("{:.2} MB", n as f64 / 1e6)
    } else {
        format!("{:.2} GB", n as f64 / 1e9)
    }
}
fn dir_space(path: &Path) -> String {
    match ofdown::available(path) {
        Ok(n) => {
            let drive = path.to_string_lossy();
            let drive = drive.get(..2).filter(|s| s.ends_with(':')).unwrap_or("");
            format!("{drive} 可用 {}", size(n))
        }
        Err(_) => "检查保存目录".into(),
    }
}
fn local_time(epoch: Option<i64>, fmt: &str) -> String {
    epoch
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|t| t.with_timezone(&chrono::Local).format(fmt).to_string())
        .unwrap_or_default()
}

fn source_hint(ui: &App, raw: &str) {
    let (label, hint) = match parse_source(raw).map(|(kind, _)| kind).unwrap_or_default() {
        Protocol::Torrent => ("BT 种子", "会直连其他节点并公开 IP，留空可使用种子内名称"),
        Protocol::Magnet => ("磁力链接", "会直连其他节点并公开 IP，留空可使用种子内名称"),
        Protocol::Ftp => ("匿名 FTP", "明文直连，建议提供可信的 SHA-256"),
        Protocol::Hls => ("HLS 点播", "支持未加密的点播列表，不支持直播或独立音轨"),
        Protocol::Http => ("HTTP", ""),
    };
    ui.set_protocol(label.into());
    ui.set_source_hint(hint.into());
}

fn task(j: &Job, checked: bool) -> Task {
    let done = j.phase == Phase::Done;
    let seeding_active = j.phase == Phase::Seeding || (j.is_seeding_task() && !done);
    let done_like = done || j.is_seeding_task();
    let units = j.total.is_none() && j.units_total > 0;
    let ratio = if done_like {
        1.
    } else if units {
        j.units_done as f32 / j.units_total as f32
    } else {
        j.total
            .filter(|t| *t != 0)
            .map_or(0., |n| j.bytes as f32 / n as f32)
    };
    let percent = if done_like || j.total.is_some() || units {
        format!("{}%", (ratio * 100.) as i32)
    } else {
        "—".into()
    };
    let up_speed = if j.upload_rate > 0. {
        format!("↑ {}/s", size(j.upload_rate as u64))
    } else {
        String::new()
    };
    let speed = if j.phase == Phase::Seeding {
        if up_speed.is_empty() {
            "↑ 0 B/s".into()
        } else {
            up_speed.clone()
        }
    } else if j.rate > 0. {
        format!("{}/s", size(j.rate as u64))
    } else {
        String::new()
    };
    let bt =
        j.bt.filter(|_| matches!(j.phase, Phase::Running | Phase::Seeding));
    let dl_speed = format!("{}/s", size(j.rate as u64));
    let ul_speed = format!("{}/s", size(j.upload_rate as u64));
    let size_display = size(j.total.unwrap_or(j.bytes));
    let seeds = bt
        .map(|p| p.active_peers.to_string())
        .unwrap_or_else(|| "-".into());
    let peer_count = bt
        .map(|p| p.connected_peers.to_string())
        .unwrap_or_else(|| "-".into());
    let share_val = if j.bytes > 0 {
        j.uploaded_bytes as f64 / j.bytes as f64
    } else {
        0.
    };
    let share_ratio = format!("{share_val:.2}");
    let availability = if done_like {
        "1.000".into()
    } else if j.total.is_some() || units {
        format!("{:.3}", ratio.clamp(0., 1.))
    } else {
        "-".into()
    };
    let eta_short = if done_like {
        "∞".into()
    } else if j.queue_position > 0 {
        format!("排队 #{}", j.queue_position)
    } else if let Some(at) = j.start_at {
        if local_time(Some(at), "%Y") == chrono::Local::now().format("%Y").to_string() {
            local_time(Some(at), "%m-%d %H:%M")
        } else {
            local_time(Some(at), "%Y-%m-%d")
        }
    } else if let Some(n) = j.total
        && j.rate > 0.
    {
        let secs = (n.saturating_sub(j.bytes) as f64 / j.rate).ceil() as u64;
        if secs >= 3600 {
            format!("{}时{}分", secs / 3600, (secs % 3600) / 60)
        } else if secs >= 60 {
            format!("{}分{}秒", secs / 60, secs % 60)
        } else {
            format!("{secs}秒")
        }
    } else {
        "∞".into()
    };
    let state = if j.phase == Phase::Seeding {
        "做种中"
    } else {
        match bt {
            Some(p) if p.activity == ofdown::BtActivity::Connecting && j.rate <= 0. => "连接节点",
            Some(p) if j.rate <= 0. && p.connected_peers == 0 => "寻找节点",
            Some(_) if j.rate <= 0. => "等待数据",
            _ if j.yielded && j.phase == Phase::RetryWait => "让位等待",
            _ => j.phase.label(),
        }
    };
    let eta = if j.phase == Phase::Seeding {
        format!("已传 {}", size(j.uploaded_bytes))
    } else if j.queue_position > 0 {
        format!("队列第 {} 位", j.queue_position)
    } else if j.yielded && j.phase == Phase::RetryWait {
        format!("{} 秒后重新排队", j.remaining)
    } else if let Some(at) = j.start_at {
        if local_time(Some(at), "%Y") == chrono::Local::now().format("%Y").to_string() {
            local_time(Some(at), "%m-%d %H:%M")
        } else {
            local_time(Some(at), "%Y-%m-%d")
        }
    } else if let Some(n) = j.total
        && j.rate > 0.
    {
        let secs = (n.saturating_sub(j.bytes) as f64 / j.rate).ceil() as u64;
        if secs >= 3600 {
            format!("剩余 {} 小时", secs / 3600)
        } else if secs >= 60 {
            format!("剩余 {} 分", secs / 60)
        } else {
            format!("剩余 {secs} 秒")
        }
    } else {
        String::new()
    };
    let bytes = if units && !done_like {
        format!("{} · {}/{} 段", size(j.bytes), j.units_done, j.units_total)
    } else if let Some(total) = j.total
        && !done_like
    {
        format!("{} / {}", size(j.bytes), size(total))
    } else {
        size(j.bytes)
    };
    let action = if j.is_seeding_task() && !done {
        if j.phase == Phase::Pausing {
            ""
        } else {
            "停止做种"
        }
    } else {
        match j.phase {
            Phase::Done => "定位",
            Phase::Problem | Phase::Paused if j.needs_restart() => "新建",
            Phase::Problem => "重试",
            Phase::Paused => "继续",
            Phase::Checking | Phase::Publishing | Phase::Pausing => "",
            _ => "暂停",
        }
    };
    let resume = if done_like {
        "—"
    } else if j.needs_restart() {
        "需要新建"
    } else if j.resumable() {
        "支持"
    } else if j.bytes == 0 {
        "待确认"
    } else {
        "不可安全续传"
    };
    let check = if j.expected.is_empty() {
        if done_like {
            "复制摘要"
        } else {
            "未提供校验值"
        }
    } else if done_like {
        "已通过 · 复制"
    } else if j.phase == Phase::Problem && j.message.contains("SHA-256") {
        "不匹配 · 复制"
    } else {
        "待校验"
    };
    let mut note = if j.phase == Phase::Seeding {
        format!(
            "只读成品做种中（累计上传 {} · 耗时 {} 分），不改动本地文件，禁用 UPnP 映射。",
            size(j.uploaded_bytes),
            j.seeding_seconds / 60
        )
    } else if j.phase == Phase::RetryWait && j.yielded {
        format!(
            "{}。可从任务菜单优先下载，或暂停以取消自动恢复。",
            j.message
        )
    } else if j.phase == Phase::RetryWait {
        format!(
            "{} 秒后进行第 {} 次重试。{}",
            j.remaining, j.attempts, j.message
        )
    } else if !j.message.is_empty() {
        j.message.clone()
    } else if j.needs_restart() {
        "来源不支持安全续传，中断后需要新建下载。".into()
    } else if done && j.directory {
        "目录已保存。SHA-256 对应种子中的完整字节流，含填充数据。".into()
    } else if done && j.uploaded_bytes > 0 {
        format!(
            "已完成（累计做种上传 {} · {} 分）。点击保存位置可打开目录。",
            size(j.uploaded_bytes),
            j.seeding_seconds / 60
        )
    } else if done {
        "点击保存位置可打开目录，点击 SHA-256 可复制结果。".into()
    } else if j.phase == Phase::Scheduled {
        "到时自动开始。暂停将取消定时，退出时会保留计划。".into()
    } else if let Some(p) = bt {
        if j.rate > 0. {
            "进度按已校验分块计算。点击 BT 节点查看接收曲线。".into()
        } else {
            format!(
                "{}，{}。点击 BT 节点查看详情。",
                p.activity.label(),
                p.last_payload()
            )
        }
    } else if j.protocol.p2p() && j.phase == Phase::Paused {
        "继续时会重新核对已保存的分块。".into()
    } else if j.protocol != Protocol::Http {
        match j.protocol {
            _ if !j.strategy.is_empty() => j.strategy.clone(),
            Protocol::Ftp => "匿名 FTP · 续传时核对服务器和本地文件。".into(),
            Protocol::Hls => "按已完成的媒体段显示进度，中断后重取未完整的段。".into(),
            _ => "正在连接 BT 节点，下载过程中会校验每个分块。".into(),
        }
    } else if j.phase == Phase::Paused {
        "可在右上角切换传输方式。继续时会重新核对已保存的文件。".into()
    } else if j.phase == Phase::Running && !j.single {
        match j.strategy.as_str() {
            "" => "正在测量单流速度".into(),
            "智能分段" => "各段按顺序写入，进度只统计已写入文件的数据。".into(),
            text => text.into(),
        }
    } else {
        String::new()
    };
    if !j.archive_notice.is_empty() {
        if !note.is_empty() {
            note.push('\n');
        }
        note.push_str(&j.archive_notice);
    }
    let kind = if j.directory {
        "文件夹"
    } else {
        ofdown::category(&j.name)
    };
    let scheme = match j.protocol {
        Protocol::Magnet => "磁力",
        Protocol::Torrent => "BT",
        p => p.label(),
    };
    let icon = if j.phase == Phase::Problem {
        "!".into()
    } else if j.directory {
        "DIR".into()
    } else {
        Path::new(&j.name)
            .extension()
            .and_then(|s| s.to_str())
            .filter(|ext| {
                !ext.is_empty() && ext.len() <= 4 && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| {
                if j.protocol.p2p() {
                    "BT".into()
                } else {
                    "↓".into()
                }
            })
    };
    let caption = if j.total.is_none() && j.bytes == 0 && !done_like {
        format!("{scheme}  ·  {kind}")
    } else if j.protocol == Protocol::Http {
        bytes.clone()
    } else {
        format!("{scheme}  ·  {bytes}")
    };
    Task {
        bt: j.protocol.p2p(),
        allow_upload: j.allow_upload,
        can_seed: j.is_seeding_task(),
        seeding: seeding_active,
        caption: caption.into(),
        peers: bt
            .map(|p| format!("{} 活跃 · {} 已连接", p.active_peers, p.connected_peers))
            .unwrap_or_default()
            .into(),
        kind: kind.into(),
        queued: j.phase == Phase::Queued,
        prioritize: j.phase == Phase::Queued || (j.phase == Phase::RetryWait && j.yielded),
        checked,
        http: j.protocol == Protocol::Http,
        change_magnet: j.can_change_magnet_sources(),
        public_magnet: j.public_magnet,
        when: local_time(j.start_at.or(j.completed_at), "%Y-%m-%d %H:%M").into(),
        limit: if j.limit_kib == 0 {
            "不限速 · 设置".into()
        } else {
            format!("{} KiB/s", j.limit_kib).into()
        },
        manual: j.single,
        transfer: if j.protocol != Protocol::Http {
            j.protocol.label().into()
        } else if done && j.peak > 1 {
            format!("分段 · 峰值 {} 路", j.peak)
        } else if j.lanes > 1 {
            format!("智能分段 · {} 路", j.lanes)
        } else if j.single {
            "手动单流".into()
        } else if j.lanes == 1 {
            "自动 · 单流".into()
        } else if j.peak > 1 {
            format!("自动 · 峰值 {} 路", j.peak)
        } else {
            "自动".into()
        }
        .into(),
        key: j.id.clone().into(),
        name: j.name.clone().into(),
        host: if j.phase == Phase::Seeding {
            if up_speed.is_empty() {
                "做种待命  ·  只读".into()
            } else {
                format!("上传速度  ·  {up_speed}").into()
            }
        } else if bt.is_some() && !speed.is_empty() {
            format!("接收速度  ·  {speed}").into()
        } else if j.host == "demo.ofdown.invalid" {
            "本地示例 · 16 MiB".into()
        } else {
            j.host.clone().into()
        },
        place: j.folder.to_string_lossy().as_ref().into(),
        size: bytes.into(),
        size_display: size_display.into(),
        speed: speed.into(),
        dl_speed: dl_speed.into(),
        ul_speed: ul_speed.into(),
        eta: eta.into(),
        eta_short: eta_short.into(),
        state: state.into(),
        ratio,
        percent: percent.into(),
        group: j.phase.group(),
        action: action.into(),
        note: note.into(),
        resume: resume.into(),
        check: check.into(),
        icon: icon.into(),
        seeds: seeds.into(),
        peer_count: peer_count.into(),
        share_ratio: share_ratio.into(),
        availability: availability.into(),
    }
}

enum Pending {
    Bulk(Bulk, Vec<String>),
    BulkResume(Vec<String>, Vec<String>),
    Remove(String),
    Pause(String),
    PublicMagnet(String),
    Exit,
    Hide,
}
#[derive(Default)]
struct View {
    proxy: String,
    http_username: String,
    has_http_password: bool,
    bt_username: String,
    has_bt_password: bool,
    ip_filter_count: usize,
    reloading_filter: bool,
    automation: automation::Draft,
    web: web_settings::Draft,
    discovery: discovery::Draft,
    torrent: torrent::Draft,
    history: History,
    visible: Vec<String>,
    checked: HashSet<String>,
    anchor: String,
    rows: Rc<VecModel<Task>>,
    settings: Settings,
    destinations: Arc<SaveOptions>,
    recent: preferences::RecentFolders,
    awake: preferences::Awake,
    limit_id: String,
    jobs: Vec<Job>,
    selected: String,
    pending: Option<Pending>,
    last_guess: String,
    pending_referrer: String,
    pending_mime: String,
    pending_file_size: Option<u64>,
    hide_seen: bool,
    hidden_in_tray: bool,
    bootstrapped_trackers: bool,
    actions: completion::Actions,
}
impl View {
    fn sync_selection(&self, ui: &App) {
        let visible_set: HashSet<&str> = self.visible.iter().map(String::as_str).collect();
        let active_checked: Vec<&Job> = self
            .jobs
            .iter()
            .filter(|j| self.checked.contains(&j.id) && visible_set.contains(j.id.as_str()))
            .collect();
        let total = self.visible.len();
        let count = active_checked.len();
        let pause_n = active_checked
            .iter()
            .filter(|j| Bulk::Pause.accepts(j))
            .count();
        let resume_n = active_checked
            .iter()
            .filter(|j| Bulk::Resume.accepts(j) || Bulk::Retry.accepts(j))
            .count();
        let delete_n = active_checked
            .iter()
            .filter(|j| Bulk::Remove.accepts(j))
            .count();
        let active_n = active_checked
            .iter()
            .filter(|j| j.phase.group() == 1)
            .count();
        ui.set_checked_count(count as i32);
        ui.set_sel_pause_count(pause_n as i32);
        ui.set_sel_resume_count(resume_n as i32);
        ui.set_sel_delete_count(delete_n as i32);
        ui.set_sel_active_count(active_n as i32);
        ui.set_all_checked(total > 0 && count == total);
        ui.set_partial_checked(count > 0 && count < total);
    }
    fn active(&self) -> bool {
        self.jobs.iter().any(|j| j.phase.group() == 1)
    }
    // A progress message changes exactly one row. Rebuild the list only
    // when the filter, file identity, or available bulk operations can change.
    fn progress(&mut self, ui: &App, mut next: Job, redraw: bool) -> bool {
        let Some(old) = self.jobs.iter_mut().find(|j| j.id == next.id) else {
            return redraw;
        };
        let rebuild = redraw
            || old.phase.group() != next.phase.group()
            || old.name != next.name
            || Bulk::Pause.accepts(old) != Bulk::Pause.accepts(&next);
        let sort_col = ui.get_sort_col();
        let sort_changed = if !rebuild && sort_col != 0 {
            match sort_col {
                2 => old.total.unwrap_or(old.bytes) != next.total.unwrap_or(next.bytes),
                3 | 11 => {
                    old.bytes != next.bytes
                        || old.units_done != next.units_done
                        || old.total != next.total
                }
                4 => old.phase.label() != next.phase.label(),
                5 => (old.rate - next.rate).abs() > 0.5,
                6 => (old.upload_rate - next.upload_rate).abs() > 0.5,
                7 => old.bytes != next.bytes || (old.rate - next.rate).abs() > 0.5,
                8 => old.bt.map(|p| p.active_peers) != next.bt.map(|p| p.active_peers),
                9 => old.bt.map(|p| p.connected_peers) != next.bt.map(|p| p.connected_peers),
                10 => old.uploaded_bytes != next.uploaded_bytes || old.bytes != next.bytes,
                _ => false,
            }
        } else {
            false
        };
        std::mem::swap(old, &mut next);
        if rebuild || sort_changed {
            return true;
        }
        if let Some(index) = self.visible.iter().position(|key| *key == old.id) {
            let row = task(old, self.checked.contains(&old.id));
            if self.selected == old.id {
                ui.set_current(row.clone());
                discovery::details(ui, Some(old));
            }
            self.rows.set_row_data(index, row);
        }
        false
    }
    fn summary(&self, ui: &App) {
        let mut rate = 0.;
        let mut up_rate = 0.;
        let mut active = 0;
        let mut seeds = 0;
        for j in &self.jobs {
            if j.phase == Phase::Running {
                rate += j.rate;
                up_rate += j.upload_rate;
                active += 1;
            } else if j.phase == Phase::Seeding {
                up_rate += j.upload_rate;
                seeds += 1;
            }
        }
        ui.set_summary(
            if seeds > 0 || up_rate > 0. {
                format!(
                    "↓  {}/s   ↑  {}/s        {} 下载 · {} 做种",
                    size(rate as u64),
                    size(up_rate as u64),
                    active,
                    seeds
                )
            } else {
                format!(
                    "↓  {}/s        {} 个任务正在传输",
                    size(rate as u64),
                    active
                )
            }
            .into(),
        );
    }
    fn render(&mut self, ui: &App) {
        let (kib, alternate) = self.settings.active_download_limit();
        let label = if alternate { "备用" } else { "全局" };
        ui.set_global_caption(if kib == 0 {
            format!("{label}不限速").into()
        } else {
            format!("{label} {kib} KiB/s").into()
        });
        let q = ui.get_query().trim().to_lowercase();
        let kind = ui.get_kind();
        let mut counts = [0; 5];
        let mut actions = [0; 4];
        let mut matched: Vec<&Job> = vec![];
        for j in &self.jobs {
            if (!kind.is_empty() && ofdown::category(&j.name) != kind.as_str())
                || !j.name.to_lowercase().contains(&q)
            {
                continue;
            }
            let g = j.phase.group();
            counts[0] += 1;
            counts[g as usize] += 1;
            if ui.get_selected_filter() == 0 || ui.get_selected_filter() == g {
                for (count, action) in
                    actions
                        .iter_mut()
                        .zip([Bulk::Pause, Bulk::Resume, Bulk::Retry, Bulk::Clear])
                {
                    if action.accepts(j) {
                        *count += 1;
                    }
                }
                matched.push(j);
            }
        }
        let sort_col = ui.get_sort_col();
        let sort_desc = ui.get_sort_desc();
        if sort_col == 0 {
            if ui.get_oldest() {
                matched.reverse();
            }
        } else {
            let job_ratio = |j: &Job| -> f64 {
                if j.phase == Phase::Done || j.is_seeding_task() {
                    1.
                } else if j.total.is_none() && j.units_total > 0 {
                    j.units_done as f64 / j.units_total as f64
                } else {
                    j.total
                        .filter(|t| *t != 0)
                        .map_or(0., |n| j.bytes as f64 / n as f64)
                }
            };
            let job_eta = |j: &Job| -> u64 {
                if j.phase == Phase::Done || j.is_seeding_task() {
                    u64::MAX - 1
                } else if let Some(n) = j.total
                    && j.rate > 0.
                {
                    (n.saturating_sub(j.bytes) as f64 / j.rate).ceil() as u64
                } else {
                    u64::MAX
                }
            };
            let job_share = |j: &Job| -> f64 {
                if j.bytes > 0 {
                    j.uploaded_bytes as f64 / j.bytes as f64
                } else {
                    0.
                }
            };
            matched.sort_by(|a, b| {
                let ord = match sort_col {
                    1 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    2 => a.total.unwrap_or(a.bytes).cmp(&b.total.unwrap_or(b.bytes)),
                    3 => job_ratio(a).total_cmp(&job_ratio(b)),
                    4 => a.phase.label().cmp(b.phase.label()),
                    5 => a.rate.total_cmp(&b.rate),
                    6 => a.upload_rate.total_cmp(&b.upload_rate),
                    7 => job_eta(a).cmp(&job_eta(b)),
                    8 => {
                        a.bt.map_or(0, |p| p.active_peers)
                            .cmp(&b.bt.map_or(0, |p| p.active_peers))
                    }
                    9 => {
                        a.bt.map_or(0, |p| p.connected_peers)
                            .cmp(&b.bt.map_or(0, |p| p.connected_peers))
                    }
                    10 => job_share(a).total_cmp(&job_share(b)),
                    11 => job_ratio(a).total_cmp(&job_ratio(b)),
                    _ => std::cmp::Ordering::Equal,
                };
                if sort_desc { ord.reverse() } else { ord }
            });
        }
        let mut rows: Vec<Task> = matched
            .into_iter()
            .map(|j| task(j, self.checked.contains(&j.id)))
            .collect();
        if self.history.filter.query == q && self.history.filter.kind == kind.as_str() {
            let total = self.history.total.min(i32::MAX as usize) as i32;
            counts[0] += total - counts[4];
            counts[4] = total;
        }
        ui.set_history_page((self.history.filter.page + 1) as i32);
        ui.set_history_pages(self.history.pages() as i32);
        ui.set_pause_count(actions[0]);
        ui.set_resume_count(actions[1]);
        ui.set_retry_count(actions[2]);
        ui.set_clear_count(actions[3]);
        let old_index = self
            .visible
            .iter()
            .position(|key| *key == self.selected)
            .unwrap_or(0);
        self.visible = rows.iter().map(|t| t.key.to_string()).collect();
        let visible_set: HashSet<&str> = self.visible.iter().map(String::as_str).collect();
        self.checked.retain(|k| visible_set.contains(k.as_str()));
        let selected = rows
            .iter()
            .find(|t| t.key.as_str() == self.selected)
            .or_else(|| rows.get(old_index.min(rows.len().saturating_sub(1))))
            .cloned()
            .unwrap_or_default();
        self.selected = selected.key.to_string();
        if self.checked.is_empty() && !self.selected.is_empty() {
            self.checked.insert(self.selected.clone());
            self.anchor = self.selected.clone();
            if let Some(r) = rows.iter_mut().find(|t| t.key.as_str() == self.selected) {
                r.checked = true;
            }
        }
        let mut selected = selected;
        selected.checked = self.checked.contains(&self.selected);
        ui.set_current(selected);
        discovery::details(ui, self.jobs.iter().find(|j| j.id == self.selected));
        self.rows.set_vec(rows);
        self.sync_selection(ui);
        let filters: Vec<_> = ["全部任务", "进行中", "已暂停", "需处理", "已完成"]
            .into_iter()
            .zip(["all", "download", "pause", "alert", "check"])
            .enumerate()
            .map(|(i, (name, icon))| Filter {
                name: name.into(),
                icon: icon.into(),
                count: counts[i],
            })
            .collect();
        ui.set_filters(ModelRc::from(filters.as_slice()));
        self.summary(ui);
    }
    fn ask(&mut self, ui: &App, pending: Pending, title: &str, body: String, label: &str) {
        self.pending = Some(pending);
        ui.set_confirm_title(title.into());
        ui.set_confirm_body(body.into());
        ui.set_confirm_label(label.into());
        ui.set_modal(2);
    }
    fn should_hide_to_tray(&self) -> bool {
        cfg!(windows)
            && (self.settings.desktop.close == WindowClose::AlwaysTray
                || (self.settings.desktop.close == WindowClose::ActiveTray && self.active()))
    }
    fn needs_tray(&self, active: bool, has_finished: bool) -> bool {
        self.hidden_in_tray
            || self.settings.desktop.tray_always
            || self.settings.desktop.close == WindowClose::AlwaysTray
            || has_finished
            || active
    }
    fn restore_window(&mut self, ui: &App, tray: &TrayState) -> bool {
        let visible = ui.show().is_ok();
        if visible {
            self.hidden_in_tray = false;
            if ui.window().is_minimized() {
                ui.window().set_minimized(false);
            }
            focus_main_window(tray.icon());
            tray.sync(ui, self.needs_tray(self.active(), false));
        }
        visible
    }
    /// 统一处理自定义关闭按钮与系统关闭请求；返回 true 表示由调用方隐藏主窗口。
    fn close_window(&mut self, ui: &App, tray: &TrayState) -> bool {
        let modal = ui.get_modal();
        // 先关闭新建/批量/确认等临时模态弹窗，避免误操作丢弃输入；主界面与设置页直接执行关闭策略。
        if modal != 0 && modal != 3 {
            if !ui.get_busy() {
                ui.set_modal(0);
            }
            return false;
        }
        if modal == 3 && ui.get_busy() {
            return false;
        }
        if self.should_hide_to_tray() && tray.ensure(ui).is_some() {
            if self.hide_seen || !self.settings.desktop.tray_hint {
                self.hidden_in_tray = true;
                return true;
            }
            let active = self.active();
            let body = if active {
                "下载将在后台继续。点击托盘中的 OFDown 图标可重新打开窗口。"
            } else {
                "OFDown 将在系统托盘中后台运行。点击托盘中的 OFDown 图标可重新打开窗口。"
            };
            self.ask(
                ui,
                Pending::Hide,
                "转到系统托盘？",
                body.into(),
                if active {
                    "后台下载"
                } else {
                    "转入托盘"
                },
            );
            return false;
        }
        self.request_exit(ui, tray);
        false
    }
    fn request_exit(&mut self, ui: &App, tray: &TrayState) {
        if self.active() {
            let _ = self.restore_window(ui, tray);
            let n = self
                .jobs
                .iter()
                .filter(|j| j.phase.group() == 1 && j.needs_restart())
                .count();
            self.ask(
                ui,
                Pending::Exit,
                "保存进度并退出？",
                format!(
                    "传输将暂停，其中 {n} 个暂不支持续传。定时计划会保留，错过的计划需手动继续。"
                ),
                "保存并退出",
            )
        } else {
            let _ = slint::quit_event_loop();
        }
    }
    fn new_form(&mut self, ui: &App, url: String) {
        self.pending_referrer.clear();
        self.pending_mime.clear();
        self.pending_file_size = None;
        self.torrent.close(ui);
        self.form_folder(ui);
        source_hint(ui, &url);
        self.last_guess = suggested_name(&url);
        ui.set_url(url.into());
        ui.set_filename(self.last_guess.clone().into());
        ui.set_checksum("".into());
        ui.set_single(self.settings.single);
        ui.set_task_ranges("".into());
        ui.invoke_new_task();
    }
    fn browser_form(&mut self, ui: &App, item: ofdown::bridge::BrowserDownload) {
        let has_ref = item.referrer.as_deref().is_some_and(|r| !r.is_empty());
        let has_name = item.filename.as_deref().is_some_and(|n| !n.is_empty());
        self.new_form(ui, item.url);
        if let Some(name) = item.filename.filter(|n| !n.is_empty()) {
            self.last_guess = name.clone();
            ui.set_filename(name.into());
        }
        self.pending_referrer = item.referrer.unwrap_or_default();
        self.pending_mime = item.mime.unwrap_or_default();
        self.pending_file_size = item.file_size.filter(|&n| n > 0);
        let hint = match (has_name, has_ref) {
            (true, true) => {
                "来自浏览器 · 已带入文件名与来源页（默认仅发送来源站，未转发 Cookie）。"
            }
            (true, false) => "来自浏览器 · 已带入文件名（未转发 Cookie）。",
            (false, true) => "来自浏览器 · 已带入来源页（默认仅发送来源站，未转发 Cookie）。",
            (false, false) => "来自浏览器 · 请核对下载地址。未带入登录信息。",
        };
        ui.set_warning(hint.into());
    }
    fn form_folder(&self, ui: &App) {
        ui.set_categorize(self.settings.categorize);
        ui.set_archive_group(self.destinations.category_group.clone().into());
        ui.set_folder(
            self.recent
                .initial(&self.destinations)
                .to_string_lossy()
                .as_ref()
                .into(),
        );
    }
    fn paste(&mut self, ui: &App, text: &str) {
        let input = match ofdown::extract_links(text) {
            Ok(input) => input,
            Err(err) => {
                self.new_form(ui, String::new());
                ui.set_warning(err.into());
                return;
            }
        };
        let mut hint = format!("识别到 {} 条链接", input.urls.len());
        if input.duplicates > 0 {
            hint.push_str(&format!("，去重 {} 条", input.duplicates));
        }
        if input.invalid > 0 {
            hint.push_str(&format!("，跳过无效链接 {} 条", input.invalid));
        }
        hint.push_str("。请核对后再下载。");
        if input.urls.len() == 1 {
            self.new_form(ui, input.urls.into_iter().next().unwrap());
        } else {
            ui.set_single(self.settings.single);
            self.form_folder(ui);
            ui.set_busy(false);
            ui.set_batch_text(input.urls.join("\n").into());
            ui.invoke_open_batch();
        }
        ui.set_warning(hint.into());
    }
    fn action(&mut self, ui: &App, service: &Service, root: &Path, cmd: &str, id: &str) {
        if self.automation.action(ui, service, cmd, id) {
            return;
        }
        if self.web.action(ui, service, cmd) {
            return;
        }
        match cmd {
            "feed-edit" => self.discovery.edit(ui),
            "feed-refresh" => self.discovery.refresh(ui, service),
            "feed-use-default" => self.discovery.use_default(ui, service),
            #[cfg(windows)]
            "system-status" | "login-enable" | "login-disable" | "associate-enable"
            | "associate-disable" | "default-apps" => {
                windows_integration::action(ui, cmd);
            }
            "reload-ip-filter" if !ui.get_busy() => {
                let enabled = ui.get_ip_filter_on();
                let raw_path = ui.get_ip_filter_path();
                let path = (!raw_path.trim().is_empty()).then(|| PathBuf::from(raw_path.trim()));
                let blocked_ips = advanced_settings::blocked_list(ui);
                self.reloading_filter = true;
                ui.set_warning("正在重新加载 IP 过滤规则…".into());
                service.send(Command::ReloadIpFilter {
                    enabled,
                    path,
                    blocked_ips,
                });
            }
            "sort" => {
                if let Ok(col) = id.parse::<i32>() {
                    if ui.get_sort_col() == col {
                        ui.set_sort_desc(!ui.get_sort_desc());
                    } else {
                        ui.set_sort_col(col);
                        // 名称(1)、状态(4)、剩余时间(7)默认升序，其余数值列默认降序
                        ui.set_sort_desc(!matches!(col, 1 | 4 | 7));
                    }
                    self.render(ui);
                    ui.invoke_scroll_to(0);
                    if ui.get_selected_filter() == 4 && col != 0 {
                        ui.set_info("已完成历史当前仅按页内排序（翻页切换批次）".into());
                    }
                }
            }
            "win-min" => {
                ui.window().set_minimized(true);
            }
            "win-max" => {
                let next = !ui.window().is_maximized();
                ui.window().set_maximized(next);
                ui.set_is_maximized(next);
            }
            "settings-back" if !ui.get_busy() => {
                ui.set_warning("".into());
                ui.set_modal(0);
            }
            "about" if !ui.get_busy() && !ui.get_refreshing() => {
                if ui.get_modal() != 3 {
                    self.action(ui, service, root, "settings", "");
                }
                ui.set_section(16);
                ui.set_warning("".into());
            }
            "settings" => {
                if cfg!(feature = "bt")
                    && let Err(e) = self.discovery.open(ui, service)
                {
                    ui.set_info(e.into());
                    return;
                }
                ui.set_section(15);
                ui.set_proxy_mode(match self.proxy.as_str() {
                    "" => 0,
                    "direct" => 1,
                    _ => 2,
                });
                ui.set_proxy(if ui.get_proxy_mode() == 2 {
                    self.proxy.clone().into()
                } else {
                    "".into()
                });
                ui.set_categorize(self.settings.categorize);
                ui.set_notify(self.settings.notify);
                ui.set_reveal(self.settings.reveal);
                ui.set_slots(self.settings.concurrent.to_string().into());
                ui.set_range_limit(self.settings.range_limit.to_string().into());
                ui.set_speed_limit(self.settings.global_kib.to_string().into());
                ui.set_retries(self.settings.retries.to_string().into());
                transfer_settings::load(ui, &self.settings);
                preferences::load(ui, root, self.settings.desktop, &self.destinations);
                advanced_settings::load(ui, root, self);
                seeding_settings::load(ui, &self.settings.seeding);
                ui.set_config_file(
                    ofdown::config::config_path(root)
                        .to_string_lossy()
                        .as_ref()
                        .into(),
                );
                #[cfg(windows)]
                windows_integration::action(ui, "system-status");
                ui.set_single(self.settings.single);
                ui.set_warning("".into());
                ui.set_busy(false);
                ui.set_modal(3);
            }
            "limit" => {
                let Some(j) = self.jobs.iter().find(|j| j.id == id) else {
                    return;
                };
                self.limit_id = j.id.clone();
                ui.set_speed_limit(j.limit_kib.to_string().into());
                ui.set_limit_name(j.name.clone().into());
                ui.set_warning("".into());
                ui.set_busy(false);
                ui.set_modal(5);
            }
            "save" if !ui.get_busy() => {
                let Ok(kib) = ui.get_speed_limit().trim().parse::<u32>() else {
                    ui.set_section(0);
                    ui.set_warning("请输入非负整数，0 表示不限速".into());
                    return;
                };
                if ui.get_modal() == 3 {
                    let (queue, rate_plan) = match transfer_settings::queue(ui, self.settings.queue)
                        .and_then(|queue| {
                            transfer_settings::rate(ui, self.settings.rate_plan)
                                .map(|rate| (queue, rate))
                        }) {
                        Ok(prefs) => prefs,
                        Err(e) => {
                            ui.set_warning(e.into());
                            return;
                        }
                    };
                    let (desktop, destinations) =
                        match preferences::read(ui, root, &self.destinations) {
                            Ok(values) => values,
                            Err(e) => {
                                ui.set_warning(e.into());
                                return;
                            }
                        };
                    let proxy = match ui.get_proxy_mode() {
                        0 => String::new(),
                        1 => "direct".into(),
                        _ => {
                            let raw = ui.get_proxy().trim().to_owned();
                            if raw.is_empty() || raw == "direct" {
                                ui.set_section(1);
                                ui.set_warning("请填写手动代理地址".into());
                                return;
                            }
                            raw
                        }
                    };
                    let (network, credentials, logging, keep_http_password, keep_bt_password) =
                        match advanced_settings::read(ui, root, self, &proxy) {
                            Ok(values) => values,
                            Err(e) => {
                                ui.set_warning(e.into());
                                return;
                            }
                        };
                    let seeding = match seeding_settings::read(ui) {
                        Ok(values) => values,
                        Err(e) => {
                            ui.set_warning(e.into());
                            return;
                        }
                    };
                    let settings = Settings {
                        categorize: ui.get_categorize(),
                        notify: ui.get_notify(),
                        reveal: ui.get_reveal(),
                        global_kib: kib,
                        single: ui.get_single(),
                        concurrent: ui.get_slots().trim().parse().unwrap_or(0),
                        range_limit: ui.get_range_limit().trim().parse().unwrap_or(0),
                        retries: ui.get_retries().trim().parse().unwrap_or(255),
                        queue,
                        rate_plan,
                        desktop,
                        logging,
                        network,
                        seeding,
                    };
                    if let Err(e) = settings.clone().validate() {
                        ui.set_section(0);
                        ui.set_warning(e.into());
                        return;
                    }
                    let discovery = if cfg!(feature = "bt") {
                        if ui.get_refreshing() {
                            return;
                        }
                        match self.discovery.read(ui) {
                            Ok(p) => Some(Box::new(p)),
                            Err(e) => {
                                ui.set_warning(e.into());
                                return;
                            }
                        }
                    } else {
                        None
                    };
                    ui.set_busy(true);
                    service.send(Command::SaveProfile {
                        settings,
                        proxy,
                        discovery,
                        destinations: Box::new(destinations),
                        credentials: Box::new(credentials),
                        keep_http_password,
                        keep_bt_password,
                    });
                } else if ui.get_modal() == 5 {
                    ui.set_busy(true);
                    service.send(Command::Limit(self.limit_id.clone(), kib));
                }
            }
            "batch" => {
                self.form_folder(ui);
                ui.set_single(self.settings.single);
                ui.set_busy(false);
                ui.set_batch_text("".into());
                ui.set_warning("".into());
                ui.invoke_open_batch();
            }
            "clear-recent" => {
                let text = match self.recent.clear(root) {
                    Ok(()) => "最近目录已清空".to_owned(),
                    Err(err) => err,
                };
                self.recent.show(ui);
                ui.set_warning(text.into());
            }
            "count" => ui.set_warning(batch_hint(&ui.get_batch_text()).into()),
            "new" => self.new_form(ui, String::new()),
            "browser" | "system-open" if ui.get_modal() == 0 && !ui.get_busy() => {
                self.new_form(ui, id.into());
                ui.set_warning(
                    if cmd == "browser" {
                        "来自浏览器 · 请核对下载地址。未带入登录信息。"
                    } else {
                        "来自系统关联 · 请核对种子来源和保存目录。"
                    }
                    .into(),
                );
            }
            "sample" => {
                self.new_form(ui, sample::URL.into());
                ui.set_checksum(sample::HASH.into());
                ui.set_warning("本地生成 16 MiB 文件，可切换自动分段和单流对比。".into());
            }
            "paste" => match arboard::Clipboard::new().and_then(|mut cb| cb.get_text()) {
                Ok(text) => self.paste(ui, &text),
                Err(_) => ui.set_info("无法读取剪贴板文本，请先复制下载链接".into()),
            },
            #[cfg(feature = "smoke")]
            "paste-test" => self.paste(ui, id),
            "schedule" => {
                ui.set_scheduled(true);
                let time = chrono::Local::now() + chrono::Duration::hours(1);
                ui.set_start_time(time.format("%Y-%m-%d %H:%M").to_string().into());
                ui.set_warning("按本地时间开始，请保持 OFDown 运行。错过时间后需手动继续。".into());
            }
            "guess" => {
                ui.set_public_magnet(false);
                source_hint(ui, &ui.get_url());
                ui.set_warning("".into());
                if ui.get_url() != sample::URL && ui.get_checksum() == sample::HASH {
                    ui.set_warning("".into());
                    ui.set_checksum("".into());
                }
                let guess = suggested_name(&ui.get_url());
                if ui.get_filename().is_empty() || ui.get_filename().as_str() == self.last_guess {
                    ui.set_filename(guess.clone().into())
                }
                self.last_guess = guess;
            }
            "torrent-back" if !ui.get_busy() => {
                self.torrent.close(ui);
                ui.set_warning("".into());
                ui.set_modal(1);
            }
            "torrent-filter" | "torrent-parent" | "torrent-folder" | "torrent-file"
            | "torrent-all" | "torrent-none" | "torrent-invert"
                if !ui.get_busy() =>
            {
                self.torrent.action(ui, cmd, id);
            }
            "submit" | "torrent-start" | "torrent-add" if !ui.get_busy() => {
                if cmd == "submit"
                    && ui.get_modal() == 1
                    && parse_source(&ui.get_url()).is_ok_and(|(kind, _)| kind.p2p())
                {
                    self.torrent.open(ui, service);
                    return;
                }
                let at = if ui.get_scheduled() {
                    match ofdown::parse_schedule(&ui.get_start_time()) {
                        Ok(at) => Some(at),
                        Err(e) => {
                            ui.set_warning(e.into());
                            return;
                        }
                    }
                } else {
                    None
                };
                ui.set_busy(true);
                if ui.get_modal() == 4 {
                    service.send(
                        Command::Batch {
                            urls: ui.get_batch_text().to_string(),
                            folder: PathBuf::from(ui.get_folder().trim()),
                            single: ui.get_single(),
                        }
                        .at(at),
                    );
                    return;
                }
                let url = ui.get_url().to_string();
                let name = ui.get_filename().to_string();
                let folder = PathBuf::from(ui.get_folder().trim());
                let expected = ui.get_checksum().to_string();
                let command = if ui.get_modal() == 11 {
                    let Some(selection) = self.torrent.selection() else {
                        ui.set_busy(false);
                        return;
                    };
                    Command::AddBt {
                        url,
                        name,
                        folder,
                        expected,
                        selection,
                        public: ui.get_public_magnet(),
                        paused: cmd == "torrent-add",
                    }
                } else if ui.get_public_magnet() && ui.get_protocol() == "磁力链接" {
                    Command::PublicMagnet {
                        url,
                        name,
                        folder,
                        expected,
                    }
                } else if ui.get_protocol() == "HTTP"
                    && !ui.get_single()
                    && !ui.get_task_ranges().trim().is_empty()
                {
                    let raw = ui.get_task_ranges();
                    let Ok(range_limit @ 2..=32) = raw.trim().parse::<u8>() else {
                        ui.set_busy(false);
                        ui.set_warning("分段上限需为 2–32，留空则跟随全局设置。".into());
                        return;
                    };
                    Command::AddHttp {
                        range_limit,
                        url,
                        name,
                        folder,
                        expected,
                    }
                } else if matches!(ui.get_protocol().as_str(), "HTTP" | "HLS 点播")
                    && (!self.pending_referrer.is_empty()
                        || !self.pending_mime.is_empty()
                        || self.pending_file_size.is_some())
                {
                    let referrer = std::mem::take(&mut self.pending_referrer);
                    let expected_mime = std::mem::take(&mut self.pending_mime);
                    let expected_size = self.pending_file_size.take();
                    Command::AddBrowser {
                        single: ui.get_single(),
                        url,
                        name,
                        folder,
                        expected,
                        referrer,
                        full_referrer: false,
                        expected_mime,
                        expected_size,
                    }
                } else {
                    Command::Add {
                        single: ui.get_single(),
                        url,
                        name,
                        folder,
                        expected,
                    }
                };
                service.send(command.at(at));
            }
            "select" => {
                self.selected = id.to_string();
                self.anchor = id.to_string();
                self.checked.clear();
                self.checked.insert(id.to_string());
                self.render(ui);
            }
            "toggle-check" => {
                let key = id.to_string();
                if self.checked.contains(&key) {
                    self.checked.remove(&key);
                    if self.selected == key {
                        self.selected = self
                            .visible
                            .iter()
                            .find(|k| self.checked.contains(*k))
                            .cloned()
                            .unwrap_or_default();
                    }
                } else {
                    self.checked.insert(key.clone());
                    self.selected = key.clone();
                    self.anchor = key;
                }
                self.render(ui);
            }
            "select-range" => {
                let target = id.to_string();
                let a = self
                    .visible
                    .iter()
                    .position(|k| *k == self.anchor)
                    .or_else(|| self.visible.iter().position(|k| *k == self.selected))
                    .unwrap_or(0);
                if let Some(b) = self.visible.iter().position(|k| *k == target) {
                    let (start, end) = if a <= b { (a, b) } else { (b, a) };
                    self.checked.clear();
                    for k in &self.visible[start..=end] {
                        self.checked.insert(k.clone());
                    }
                    self.selected = target;
                }
                self.render(ui);
            }
            "toggle-all" => {
                let all = !self.visible.is_empty()
                    && self.visible.iter().all(|k| self.checked.contains(k));
                self.checked.clear();
                if !all {
                    for k in &self.visible {
                        self.checked.insert(k.clone());
                    }
                } else {
                    self.selected.clear();
                    self.anchor.clear();
                }
                self.render(ui);
            }
            "select-all" => {
                self.checked.clear();
                for k in &self.visible {
                    self.checked.insert(k.clone());
                }
                self.render(ui);
            }
            "select-clear" => {
                self.checked.clear();
                if !self.selected.is_empty() && self.visible.contains(&self.selected) {
                    self.checked.insert(self.selected.clone());
                    self.anchor = self.selected.clone();
                } else {
                    self.selected.clear();
                    self.anchor.clear();
                }
                self.render(ui);
            }
            "context-open" => {
                let key = id.to_string();
                if !self.checked.contains(&key) {
                    self.checked.clear();
                    self.checked.insert(key.clone());
                }
                self.selected = key.clone();
                self.anchor = key;
                self.render(ui);
            }
            "pause-selected" => {
                let visible_set: HashSet<&str> = self.visible.iter().map(String::as_str).collect();
                let ids: Vec<String> = self
                    .jobs
                    .iter()
                    .filter(|j| {
                        self.checked.contains(&j.id)
                            && visible_set.contains(j.id.as_str())
                            && Bulk::Pause.accepts(j)
                    })
                    .map(|j| j.id.clone())
                    .collect();
                if ids.is_empty() {
                    return;
                }
                if ids.len() == 1 {
                    self.action(ui, service, root, "act", &ids[0]);
                } else {
                    let count = ids.len();
                    self.ask(
                        ui,
                        Pending::Bulk(Bulk::Pause, ids),
                        "暂停选中的任务？",
                        format!("将暂停已选中的 {count} 个任务。定时会取消，已下载进度会保留。"),
                        "暂停",
                    );
                }
            }
            "resume-selected" => {
                let visible_set: HashSet<&str> = self.visible.iter().map(String::as_str).collect();
                let mut resume_ids = Vec::new();
                let mut retry_ids = Vec::new();
                for j in &self.jobs {
                    if !self.checked.contains(&j.id) || !visible_set.contains(j.id.as_str()) {
                        continue;
                    }
                    if Bulk::Resume.accepts(j) {
                        resume_ids.push(j.id.clone());
                    } else if Bulk::Retry.accepts(j) {
                        retry_ids.push(j.id.clone());
                    }
                }
                let total = resume_ids.len() + retry_ids.len();
                if total == 0 {
                    return;
                }
                if total == 1 {
                    let single_id = resume_ids
                        .first()
                        .or_else(|| retry_ids.first())
                        .unwrap()
                        .clone();
                    self.action(ui, service, root, "act", &single_id);
                } else {
                    self.ask(
                        ui,
                        Pending::BulkResume(resume_ids, retry_ids),
                        "继续选中的任务？",
                        format!("将按队列顺序继续或重试已选中的 {total} 个任务。"),
                        "继续",
                    );
                }
            }
            "delete-selected" => {
                let visible_set: HashSet<&str> = self.visible.iter().map(String::as_str).collect();
                let mut deletable = Vec::new();
                let mut done_n = 0usize;
                let mut incomplete_n = 0usize;
                let mut active_n = 0usize;
                for j in &self.jobs {
                    if !self.checked.contains(&j.id) || !visible_set.contains(j.id.as_str()) {
                        continue;
                    }
                    if Bulk::Remove.accepts(j) {
                        if j.phase == Phase::Done {
                            done_n += 1;
                        } else {
                            incomplete_n += 1;
                        }
                        deletable.push(j.id.clone());
                    } else {
                        active_n += 1;
                    }
                }
                if deletable.is_empty() {
                    if active_n > 0 {
                        ui.set_info("选中的任务正在进行中或做种中，请先暂停/停止后再删除".into());
                    }
                    return;
                }
                if deletable.len() == 1 && active_n == 0 {
                    self.action(ui, service, root, "remove", &deletable[0]);
                } else {
                    let mut body = format!("将删除 {count} 个任务", count = deletable.len());
                    if done_n > 0 && incomplete_n > 0 {
                        body.push_str(&format!(
                            "（已完成 {done_n} 项保留磁盘文件，未完成 {incomplete_n} 项清理临时数据）"
                        ));
                    } else if done_n > 0 {
                        body.push_str("，磁盘上的已完成文件会保留");
                    } else {
                        body.push_str("并清理未完成的临时数据");
                    }
                    if active_n > 0 {
                        body.push_str(&format!("。已跳过 {active_n} 个进行中任务，请先暂停后再删"));
                    }
                    body.push('。');
                    self.ask(
                        ui,
                        Pending::Bulk(Bulk::Remove, deletable),
                        "删除选中的任务？",
                        body,
                        "删除",
                    );
                }
            }
            "previous" | "next" => {
                if let Some(index) = self.visible.iter().position(|key| *key == self.selected) {
                    let next = if cmd == "previous" {
                        index.saturating_sub(1)
                    } else {
                        (index + 1).min(self.visible.len() - 1)
                    };
                    self.selected = self.visible[next].clone();
                    self.anchor = self.selected.clone();
                    self.checked.clear();
                    self.checked.insert(self.selected.clone());
                    self.render(ui);
                    ui.invoke_scroll_to(next as i32);
                }
            }
            "filter" | "page-next" | "page-prev" => {
                let page = match cmd {
                    "page-next" => (self.history.filter.page + 1).min(self.history.pages() - 1),
                    "page-prev" => self.history.filter.page.saturating_sub(1),
                    _ => 0,
                };
                let wanted = HistoryFilter {
                    query: ui.get_query().trim().to_lowercase(),
                    kind: ui.get_kind().to_string(),
                    oldest: ui.get_oldest(),
                    page,
                };
                self.selected.clear();
                self.checked.clear();
                self.anchor.clear();
                service.send(Command::History(wanted));
                self.render(ui);
                ui.invoke_scroll_to(0);
            }
            "bulk" => {
                let (action, title, label, detail) = match id {
                    "pause" => (
                        Bulk::Pause,
                        "暂停所选范围的任务？",
                        "暂停",
                        "定时会取消，临时文件会保留。",
                    ),
                    "resume" => (
                        Bulk::Resume,
                        "继续所选范围的任务？",
                        "继续",
                        "将按队列顺序连接下载来源。",
                    ),
                    "retry" => (
                        Bulk::Retry,
                        "重试所选范围的任务？",
                        "重试",
                        "将重新连接下载来源并核对本地进度。",
                    ),
                    "clear" => (
                        Bulk::Clear,
                        "移除完成记录？",
                        "移除记录",
                        "磁盘上的文件和其他页的记录会保留。",
                    ),
                    _ => return,
                };
                let visible: std::collections::HashSet<_> = self.visible.iter().collect();
                let ids: Vec<_> = self
                    .jobs
                    .iter()
                    .filter(|j| visible.contains(&j.id) && action.accepts(j))
                    .map(|j| j.id.clone())
                    .collect();
                if ids.is_empty() {
                    ui.set_modal(0);
                    return;
                }
                let count = ids.len();
                self.ask(
                    ui,
                    Pending::Bulk(action, ids),
                    title,
                    format!("本次只处理当前列表中的 {count} 项。{detail}"),
                    label,
                );
            }
            "theme" => {
                if let Err(err) = ofdown::config::write_dark_theme(root, ui.get_dark()) {
                    ui.set_warning(err.into());
                }
            }
            "config-reveal" => {
                let target = ofdown::config::config_path(root);
                if let Err(err) = completion::reveal(&target) {
                    ui.set_warning(err.into());
                }
            }
            "config-copy-path" => {
                let text = ofdown::config::config_path(root)
                    .to_string_lossy()
                    .into_owned();
                let copied = arboard::Clipboard::new()
                    .and_then(|mut cb| cb.set_text(text))
                    .is_ok();
                ui.set_warning(
                    if copied {
                        "已复制配置文件路径"
                    } else {
                        "无法写入剪贴板"
                    }
                    .into(),
                );
            }
            "double-click" => {
                let Some(job) = self.jobs.iter().find(|j| j.id == id) else {
                    return;
                };
                let preferences = self.settings.desktop;
                if (job.phase == Phase::Done && preferences.done_double_reveal)
                    || (matches!(
                        job.phase,
                        Phase::Paused | Phase::Running | Phase::Connecting
                    ) && preferences.active_double_pause
                        && !job.needs_restart())
                {
                    self.action(ui, service, root, "act", id);
                }
            }
            "confirm" => {
                ui.set_modal(0);
                match self.pending.take() {
                    Some(Pending::Bulk(action, ids)) => {
                        if action == Bulk::Remove || action == Bulk::Clear {
                            for id in &ids {
                                self.checked.remove(id);
                            }
                        }
                        service.send(Command::Bulk(action, ids));
                    }
                    Some(Pending::BulkResume(resume_ids, retry_ids)) => {
                        if !resume_ids.is_empty() {
                            service.send(Command::Bulk(Bulk::Resume, resume_ids));
                        }
                        if !retry_ids.is_empty() {
                            service.send(Command::Bulk(Bulk::Retry, retry_ids));
                        }
                    }
                    Some(Pending::Remove(key)) => {
                        self.checked.remove(&key);
                        service.send(Command::Remove(key));
                    }
                    Some(Pending::Pause(key)) => service.send(Command::Toggle(key)),
                    Some(Pending::PublicMagnet(key)) => {
                        service.send(Command::SetPublicMagnet(key, true))
                    }
                    Some(Pending::Exit) => {
                        let _ = slint::quit_event_loop();
                    }
                    Some(Pending::Hide) => {
                        self.hide_seen = true;
                        self.hidden_in_tray = true;
                        let _ = ui.hide();
                    }
                    None => {}
                }
            }
            _ => {
                let Some(j) = self.jobs.iter().find(|j| j.id == id).cloned() else {
                    return;
                };
                match cmd {
                    "priority" => service.send(Command::Prioritize(j.id)),
                    "switch-mode" => service.send(Command::SetSingle(j.id, !j.single)),
                    "toggle-upload" => {
                        service.send(Command::SetUploadAllowed {
                            id: j.id,
                            allowed: !j.allow_upload,
                        });
                    }
                    "seed-start" => service.send(Command::Seed(j.id)),
                    "act" if j.is_seeding_task() && j.phase != Phase::Done => {
                        service.send(Command::StopSeed(j.id));
                    }
                    "magnet-sources" if j.can_change_magnet_sources() => {
                        if j.public_magnet {
                            service.send(Command::SetPublicMagnet(j.id, false));
                        } else {
                            self.ask(ui,Pending::PublicMagnet(j.id),"确认这是公开磁链？",
                                "继续下载时，允许在获取元数据前将信息哈希发给已配置的补充来源。私有资源请保持关闭。此选择只影响当前任务。".into(),
                                "允许提前找源");
                        }
                    }
                    "act" if j.phase == Phase::Done => {
                        if let Err(e) = completion::reveal(&j.target()) {
                            ui.set_info(e.into());
                        }
                    }
                    "path" if j.phase == Phase::Done => {
                        let copied = arboard::Clipboard::new()
                            .and_then(|mut cb| {
                                cb.set_text(j.target().to_string_lossy().into_owned())
                            })
                            .is_ok();
                        ui.set_info(
                            if copied {
                                "已复制文件路径"
                            } else {
                                "无法写入剪贴板"
                            }
                            .into(),
                        );
                    }
                    "open-bt-peers" => {
                        if !self.selected.is_empty() {
                            ui.set_modal(10);
                        }
                    }
                    "folder" => {
                        if let Err(e) = completion::open_folder(&j.folder) {
                            ui.set_info(e.into());
                        }
                    }
                    "hash"
                        if !j.digest.is_empty()
                            && (j.phase == Phase::Done || j.message.contains("SHA-256")) =>
                    {
                        let ok = arboard::Clipboard::new()
                            .and_then(|mut c| c.set_text(&j.digest))
                            .is_ok();
                        ui.set_info(
                            if ok {
                                "已复制实际 SHA-256"
                            } else {
                                "无法写入剪贴板"
                            }
                            .into(),
                        );
                    }
                    "act" if j.needs_restart() && j.phase == Phase::Running => self.ask(
                        ui,
                        Pending::Pause(j.id),
                        "暂停后可能要重新下载",
                        format!(
                            "此来源无法安全续传。暂停后已下载的 {} 会保留，但无法直接接续。",
                            size(j.bytes)
                        ),
                        "仍然暂停",
                    ),
                    "act" if j.needs_restart() => {
                        let raw = j.restart_source().unwrap_or_default();
                        self.new_form(ui, raw);
                        ui.set_folder(
                            j.restart_folder(self.settings.categorize)
                                .to_string_lossy()
                                .as_ref()
                                .into(),
                        );
                        ui.set_checksum(j.expected.into());
                        ui.set_filename(j.name.into());
                        ui.set_single(j.single);
                        if j.range_limit != 0 {
                            ui.set_task_ranges(j.range_limit.to_string().into());
                        }
                        ui.set_warning("新任务将从头开始。原任务和已下载的部分会保留。".into());
                    }
                    "act" => {
                        self.selected = j.id.clone();
                        service.send(Command::Toggle(j.id));
                    }
                    "remove" if j.phase == Phase::Done => self.ask(
                        ui,
                        Pending::Remove(j.id),
                        "移除记录？",
                        format!("{} 会保留在磁盘上。", j.name),
                        "移除记录",
                    ),
                    "remove" => self.ask(
                        ui,
                        Pending::Remove(j.id),
                        "取消下载？",
                        format!("将移除 {} 并清理 {} 的临时数据。", j.name, size(j.bytes)),
                        "取消下载",
                    ),
                    _ => {}
                }
            }
        }
    }
}

fn batch_hint(text: &str) -> String {
    match batch_urls(text) {
        Err(e) => e,
        Ok(urls) => format!(
            "将创建 {} 个任务，已忽略 {} 条重复链接",
            urls.len(),
            text.lines().filter(|l| !l.trim().is_empty()).count() - urls.len()
        ),
    }
}
#[cfg(windows)]
type NativeTrayIcon = TrayIcon;
#[cfg(unix)]
type NativeTrayIcon = completion::TrayIcon;

/// 管理系统托盘图标的延迟创建与动态显隐，确保隐藏到后台后始终可恢复。
#[derive(Default)]
struct TrayState(std::cell::OnceCell<Option<NativeTrayIcon>>);

impl TrayState {
    fn ensure(&self, ui: &App) -> Option<&NativeTrayIcon> {
        let icon = self.0.get_or_init(|| tray(ui)).as_ref()?;
        #[cfg(windows)]
        let _ = icon.set_visible(true);
        Some(icon)
    }

    fn sync(&self, ui: &App, visible: bool) -> Option<&NativeTrayIcon> {
        if visible {
            return self.ensure(ui);
        }
        #[cfg(windows)]
        if let Some(icon) = self.0.get().and_then(Option::as_ref) {
            let _ = icon.set_visible(false);
        }
        None
    }

    fn icon(&self) -> Option<&NativeTrayIcon> {
        self.0.get().and_then(Option::as_ref)
    }
}

#[cfg(windows)]
fn allow_existing_foreground() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    // SAFETY: 标准 Win32 进程级调用，用于在单实例唤醒前向已有实例移交前台激活权。
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

#[cfg(not(windows))]
fn allow_existing_foreground() {}

/// 在 Windows 上查找 OFDown 主窗口句柄（排除托盘隐藏窗口）。
#[cfg(windows)]
fn find_main_window(
    skip: windows_sys::Win32::Foundation::HWND,
) -> windows_sys::Win32::Foundation::HWND {
    use windows_sys::{
        Win32::{
            Foundation::{HWND, LPARAM},
            UI::WindowsAndMessaging::{
                EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId,
            },
        },
        core::BOOL,
    };

    struct Search {
        pid: u32,
        skip: HWND,
        found: HWND,
    }

    unsafe extern "system" fn inspect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam 在 EnumWindows 同步返回前始终指向有效的栈上 Search 实例。
        let search = unsafe { &mut *(lparam as *mut Search) };
        if hwnd == search.skip {
            return 1;
        }
        let mut pid = 0u32;
        // SAFETY: GetWindowThreadProcessId 写入栈上有效的 pid 变量。
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != search.pid {
            return 1;
        }
        // SAFETY: 仅查询当前句柄的 owner 关系，不解引用返回值。
        if !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null() {
            return 1;
        }
        let mut title = [0u16; 64];
        // SAFETY: title 为有效定长 UTF-16 缓冲区，长度显式传入。
        let len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
        if len > 0 && String::from_utf16_lossy(&title[..len as usize]).starts_with("OFDown") {
            search.found = hwnd;
            return 0;
        }
        1
    }

    let mut search = Search {
        pid: std::process::id(),
        skip,
        found: std::ptr::null_mut(),
    };
    // SAFETY: 回调与栈上 search 在本次同步枚举调用期间有效。
    unsafe {
        EnumWindows(Some(inspect), std::ptr::from_mut(&mut search) as LPARAM);
    }
    search.found
}

/// 在 Windows 上将目标窗口还原并强力提到屏幕最前方激活（突破后台进程前台锁）。
#[cfg(windows)]
fn bring_hwnd_to_front(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::{
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::{
            Input::KeyboardAndMouse::SetActiveWindow,
            WindowsAndMessaging::{
                BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, HWND_NOTOPMOST,
                HWND_TOPMOST, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE,
                SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos,
                ShowWindow, SwitchToThisWindow,
            },
        },
    };

    if hwnd.is_null() {
        return false;
    }

    // SAFETY: 所有调用均针对当前进程已校验的非空顶层窗口句柄，线程输入附加与分离严格成对执行。
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else if IsWindowVisible(hwnd) == 0 {
            ShowWindow(hwnd, SW_SHOW);
        }

        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() == hwnd {
            BringWindowToTop(hwnd);
            return true;
        }

        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let target_tid = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
        let fg_tid = if !fg.is_null() && fg != hwnd {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        } else {
            0
        };

        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, 1) != 0;

        // 先短暂提升至置顶层拉到浏览器上方并激活焦点，随后恢复普通层级，避免后续永久遮挡其他软件。
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        SetActiveWindow(hwnd);
        SetWindowPos(
            hwnd,
            HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );

        if attached_target {
            AttachThreadInput(cur_tid, target_tid, 0);
        }
        if attached_fg {
            AttachThreadInput(cur_tid, fg_tid, 0);
        }

        if GetForegroundWindow() != hwnd {
            SwitchToThisWindow(hwnd, 1);
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(hwnd);
        }

        GetForegroundWindow() == hwnd
    }
}

/// 在 Windows 上将已显示或刚恢复的主窗口还原并提到屏幕最前方激活。
#[cfg(windows)]
fn focus_main_window(tray_icon: Option<&TrayIcon>) {
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindowVisible},
    };

    let skip_raw = tray_icon
        .map(|icon| icon.window_handle() as usize)
        .unwrap_or(0);
    let hwnd = find_main_window(skip_raw as HWND);
    let _ = bring_hwnd_to_front(hwnd);
    // 窗口刚从托盘恢复或浏览器取消下载瞬间可能发生短暂焦点竞争，80ms 后若仍未处于前台再补做一次置前。
    slint::Timer::single_shot(std::time::Duration::from_millis(80), move || {
        let hwnd = find_main_window(skip_raw as HWND);
        if hwnd.is_null() {
            return;
        }
        // SAFETY: 仅对当前进程重新枚举到的有效句柄查询状态。
        let should_retry = unsafe {
            IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 && GetForegroundWindow() != hwnd
        };
        if should_retry {
            bring_hwnd_to_front(hwnd);
        }
    });
}

#[cfg(not(windows))]
fn focus_main_window(_tray_icon: Option<&NativeTrayIcon>) {}

#[cfg(unix)]
fn tray(_: &App) -> Option<completion::TrayIcon> {
    None
}

#[cfg(windows)]
fn tray(ui: &App) -> Option<TrayIcon> {
    let show = MenuItem::new("打开 OFDown", true, None);
    let exit = MenuItem::new("保存进度并退出", true, None);
    let menu = Menu::with_items(&[&show, &exit]).ok()?;
    let mut pixels = Vec::new();
    for y in 0..32i32 {
        for x in 0..32i32 {
            let white = (14..=17).contains(&x) && (5..=20).contains(&y)
                || (7..=24).contains(&x) && (19..=22).contains(&(y + (x - 16).abs()))
                || (6..=25).contains(&x) && (25..=27).contains(&y);
            let c = if white { 255 } else { 15 };
            pixels.extend([c, c, c, 255]);
        }
    }
    let tray = TrayIconBuilder::new()
        .with_tooltip("OFDown")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_icon(tray_icon::Icon::from_rgba(pixels, 32, 32).ok()?)
        .build()
        .ok()?;
    let exit_id = exit.id().clone();
    let weak = ui.as_weak();
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let quit = e.id == exit_id;
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if quit {
                ui.invoke_execute("exit".into(), "".into());
            } else {
                ui.invoke_execute("tray-show".into(), "".into());
            }
        });
    }));
    let weak = ui.as_weak();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if matches!(
            e,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        ) {
            let _ = weak.upgrade_in_event_loop(|ui| {
                ui.invoke_execute("tray-show".into(), "".into());
            });
        }
    }));
    Some(tray)
}

pub fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let open = if args.first().is_some_and(|arg| arg == "--open") {
        let source = args
            .get(1)
            .and_then(|arg| arg.to_str())
            .filter(|_| args.len() == 2)
            .filter(|arg| parse_source(arg).is_ok_and(|(protocol, _)| protocol.p2p()))
            .ok_or("请选择本地 .torrent 文件或有效的 BT v1 磁力链接")?;
        Some(source.to_owned())
    } else {
        None
    };
    let login = args.first().is_some_and(|arg| arg == "--login");
    let root = ofdown::data_folder();
    let ui = App::new().map_err(|e| e.to_string())?;
    ui.set_windows(cfg!(windows));
    ui.set_windows_desktop(cfg!(windows));
    ui.set_bt_enabled(cfg!(feature = "bt"));
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    let shortcut = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    ui.set_shortcut_key(shortcut.into());
    ui.set_build_info(format!("{} {}", std::env::consts::OS, std::env::consts::ARCH).into());
    let mailbox = Arc::new(Mutex::new(Vec::<Snapshot>::new()));
    let queue = mailbox.clone();
    let weak = ui.as_weak();
    let started = Service::incremental(root.clone(), move |snap| {
        let mut q = queue.lock().unwrap();
        let notify = q.is_empty();
        if let Some(row) = &snap.changed {
            if let Some(prior) = q
                .iter_mut()
                .rev()
                .take_while(|s| s.changed.is_some())
                .find(|s| s.changed.as_ref().is_some_and(|j| j.id == row.id))
            {
                *prior = snap;
                return;
            }
            if q.len() >= 128 {
                return;
            }
        } else {
            // A complete snapshot subsumes pending rows. Retain acknowledgements
            // and fresh notifications while a native file chooser is open.
            q.retain(|s| {
                s.saved || !s.error.is_empty() || s.created.is_some() || s.finished.is_some()
            });
            if q.len() >= 128 {
                let pos = q.iter().position(|s| s.finished.is_some()).unwrap_or(0);
                q.remove(pos);
            }
        }
        q.push(snap);
        drop(q);
        if notify {
            let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_refresh());
        }
    });
    let service = match started {
        Ok(service) => Rc::new(service),
        Err(err) => {
            if login && err.contains("已经在运行") {
                return Ok(());
            }
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            allow_existing_foreground();
            let delivered = if let Some(open) = open.as_deref() {
                rt.block_on(ofdown::bridge::open_bt(&root, open))
            } else {
                rt.block_on(ofdown::bridge::activate(&root))
            };
            if delivered {
                return Ok(());
            }
            if open.is_some() && err.contains("已经在运行") {
                return Err(
                    "OFDown 正在处理另一项操作。请关闭弹窗后重新打开该种子或磁力链接。".into(),
                );
            }
            return Err(err);
        }
    };
    let initial = service.initial_settings();
    let destinations = service.initial_destinations();
    let recent = preferences::RecentFolders::load(&root, initial.desktop.recent_folders);
    let folder = recent.initial(&destinations);
    ui.set_folder(folder.to_string_lossy().as_ref().into());
    ui.set_disk(dir_space(folder).into());
    recent.show(&ui);
    ui.set_config_file(
        ofdown::config::config_path(&root)
            .to_string_lossy()
            .as_ref()
            .into(),
    );
    ui.set_dark(ofdown::config::read_dark_theme(&root));
    ui.set_info(format!("{shortcut} + N   新建下载      ·      {shortcut} + V   粘贴链接").into());
    ui.on_destination_preview(|base, name, group| {
        let guess = suggested_name(&name);
        let options = SaveOptions {
            category_group: group.to_string(),
            ..Default::default()
        };
        options
            .preview(
                Path::new(base.trim()),
                if guess.is_empty() { &name } else { &guess },
                true,
            )
            .to_string_lossy()
            .as_ref()
            .into()
    });
    let tray_state = Rc::new(TrayState::default());
    let close_tray = tray_state.clone();
    let exec_tray = tray_state.clone();
    // 仅在显式要求托盘启动且系统托盘图标创建成功时隐藏主窗口，避免启动后无法恢复。
    let start_in_tray = cfg!(windows)
        && args.first().is_some_and(|arg| arg == "--tray")
        && tray_state.ensure(&ui).is_some();
    // 默认常驻托盘或配置了关闭转托盘时，启动即在系统托盘（隐藏的图标区）展示图标。
    if cfg!(windows)
        && !start_in_tray
        && (initial.desktop.tray_always || initial.desktop.close == WindowClose::AlwaysTray)
    {
        let _ = tray_state.ensure(&ui);
    }
    let view = Rc::new(RefCell::new(View {
        settings: initial.clone(),
        destinations,
        recent,
        hidden_in_tray: start_in_tray,
        ..View::default()
    }));
    ui.set_rows(ModelRc::from(view.borrow().rows.clone()));
    view.borrow_mut().render(&ui);
    let state = view.clone();
    let weak = ui.as_weak();
    let base = root.clone();
    let history_service = service.clone();
    ui.on_refresh(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut v = state.borrow_mut();
        let messages = std::mem::take(&mut *mailbox.lock().unwrap());
        let mut redraw = false;
        for snap in messages {
            if let Some(changed) = snap.changed {
                redraw = v.progress(&ui, *changed, redraw);
                continue;
            }
            redraw = true;
            let previous = v.settings.clone();
            v.settings = snap.settings.clone();
            v.destinations = snap.destinations;
            v.proxy = snap.proxy;
            v.http_username = snap.http_username;
            v.has_http_password = snap.has_http_password;
            v.bt_username = snap.bt_username;
            v.has_bt_password = snap.has_bt_password;
            v.ip_filter_count = snap.ip_filter_count;
            v.history = snap.history;
            if !v.bootstrapped_trackers {
                v.bootstrapped_trackers = true;
                #[cfg(feature = "bt")]
                {
                    let is_smoke =
                        cfg!(feature = "smoke") && std::env::var_os("OFDOWN_SMOKE_DIR").is_some();
                    if !is_smoke
                        && let Ok(mut disc) = history_service.discovery()
                        && disc.feed.is_empty()
                        && !disc.subscribe
                        && disc.manual.is_empty()
                        && disc.dht != ofdown::discovery::Dht::Off
                    {
                        disc.dht = ofdown::discovery::Dht::Public;
                        disc.local = true;
                        disc.subscribe = true;
                        disc.feed = ofdown::discovery::DEFAULT_TRACKER_FEED.into();
                        if let Ok(valid) = disc.validated() {
                            history_service.send(Command::Options(
                                v.settings.clone(),
                                v.proxy.clone(),
                                Box::new(valid),
                            ));
                        }
                    }
                }
            }
            if let Some(auto) = &snap.automation {
                v.automation.apply_snapshot(&ui, auto);
            }
            if let Some(web) = &snap.web {
                v.web.apply_snapshot(&ui, web, snap.saved, &snap.error);
            }
            if ui.get_modal() == 3 && matches!(ui.get_section(), 4 | 10) {
                advanced_settings::update_filter_info(
                    &ui,
                    ui.get_ip_filter_on(),
                    v.ip_filter_count,
                );
                if v.reloading_filter && snap.error.is_empty() {
                    ui.set_warning(format!("已加载 {} 条 IP 过滤规则", v.ip_filter_count).into());
                }
            }
            if snap.saved {
                v.reloading_filter = false;
            }
            if !snap.error.is_empty() {
                v.reloading_filter = false;
            }
            let has_active = snap.jobs.iter().any(|j| j.phase.group() == 1);
            let icon = tray_state.sync(&ui, v.needs_tray(has_active, snap.finished.is_some()));
            let dl_sleep = snap.settings.desktop.prevent_sleep
                && snap.jobs.iter().any(|j| {
                    !j.is_seeding_task()
                        && matches!(
                            j.phase,
                            Phase::Connecting
                                | Phase::Running
                                | Phase::Checking
                                | Phase::Publishing
                        )
                });
            let seed_sleep = snap.settings.seeding.enabled
                && snap.settings.seeding.prevent_sleep_while_seeding
                && snap.jobs.iter().any(|j| j.phase == Phase::Seeding);
            let prevent_sleep = dl_sleep || seed_sleep;
            if !v.awake.update(prevent_sleep) && snap.saved {
                ui.set_info("系统未授予防休眠请求".into());
            }
            if snap.saved
                && (ui.get_modal() == 5
                    || (ui.get_modal() == 3 && !matches!(ui.get_section(), 13 | 14)))
            {
                ui.set_busy(false);
                ui.set_modal(0);
                ui.set_info("设置已保存".into());
            }
            if previous.desktop.recent_folders != v.settings.desktop.recent_folders {
                let limit = v.settings.desktop.recent_folders;
                if let Err(e) = v.recent.trim(&base, limit) {
                    ui.set_info(e.into());
                }
                v.recent.show(&ui);
            }
            if !snap.error.is_empty() {
                if ui.get_modal() == 3 && ui.get_section() == 13 {
                    ui.set_auto_notice(snap.error.clone().into());
                    ui.set_busy(false);
                } else if ui.get_modal() == 3 && ui.get_section() == 14 {
                    ui.set_web_notice(snap.error.clone().into());
                    ui.set_busy(false);
                } else if matches!(ui.get_modal(), 1 | 3 | 4 | 5 | 11) {
                    if ui.get_modal() == 3 && snap.error.contains("代理") {
                        ui.set_section(1);
                    }
                    ui.set_warning(snap.error.clone().into());
                    ui.set_busy(false);
                } else {
                    ui.set_info(snap.error.into());
                }
            }
            if let Some(id) = snap.created {
                v.selected = id.clone();
                v.anchor = id.clone();
                v.checked.clear();
                v.checked.insert(id.clone());
                ui.set_busy(false);
                ui.set_modal(0);
                ui.set_selected_filter(0);
                ui.set_query("".into());
                ui.set_kind("".into());
                ui.set_oldest(false);
                ui.invoke_scroll_to(0);
                if v.history.filter != HistoryFilter::default() {
                    history_service.send(Command::History(HistoryFilter::default()));
                }
                ui.set_url("".into());
                ui.set_batch_text("".into());
                ui.set_info(
                    if ui.get_scheduled() {
                        "任务已加入计划，请保持 OFDown 运行"
                    } else if icon.is_some() && v.settings.desktop.close == WindowClose::AlwaysTray
                    {
                        "关闭窗口将隐藏到系统托盘并在后台运行"
                    } else if icon.is_some() && v.settings.desktop.close == WindowClose::ActiveTray
                    {
                        "关闭窗口可将进行中的任务转入托盘"
                    } else {
                        "退出前会保存可恢复的进度"
                    }
                    .into(),
                );
                let limit = v.settings.desktop.recent_folders;
                let folder = ui.get_folder();
                if let Err(e) = v.recent.remember(&base, Path::new(folder.trim()), limit) {
                    ui.set_info(e.into());
                }
                v.recent.show(&ui);
                ui.set_disk(dir_space(Path::new(folder.trim())).into());
                if let Some(job) = snap
                    .jobs
                    .iter()
                    .find(|j| j.id == id && !j.archive_notice.is_empty())
                {
                    ui.set_info(job.archive_notice.clone().into());
                }
            }
            v.actions.update(
                &ui,
                icon,
                &snap.settings,
                &snap.jobs,
                snap.finished.as_deref(),
            );
            v.jobs = snap.jobs;
        }
        if redraw {
            v.render(&ui);
        } else {
            v.summary(&ui);
        }
    });
    let browser_queue = Arc::new(Mutex::new(std::collections::VecDeque::<(
        ofdown::bridge::BrowserDownload,
        tokio::sync::oneshot::Sender<ofdown::bridge::BrowserAck>,
    )>::new()));
    let exec_browser = browser_queue.clone();
    let state = view.clone();
    let weak = ui.as_weak();
    let svc = service.clone();
    ui.on_execute(move |cmd: SharedString, id: SharedString| {
        if let Some(ui) = weak.upgrade() {
            if cmd == "browser-download" {
                let next = exec_browser.lock().unwrap().pop_front();
                let Some((item, reply)) = next else {
                    return;
                };
                if reply.is_closed() {
                    return;
                }
                if item.auto_start {
                    let (single, folder) = {
                        let v = state.borrow();
                        (
                            v.settings.single,
                            v.recent.initial(&v.destinations).to_path_buf(),
                        )
                    };
                    let display = item
                        .filename
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| suggested_name(&item.url));
                    let weak_ui = ui.as_weak();
                    // 仅在真正完成校验并写入 SQLite 返回任务 ID 后，才向宿主回报 Created(id)。
                    svc.add_browser_confirmed(item, single, folder, move |res| {
                        match res {
                            Ok(task_id) => {
                                let _ = reply.send(ofdown::bridge::BrowserAck::Created(task_id));
                                let _ = weak_ui.upgrade_in_event_loop(move |ui| {
                                    // 仅更新底部提示，绝不关闭正在编辑的弹窗或清空表单筛选。
                                    if ui.get_modal() == 0 {
                                        ui.set_info(
                                            format!("已从浏览器添加下载：{display}").into(),
                                        );
                                    }
                                });
                            }
                            Err(err) => {
                                let _ = reply.send(ofdown::bridge::BrowserAck::Rejected);
                                let _ = weak_ui.upgrade_in_event_loop(move |ui| {
                                    if ui.get_modal() == 0 {
                                        ui.set_info(
                                            format!("浏览器接管失败（已保留原下载）：{err}").into(),
                                        );
                                    }
                                });
                            }
                        }
                    });
                } else {
                    if ui.get_modal() != 0 || ui.get_busy() {
                        let _ = reply.send(ofdown::bridge::BrowserAck::Busy);
                        return;
                    }
                    let mut v = state.borrow_mut();
                    if ui.show().is_err() {
                        let _ = reply.send(ofdown::bridge::BrowserAck::Busy);
                        return;
                    }
                    v.browser_form(&ui, item);
                    let _ = v.restore_window(&ui, &exec_tray);
                    // 确认模式成功打开桌面确认弹窗后回报 Opened，通知浏览器扩展取消原下载。
                    let _ = reply.send(if ui.get_modal() == 1 {
                        ofdown::bridge::BrowserAck::Opened
                    } else {
                        ofdown::bridge::BrowserAck::Rejected
                    });
                }
                return;
            }
            // Native folder pickers may pump progress events while the dialog is open.
            if cmd == "torrent" {
                if let Some(torrent) = rfd::FileDialog::new()
                    .add_filter("BT 种子", &["torrent"])
                    .pick_file()
                {
                    ui.set_url(torrent.to_string_lossy().as_ref().into());
                    ui.set_filename("".into());
                    ui.set_checksum("".into());
                    ui.invoke_execute("guess".into(), "".into());
                }
                return;
            }
            if cmd == "browse" {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_directory(ui.get_folder().as_str())
                    .pick_folder()
                {
                    ui.set_folder(dir.to_string_lossy().as_ref().into());
                }
                return;
            }
            if cmd == "browse-ip-filter" {
                if let Some(file) = rfd::FileDialog::new()
                    .add_filter("IP 过滤规则", &["p2p", "txt", "dat"])
                    .pick_file()
                {
                    ui.set_ip_filter_path(file.to_string_lossy().as_ref().into());
                }
                return;
            }
            if cmd == "browse-log" {
                let candidate = ui.get_log_folder();
                let start = if !candidate.is_empty() && Path::new(candidate.as_str()).is_dir() {
                    PathBuf::from(candidate.as_str())
                } else if root.is_dir() {
                    root.clone()
                } else {
                    PathBuf::from(ui.get_folder().as_str())
                };
                if let Some(dir) = rfd::FileDialog::new().set_directory(start).pick_folder() {
                    ui.set_log_folder(dir.to_string_lossy().as_ref().into());
                }
                return;
            }
            if cmd == "browse-pref" {
                let value = match id.as_str() {
                    "default" => ui.get_default_folder(),
                    "add" => ui.get_torrent_add_folder(),
                    "done" => ui.get_torrent_done_folder(),
                    _ => return,
                };
                let start = if value.is_empty() {
                    ui.get_folder()
                } else {
                    value
                };
                if let Some(dir) = rfd::FileDialog::new()
                    .set_directory(start.as_str())
                    .pick_folder()
                {
                    let path: SharedString = dir.to_string_lossy().as_ref().into();
                    match id.as_str() {
                        "default" => ui.set_default_folder(path),
                        "add" => ui.set_torrent_add_folder(path),
                        "done" => ui.set_torrent_done_folder(path),
                        _ => {}
                    }
                }
                return;
            }
            if cmd == "tray-show" {
                let _ = state.borrow_mut().restore_window(&ui, &exec_tray);
                return;
            }
            if cmd == "exit" {
                state.borrow_mut().request_exit(&ui, &exec_tray);
                return;
            }
            if cmd == "win-close" {
                if state.borrow_mut().close_window(&ui, &exec_tray) {
                    let _ = ui.hide();
                }
                return;
            }
            state.borrow_mut().action(&ui, &svc, &root, &cmd, &id)
        }
    });
    let weak = ui.as_weak();
    let weak_dl = ui.as_weak();
    let listen_queue = browser_queue.clone();
    if service
        .listen_with_ack(
            move |incoming, reply| {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if reply.is_closed() {
                        return;
                    }
                    match incoming {
                        ofdown::bridge::Incoming::Show => {
                            let visible = ui.show().is_ok();
                            if visible {
                                ui.invoke_execute("tray-show".into(), "".into());
                            }
                            let _ = reply.send(visible);
                        }
                        ofdown::bridge::Incoming::Download(_) => {
                            let _ = reply.send(false);
                        }
                        ofdown::bridge::Incoming::Link(url)
                        | ofdown::bridge::Incoming::OpenBt(url) => {
                            if ui.get_modal() != 0 || ui.get_busy() || ui.show().is_err() {
                                let _ = reply.send(false);
                                return;
                            }
                            let cmd =
                                if parse_source(&url).is_ok_and(|(protocol, _)| protocol.p2p()) {
                                    "system-open"
                                } else {
                                    "browser"
                                };
                            ui.invoke_execute(cmd.into(), url.into());
                            ui.invoke_execute("tray-show".into(), "".into());
                            let _ = reply.send(ui.get_modal() == 1);
                        }
                    }
                });
            },
            move |item, reply| {
                let listen_queue = listen_queue.clone();
                let _ = weak_dl.upgrade_in_event_loop(move |ui| {
                    if reply.is_closed() {
                        return;
                    }
                    listen_queue.lock().unwrap().push_back((item, reply));
                    ui.invoke_execute("browser-download".into(), "".into());
                });
            },
        )
        .is_err()
    {
        ui.set_info("浏览器连接不可用，仍可粘贴链接".into());
    }
    if !start_in_tray {
        ui.show().map_err(|e| e.to_string())?;
        if let Some(source) = open {
            ui.invoke_execute("system-open".into(), source.into());
        } else if initial.desktop.start_minimized {
            ui.window().set_minimized(true);
        }
    }
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade()
            && view.borrow_mut().close_window(&ui, &close_tray)
        {
            return slint::CloseRequestResponse::HideWindow;
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
    #[cfg(feature = "smoke")]
    crate::smoke::start(&ui);
    slint::run_event_loop_until_quit().map_err(|e| e.to_string())?;
    drop(ui);
    drop(service);
    Ok(())
}
