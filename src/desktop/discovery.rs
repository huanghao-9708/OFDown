//! The settings dialog owns an uncommitted draft. A late network reply must
//! never update a different dialog, a changed URL, or the persisted profile.
use super::*;
use ofdown::discovery::{Dht, Discovery, manual_list};

#[derive(Default)]
pub(super) struct Draft(Arc<Mutex<Discovery>>);

impl Draft {
    pub fn open(&mut self, ui: &App, service: &Service) -> ofdown::Result<()> {
        let p = service.discovery()?;
        ui.set_request_id(ui.get_request_id().wrapping_add(1));
        ui.set_refreshing(false);
        ui.set_dht_mode(match p.dht {
            Dht::Auto => 0,
            Dht::Public => 1,
            Dht::Off => 2,
        });
        ui.set_local_peers(p.local);
        ui.set_manual_trackers(p.manual.join("\n").into());
        ui.set_subscribe(p.subscribe);
        ui.set_feed_url(p.feed.clone().into());
        show_cache(ui, &p);
        self.0 = Arc::new(Mutex::new(p));
        Ok(())
    }

    pub fn edit(&self, ui: &App) {
        ui.set_warning("".into());
        show_cache(ui, &self.0.lock().unwrap());
    }

    pub fn use_default(&self, ui: &App, service: &Service) {
        if ui.get_refreshing() || ui.get_busy() || ui.get_modal() != 3 {
            return;
        }
        ui.set_feed_url(ofdown::discovery::DEFAULT_TRACKER_FEED.into());
        ui.set_subscribe(true);
        self.refresh(ui, service);
    }

    pub fn read(&self, ui: &App) -> ofdown::Result<Discovery> {
        let mut draft = self.0.lock().unwrap().clone();
        draft.dht = match ui.get_dht_mode() {
            1 => Dht::Public,
            2 => Dht::Off,
            _ => Dht::Auto,
        };
        draft.local = ui.get_local_peers();
        draft.manual = manual_list(&ui.get_manual_trackers()).inspect_err(|_| ui.set_section(2))?;
        draft.subscribe = ui.get_subscribe();
        draft.feed = ui.get_feed_url().to_string();
        draft.validated().inspect_err(|_| ui.set_section(3))
    }

    pub fn refresh(&self, ui: &App, service: &Service) {
        if ui.get_refreshing() || ui.get_busy() || ui.get_modal() != 3 {
            return;
        }
        let feed = ui.get_feed_url().trim().to_string();
        if feed.is_empty() {
            ui.set_warning("请先填写可信的列表地址".into());
            return;
        }
        let mut preview = self.0.lock().unwrap().clone();
        preview.feed = feed.clone();
        let id = ui.get_request_id().wrapping_add(1);
        ui.set_request_id(id);
        ui.set_refreshing(true);
        ui.set_warning("".into());
        let state = self.0.clone();
        let weak = ui.as_weak();
        service.preview_feed(preview, move |result| {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if ui.get_modal() != 3 || ui.get_request_id() != id {
                    return;
                }
                ui.set_refreshing(false);
                if ui.get_feed_url().trim() != feed {
                    return;
                }
                match result {
                    Ok(p) => {
                        ui.set_feed_url(p.feed.clone().into());
                        show_cache(&ui, &p);
                        *state.lock().unwrap() = p;
                        ui.set_warning(
                            if ui.get_subscribe() {
                                "列表已验证，保存后用于公开任务。"
                            } else {
                                "列表已验证。打开自动添加并保存，才会用于公开任务。"
                            }
                            .into(),
                        );
                    }
                    Err(e) => ui.set_warning(e.into()),
                }
            });
        });
    }
}

fn show_cache(ui: &App, p: &Discovery) {
    if ui.get_feed_url().trim() != p.feed {
        ui.set_feed_cache("".into());
        ui.set_feed_info("来源已修改 · 保存时将清除旧来源的缓存".into());
        return;
    }
    ui.set_feed_cache(p.cached().join("\n").into());
    let status = if p.update_failed() {
        "上次更新失败 · "
    } else {
        ""
    };
    ui.set_feed_info(
        if let Some(t) = p.updated_at() {
            format!(
                "{status}{} 条 · 更新于 {}",
                p.cached().len(),
                local_time(Some(t), "%Y-%m-%d %H:%M")
            )
        } else {
            format!("{status}尚未更新")
        }
        .into(),
    );
}

pub(super) fn details(ui: &App, job: Option<&Job>) {
    let Some(bt) = job.and_then(|j| {
        j.bt.filter(|_| matches!(j.phase, Phase::Running | Phase::Seeding))
    }) else {
        if ui.get_trend_count() != 0 {
            ui.set_trend_count(0);
            ui.set_trend(ModelRc::default());
            ui.set_peak_rate("".into());
            ui.set_bt_diagnosis("".into());
            ui.set_bt_received("".into());
            ui.set_bt_counts("".into());
            ui.set_bt_sources("".into());
            ui.set_bt_guidance("".into());
        }
        return;
    };
    let peak = bt.recent_bps.iter().copied().max().unwrap_or_default();
    let normalized = bt.recent_bps.map(|v| v as f32 / peak.max(1) as f32);
    ui.set_trend(ModelRc::from(normalized.as_slice()));
    ui.set_trend_count(i32::from(bt.sample_count));
    ui.set_peak_rate(format!("{}/s", size(peak.into())).into());
    let seeding = job.is_some_and(|j| j.phase == Phase::Seeding);
    ui.set_bt_diagnosis(format!("{}  ·  {}", bt.activity.label(), bt.last_payload()).into());
    ui.set_bt_received(
        if seeding {
            format!(
                "累计上传 {} · 上传限速 {}",
                size(bt.uploaded_bytes),
                bt.listen_port
                    .map(|p| format!("端口 {p}"))
                    .unwrap_or_else(|| "仅出站".into())
            )
        } else {
            format!("本次接收 {}", size(bt.received_bytes))
        }
        .into(),
    );
    ui.set_bt_counts(
        format!(
            "{} 活跃    {} 已连接    {} 连接中",
            bt.active_peers, bt.connected_peers, bt.connecting_peers
        )
        .into(),
    );
    ui.set_bt_sources(bt.sources().into());
    use ofdown::BtActivity;
    let guidance = match bt.activity {
        BtActivity::Searching if bt.private => {
            "等待原始 Tracker 返回可用节点。私有种子不会使用额外来源。"
        }
        BtActivity::Searching if bt.update_failed => {
            "在线列表更新失败。请检查列表地址，已有来源与上次缓存仍然有效。"
        }
        BtActivity::Searching => {
            "还没有连接到节点。可检查 DHT 和补充 Tracker，修改后请暂停再继续。"
        }
        BtActivity::Connecting => "正在尝试与节点建立连接。建立连接后还要等待对方提供所需分块。",
        BtActivity::Waiting => {
            "已连接的节点暂未发送所需数据。任务会继续等待，也可以检查限速和来源。"
        }
        BtActivity::Receiving => {
            "速度取近 4 秒接收均值，每 2 秒记录一点。进度只计入校验通过的分块。"
        }
        BtActivity::Seeding => {
            "正以只读成品模式对外做种，绝不修改本地已完成文件，也不开放 UPnP 映射。"
        }
    };
    ui.set_bt_guidance(guidance.into());
}
