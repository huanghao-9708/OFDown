//! 第七阶段桌面端自动化交互逻辑：RSS 订阅源与文章只读预览、下载规则编辑器、
//! JSON 导入导出、实时规则匹配预览与监控文件夹扫描入队。
use super::*;
use ofdown::{
    AutomationProfile, AutomationSnapshot, AutomationState, PublicRssArticle, RssFeedConfig,
    RssRule, RuleAddMode, TorrentContentLayout, WatchCandidate, WatchFolder,
    automation::{VALID_CATEGORIES, export_rules_json, preview_rule_matches},
};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Draft {
    profile: AutomationProfile,
    saved_snapshot: AutomationProfile,
    runtime: AutomationState,
    watch_candidates: Vec<WatchCandidate>,
    fetching: bool,
    selected_rule_id: Option<String>,
    dirty: bool,
    close_after_save: bool,
}

impl Draft {
    pub fn apply_snapshot(&mut self, ui: &App, snap: &AutomationSnapshot) {
        let mut was_dirty = self.dirty;
        self.saved_snapshot = snap.profile.clone();
        self.runtime = snap.state.clone();
        self.watch_candidates = snap.watch_candidates.clone();
        self.fetching = snap.fetching;
        ui.set_rss_fetching(snap.fetching);

        let modal_open = ui.get_modal() == 3 && ui.get_section() == 13;
        if !modal_open || !was_dirty {
            self.profile = snap.profile.clone();
            was_dirty = false;
            self.dirty = false;
            if self
                .selected_rule_id
                .as_ref()
                .is_none_or(|id| !self.profile.rules.iter().any(|r| &r.id == id))
            {
                self.selected_rule_id = self.profile.rules.first().map(|r| r.id.clone());
            }
        }

        if modal_open {
            if !was_dirty {
                self.sync_header_and_lists_to_ui(ui);
                self.sync_selected_rule_to_ui(ui);
            } else {
                self.sync_runtime_lists_to_ui(ui);
            }
            if !snap.last_notice.is_empty() {
                ui.set_auto_notice(snap.last_notice.clone().into());
            }
            self.refresh_rule_preview(ui);
        }

        if modal_open
            && self.close_after_save
            && !was_dirty
            && snap.last_notice == "自动化设置已加密保存"
        {
            self.close_after_save = false;
            ui.set_busy(false);
            ui.set_modal(0);
            ui.set_info("RSS 与自动化设置已加密保存".into());
        } else if modal_open && !snap.fetching {
            ui.set_busy(false);
        }
    }

    pub fn open(&mut self, ui: &App, service: &Service) {
        let _ = service;
        self.profile = self.saved_snapshot.clone();
        self.dirty = false;
        self.close_after_save = false;
        if self
            .selected_rule_id
            .as_ref()
            .is_none_or(|id| !self.profile.rules.iter().any(|r| &r.id == id))
        {
            self.selected_rule_id = self.profile.rules.first().map(|r| r.id.clone());
        }
        ui.set_auto_tab(0);
        ui.set_rss_new_name("".into());
        ui.set_rss_new_url("".into());
        ui.set_rss_article_filter("".into());
        ui.set_watch_new_dir("".into());
        ui.set_watch_new_save("".into());
        ui.set_watch_new_auto(false);
        ui.set_rss_fetching(self.fetching);
        ui.set_auto_notice("".into());
        self.sync_header_and_lists_to_ui(ui);
        self.sync_selected_rule_to_ui(ui);
        self.refresh_rule_preview(ui);
        ui.set_section(13);
        ui.set_modal(3);
    }

    pub fn action(&mut self, ui: &App, service: &Service, cmd: &str, id: &str) -> bool {
        match cmd {
            "automation-open" => {
                self.open(ui, service);
                true
            }
            "auto-back" => {
                self.dirty = false;
                self.close_after_save = false;
                ui.set_auto_notice("".into());
                ui.set_modal(0);
                true
            }
            "auto-edit" => {
                if let Err(err) = self.capture_ui(ui, false) {
                    ui.set_auto_notice(err.into());
                } else {
                    self.dirty = true;
                    ui.set_auto_notice("".into());
                    self.sync_rule_rows(ui);
                    self.refresh_rule_preview(ui);
                }
                true
            }
            "rss-filter-articles" => {
                self.sync_article_rows(ui);
                true
            }
            "rss-feed-add" => {
                let _ = self.capture_ui(ui, false);
                let url_raw = ui.get_rss_new_url().to_string();
                let name_raw = ui.get_rss_new_name().to_string();
                let cand = RssFeedConfig {
                    name: name_raw,
                    url: url_raw,
                    enabled: true,
                    auto_download: true,
                    ..Default::default()
                };
                match cand.normalized() {
                    Ok(feed) => {
                        if self.profile.rss.feeds.iter().any(|f| f.url == feed.url) {
                            ui.set_auto_notice("该订阅地址已存在，无需重复添加".into());
                        } else if self.profile.rss.feeds.len() >= ofdown::automation::MAX_RSS_FEEDS
                        {
                            ui.set_auto_notice(
                                format!("最多支持 {} 个订阅源", ofdown::automation::MAX_RSS_FEEDS)
                                    .into(),
                            );
                        } else {
                            self.profile.rss.feeds.push(feed);
                            self.dirty = true;
                            ui.set_rss_new_name("".into());
                            ui.set_rss_new_url("".into());
                            self.sync_feed_rows(ui);
                            self.sync_rule_feed_rows(ui);
                            ui.set_auto_notice("已添加订阅源，可点击“立即刷新”或“保存设置”".into());
                        }
                    }
                    Err(e) => ui.set_auto_notice(e.into()),
                }
                true
            }
            "rss-feed-toggle" => {
                let _ = self.capture_ui(ui, false);
                if let Some(feed) = self.profile.rss.feeds.iter_mut().find(|f| f.id == id) {
                    feed.enabled = !feed.enabled;
                    self.dirty = true;
                    self.sync_feed_rows(ui);
                }
                true
            }
            "rss-feed-auto" => {
                let _ = self.capture_ui(ui, false);
                if let Some(feed) = self.profile.rss.feeds.iter_mut().find(|f| f.id == id) {
                    feed.auto_download = !feed.auto_download;
                    self.dirty = true;
                    self.sync_feed_rows(ui);
                }
                true
            }
            "rss-feed-del" => {
                let _ = self.capture_ui(ui, false);
                self.profile.rss.feeds.retain(|f| f.id != id);
                self.dirty = true;
                self.sync_feed_rows(ui);
                self.sync_rule_feed_rows(ui);
                ui.set_auto_notice("已移除该订阅源".into());
                true
            }
            "rss-refresh" => {
                if let Err(e) = self.capture_ui(ui, true) {
                    ui.set_auto_notice(e.into());
                    return true;
                }
                match self.profile.normalized(&self.saved_snapshot) {
                    Ok(valid) => {
                        if valid.rss.feeds.iter().all(|f| !f.enabled) {
                            ui.set_auto_notice("请先添加并启用至少一个 RSS 订阅源".into());
                            return true;
                        }
                        self.profile = valid.clone();
                        self.dirty = false;
                        self.close_after_save = false;
                        ui.set_rss_fetching(true);
                        ui.set_auto_notice("正在抓取启用的 RSS 订阅源…".into());
                        service.send(Command::SaveAutomation(Box::new(valid)));
                        service.send(Command::RefreshRss {
                            run_rules: true,
                            allow_disabled_feeds: false,
                        });
                    }
                    Err(e) => ui.set_auto_notice(e.into()),
                }
                true
            }
            "rss-article-dl" => {
                service.send(Command::DownloadRssArticle(id.to_owned()));
                true
            }
            "rule-select" => {
                let _ = self.capture_ui(ui, false);
                self.selected_rule_id = Some(id.to_owned());
                self.sync_rule_rows(ui);
                self.sync_selected_rule_to_ui(ui);
                self.refresh_rule_preview(ui);
                true
            }
            "rule-new" => {
                let _ = self.capture_ui(ui, false);
                if self.profile.rules.len() >= ofdown::automation::MAX_RSS_RULES {
                    ui.set_auto_notice(
                        format!(
                            "下载规则已达到上限（{} 条）",
                            ofdown::automation::MAX_RSS_RULES
                        )
                        .into(),
                    );
                    return true;
                }
                let idx = self.profile.rules.len() + 1;
                let rule = RssRule {
                    name: format!("规则 {idx}"),
                    ..Default::default()
                };
                let new_id = rule.id.clone();
                self.profile.rules.push(rule);
                self.selected_rule_id = Some(new_id);
                self.dirty = true;
                self.sync_rule_rows(ui);
                self.sync_selected_rule_to_ui(ui);
                self.refresh_rule_preview(ui);
                ui.set_auto_notice("已新建规则，请填写匹配关键字后保存".into());
                true
            }
            "rule-del" => {
                let _ = self.capture_ui(ui, false);
                if let Some(sel) = self.selected_rule_id.take() {
                    self.profile.rules.retain(|r| r.id != sel);
                    self.selected_rule_id = self.profile.rules.first().map(|r| r.id.clone());
                    self.dirty = true;
                    self.sync_rule_rows(ui);
                    self.sync_selected_rule_to_ui(ui);
                    self.refresh_rule_preview(ui);
                    ui.set_auto_notice("已删除当前选中的规则".into());
                }
                true
            }
            "rule-cycle-cat" => {
                let cur = ui.get_rule_category().to_string();
                let pos = VALID_CATEGORIES
                    .iter()
                    .position(|&c| c == cur.as_str())
                    .unwrap_or(0);
                let next = VALID_CATEGORIES[(pos + 1) % VALID_CATEGORIES.len()];
                ui.set_rule_category(next.into());
                let _ = self.capture_ui(ui, false);
                self.dirty = true;
                true
            }
            "rule-browse-dir" => {
                let start = ui.get_rule_save_dir().to_string();
                let mut dialog = rfd::FileDialog::new();
                if !start.trim().is_empty() && Path::new(start.trim()).is_dir() {
                    dialog = dialog.set_directory(start.trim());
                }
                if let Some(dir) = dialog.pick_folder() {
                    ui.set_rule_save_dir(dir.to_string_lossy().as_ref().into());
                    ui.set_rule_save_other(true);
                    let _ = self.capture_ui(ui, false);
                    self.dirty = true;
                }
                true
            }
            "rule-feed-toggle" => {
                let _ = self.capture_ui(ui, false);
                if let Some(sel) = &self.selected_rule_id
                    && let Some(rule) = self.profile.rules.iter_mut().find(|r| &r.id == sel)
                {
                    if let Some(pos) = rule.feed_urls.iter().position(|u| u == id) {
                        rule.feed_urls.remove(pos);
                    } else {
                        rule.feed_urls.push(id.to_owned());
                    }
                    rule.needs_feed_rebind = false;
                    rule.feed_bindings.clear();
                    self.dirty = true;
                    self.sync_rule_feed_rows(ui);
                    self.refresh_rule_preview(ui);
                }
                true
            }
            "rules-export" => {
                let _ = self.capture_ui(ui, false);
                match export_rules_json(&self.profile.rules) {
                    Ok(json) => {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("OFDown RSS 规则 JSON", &["json"])
                            .set_file_name("ofdown-rss-rules.json")
                            .save_file()
                        {
                            match fs::write(&path, json) {
                                Ok(()) => ui.set_auto_notice(
                                    format!(
                                        "已导出 {} 条规则（已剥离订阅令牌，导入后需重新关联订阅源）",
                                        self.profile.rules.len()
                                    )
                                    .into(),
                                ),
                                Err(e) => ui.set_auto_notice(format!("导出规则失败：{e}").into()),
                            }
                        }
                    }
                    Err(e) => ui.set_auto_notice(e.into()),
                }
                true
            }
            "rules-import" => {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("OFDown RSS 规则 JSON", &["json"])
                    .pick_file()
                {
                    match fs::read(&path) {
                        Ok(bytes) if bytes.len() <= ofdown::automation::MAX_RULES_IMPORT_BYTES => {
                            match String::from_utf8(bytes) {
                                Ok(raw) => {
                                    self.dirty = false;
                                    service.send(Command::ImportRssRules(raw));
                                }
                                Err(_) => {
                                    ui.set_auto_notice("规则文件必须是 UTF-8 编码的 JSON".into())
                                }
                            }
                        }
                        Ok(_) => ui.set_auto_notice("规则文件不能超过 1 MiB".into()),
                        Err(e) => ui.set_auto_notice(format!("读取规则文件失败：{e}").into()),
                    }
                }
                true
            }
            "watch-browse-dir" => {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    ui.set_watch_new_dir(dir.to_string_lossy().as_ref().into());
                }
                true
            }
            "watch-browse-save" => {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    ui.set_watch_new_save(dir.to_string_lossy().as_ref().into());
                }
                true
            }
            "watch-add" => {
                let _ = self.capture_ui(ui, false);
                let dir_raw = ui.get_watch_new_dir().trim().to_owned();
                let save_raw = ui.get_watch_new_save().trim().to_owned();
                let save_folder = (!save_raw.is_empty()).then(|| PathBuf::from(&save_raw));
                let entry = WatchFolder {
                    folder: PathBuf::from(&dir_raw),
                    save_folder,
                    enabled: true,
                    auto_start: ui.get_watch_new_auto(),
                    ..Default::default()
                };
                match entry.normalized(true) {
                    Ok(valid) => {
                        let key = valid.folder.to_string_lossy().to_lowercase();
                        if self
                            .profile
                            .watch
                            .folders
                            .iter()
                            .any(|w| w.folder.to_string_lossy().to_lowercase() == key)
                        {
                            ui.set_auto_notice("该监控文件夹已在列表中".into());
                        } else if self.profile.watch.folders.len()
                            >= ofdown::automation::MAX_WATCH_FOLDERS
                        {
                            ui.set_auto_notice(
                                format!(
                                    "最多支持 {} 个监控目录",
                                    ofdown::automation::MAX_WATCH_FOLDERS
                                )
                                .into(),
                            );
                        } else {
                            self.profile.watch.folders.push(valid);
                            self.dirty = true;
                            ui.set_watch_new_dir("".into());
                            ui.set_watch_new_save("".into());
                            ui.set_watch_new_auto(false);
                            self.sync_watch_rows(ui);
                            ui.set_auto_notice(
                                "已添加监控目录，点击“扫描预览”或“保存设置”生效".into(),
                            );
                        }
                    }
                    Err(e) => ui.set_auto_notice(e.into()),
                }
                true
            }
            "watch-toggle" => {
                let _ = self.capture_ui(ui, false);
                if let Some(entry) = self.profile.watch.folders.iter_mut().find(|w| w.id == id) {
                    entry.enabled = !entry.enabled;
                    self.dirty = true;
                    self.sync_watch_rows(ui);
                }
                true
            }
            "watch-auto-start" => {
                let _ = self.capture_ui(ui, false);
                if let Some(entry) = self.profile.watch.folders.iter_mut().find(|w| w.id == id) {
                    entry.auto_start = !entry.auto_start;
                    self.dirty = true;
                    self.sync_watch_rows(ui);
                }
                true
            }
            "watch-del" => {
                let _ = self.capture_ui(ui, false);
                self.profile.watch.folders.retain(|w| w.id != id);
                self.dirty = true;
                self.sync_watch_rows(ui);
                ui.set_auto_notice("已移除该监控目录".into());
                true
            }
            "watch-scan" | "watch-import-all" => {
                let import = cmd == "watch-import-all";
                if let Err(e) = self.capture_ui(ui, true) {
                    ui.set_auto_notice(e.into());
                    return true;
                }
                match self.profile.normalized(&self.saved_snapshot) {
                    Ok(valid) => {
                        self.profile = valid.clone();
                        self.dirty = false;
                        self.close_after_save = false;
                        service.send(Command::SaveAutomation(Box::new(valid)));
                        service.send(Command::ScanWatch { import });
                    }
                    Err(e) => ui.set_auto_notice(e.into()),
                }
                true
            }
            "watch-import-one" => {
                service.send(Command::ImportWatchFile(id.to_owned()));
                true
            }
            "auto-save" | "auto-save-close" => {
                self.save(ui, service, cmd == "auto-save-close");
                true
            }
            _ => false,
        }
    }

    fn save(&mut self, ui: &App, service: &Service, close_after: bool) {
        if let Err(e) = self.capture_ui(ui, true) {
            ui.set_auto_notice(e.into());
            return;
        }
        match self.profile.normalized(&self.saved_snapshot) {
            Ok(valid) => {
                self.profile = valid.clone();
                self.dirty = false;
                self.close_after_save = close_after;
                ui.set_busy(true);
                service.send(Command::SaveAutomation(Box::new(valid)));
            }
            Err(e) => ui.set_auto_notice(e.into()),
        }
    }

    fn capture_ui(&mut self, ui: &App, strict_numbers: bool) -> ofdown::Result<()> {
        self.profile.rss.enabled = ui.get_rss_enabled();
        self.profile.rss.auto_download_enabled = ui.get_rss_auto_download();
        self.profile.rss.smart_repack_proper = ui.get_rss_repack_proper();
        self.profile.watch.enabled = ui.get_watch_enabled();

        let interval_raw = ui.get_rss_interval().trim().to_owned();
        if let Ok(mins) = interval_raw.parse::<u32>() {
            self.profile.rss.refresh_minutes = mins;
        } else if strict_numbers {
            return Err("RSS 更新间隔需填写 5 至 1440 的整数".into());
        }
        let max_raw = ui.get_rss_max_articles().trim().to_owned();
        if let Ok(max) = max_raw.parse::<usize>() {
            self.profile.rss.max_articles_per_feed = max;
        } else if strict_numbers {
            return Err("每源最大文章数需填写 10 至 500 的整数".into());
        }

        if let Some(sel) = &self.selected_rule_id
            && let Some(rule) = self.profile.rules.iter_mut().find(|r| &r.id == sel)
        {
            rule.name = ui.get_rule_name().to_string();
            rule.enabled = ui.get_rule_enabled();
            rule.use_regex = ui.get_rule_regex();
            rule.must_contain = ui.get_rule_must().to_string();
            rule.must_not = ui.get_rule_must_not().to_string();
            rule.episode_filter = ui.get_rule_episodes().to_string();
            rule.smart_filter = ui.get_rule_smart();
            rule.category = ui.get_rule_category().to_string();
            rule.save_to_other = ui.get_rule_save_other();
            let dir_raw = ui.get_rule_save_dir().trim().to_owned();
            rule.save_folder = (!dir_raw.is_empty()).then(|| PathBuf::from(dir_raw));
            let days_raw = ui.get_rule_ignore_days().trim().to_owned();
            if days_raw.is_empty() {
                rule.ignore_days = 0;
            } else if let Ok(days) = days_raw.parse::<u16>() {
                rule.ignore_days = days;
            } else if strict_numbers {
                return Err("忽略时间天数需填写 0 至 365 的整数".into());
            }
            rule.add_mode = match ui.get_rule_add_mode() {
                1 => RuleAddMode::StartImmediately,
                2 => RuleAddMode::AlwaysPaused,
                _ => RuleAddMode::DefaultFollow,
            };
            rule.content_layout = match ui.get_rule_layout() {
                1 => TorrentContentLayout::Subfolder,
                2 => TorrentContentLayout::NoSubfolder,
                _ => TorrentContentLayout::Original,
            };
        }
        Ok(())
    }

    fn sync_header_and_lists_to_ui(&self, ui: &App) {
        ui.set_rss_enabled(self.profile.rss.enabled);
        ui.set_rss_interval(self.profile.rss.refresh_minutes.to_string().into());
        ui.set_rss_max_articles(self.profile.rss.max_articles_per_feed.to_string().into());
        ui.set_rss_auto_download(self.profile.rss.auto_download_enabled);
        ui.set_rss_repack_proper(self.profile.rss.smart_repack_proper);
        ui.set_watch_enabled(self.profile.watch.enabled);
        self.sync_runtime_lists_to_ui(ui);
        self.sync_rule_rows(ui);
        self.sync_watch_rows(ui);
    }

    fn sync_runtime_lists_to_ui(&self, ui: &App) {
        self.sync_feed_rows(ui);
        self.sync_article_rows(ui);
        self.sync_rule_feed_rows(ui);
        self.sync_watch_candidate_rows(ui);
    }

    fn sync_feed_rows(&self, ui: &App) {
        let rows: Vec<crate::RssFeedRow> = self
            .profile
            .rss
            .feeds
            .iter()
            .map(|f| {
                let rt = self.runtime.feed_states.get(&f.id);
                let status = if let Some(rt) = rt {
                    if !rt.last_error.is_empty() {
                        rt.last_error.clone()
                    } else if let Some(ts) = rt.last_fetched_at {
                        format!("上次刷新 {}", local_time(Some(ts), "%H:%M:%S"))
                    } else {
                        "待刷新".into()
                    }
                } else {
                    "尚未抓取".into()
                };
                crate::RssFeedRow {
                    id: f.id.clone().into(),
                    name: f.name.clone().into(),
                    host: ofdown::logging::sanitize_source(&f.url).into(),
                    enabled: f.enabled,
                    auto_download: f.auto_download,
                    status: status.into(),
                }
            })
            .collect();
        ui.set_rss_feed_rows(ModelRc::from(rows.as_slice()));
    }

    fn sync_article_rows(&self, ui: &App) {
        let q = ui.get_rss_article_filter().trim().to_lowercase();
        let rows: Vec<crate::RssArticleRow> = self
            .runtime
            .public_articles()
            .into_iter()
            .filter(|a: &PublicRssArticle| {
                q.is_empty()
                    || a.title.to_lowercase().contains(&q)
                    || a.feed_name.to_lowercase().contains(&q)
            })
            .map(|a| {
                let meta = format!(
                    "{} · {} · {}",
                    a.feed_name, a.protocol_label, a.source_label
                );
                crate::RssArticleRow {
                    entry_key: a.entry_key.into(),
                    title: a.title.into(),
                    meta: meta.into(),
                    downloaded: a.downloaded,
                }
            })
            .collect();
        ui.set_rss_article_rows(ModelRc::from(rows.as_slice()));
    }

    fn sync_rule_rows(&self, ui: &App) {
        let selected = self.selected_rule_id.as_deref().unwrap_or("");
        ui.set_rule_selected_id(selected.into());
        let rows: Vec<crate::RssRuleRow> = self
            .profile
            .rules
            .iter()
            .map(|r| {
                let summary = if !r.must_contain.is_empty() {
                    r.must_contain.clone()
                } else if !r.episode_filter.is_empty() {
                    format!("剧集 {}", r.episode_filter)
                } else {
                    "全部条目".into()
                };
                crate::RssRuleRow {
                    id: r.id.clone().into(),
                    name: r.name.clone().into(),
                    enabled: r.enabled,
                    summary: summary.into(),
                }
            })
            .collect();
        ui.set_rss_rule_rows(ModelRc::from(rows.as_slice()));
    }

    fn sync_selected_rule_to_ui(&self, ui: &App) {
        let rule = self
            .selected_rule_id
            .as_deref()
            .and_then(|id| self.profile.rules.iter().find(|r| r.id == id));
        if let Some(r) = rule {
            ui.set_rule_selected_id(r.id.clone().into());
            ui.set_rule_name(r.name.clone().into());
            ui.set_rule_enabled(r.enabled);
            ui.set_rule_regex(r.use_regex);
            ui.set_rule_must(r.must_contain.clone().into());
            ui.set_rule_must_not(r.must_not.clone().into());
            ui.set_rule_episodes(r.episode_filter.clone().into());
            ui.set_rule_smart(r.smart_filter);
            ui.set_rule_category(r.category.clone().into());
            ui.set_rule_save_other(r.save_to_other);
            ui.set_rule_save_dir(
                r.save_folder
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default()
                    .into(),
            );
            ui.set_rule_ignore_days(r.ignore_days.to_string().into());
            ui.set_rule_add_mode(match r.add_mode {
                RuleAddMode::DefaultFollow => 0,
                RuleAddMode::StartImmediately => 1,
                RuleAddMode::AlwaysPaused => 2,
            });
            ui.set_rule_layout(match r.content_layout {
                TorrentContentLayout::Original => 0,
                TorrentContentLayout::Subfolder => 1,
                TorrentContentLayout::NoSubfolder => 2,
            });
        } else {
            ui.set_rule_selected_id("".into());
            ui.set_rule_name("".into());
            ui.set_rule_enabled(false);
            ui.set_rule_regex(false);
            ui.set_rule_must("".into());
            ui.set_rule_must_not("".into());
            ui.set_rule_episodes("".into());
            ui.set_rule_smart(false);
            ui.set_rule_category("".into());
            ui.set_rule_save_other(false);
            ui.set_rule_save_dir("".into());
            ui.set_rule_ignore_days("0".into());
            ui.set_rule_add_mode(0);
            ui.set_rule_layout(0);
        }
        self.sync_rule_feed_rows(ui);
    }

    fn sync_rule_feed_rows(&self, ui: &App) {
        let selected: HashSet<&str> = self
            .selected_rule_id
            .as_deref()
            .and_then(|id| self.profile.rules.iter().find(|r| r.id == id))
            .map(|r| r.feed_urls.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let rows: Vec<crate::RuleFeedRow> = self
            .profile
            .rss
            .feeds
            .iter()
            .map(|f| crate::RuleFeedRow {
                url: f.url.clone().into(),
                name: f.name.clone().into(),
                selected: selected.contains(f.url.as_str()),
            })
            .collect();
        ui.set_rule_feed_rows(ModelRc::from(rows.as_slice()));
    }

    fn refresh_rule_preview(&self, ui: &App) {
        let Some(sel) = self.selected_rule_id.as_deref() else {
            ui.set_rule_preview_rows(ModelRc::from(&[][..]));
            return;
        };
        let Some(rule) = self.profile.rules.iter().find(|r| r.id == sel) else {
            ui.set_rule_preview_rows(ModelRc::from(&[][..]));
            return;
        };
        let now_secs = chrono::Utc::now().timestamp();
        match preview_rule_matches(rule, &self.profile.rss, &self.runtime, now_secs) {
            Ok(items) => {
                let rows: Vec<crate::RulePreviewRow> = items
                    .into_iter()
                    .take(80)
                    .map(|item| crate::RulePreviewRow {
                        title: item.title.into(),
                        matched: item.matched,
                        reason: item.reason.into(),
                    })
                    .collect();
                ui.set_rule_preview_rows(ModelRc::from(rows.as_slice()));
            }
            Err(err) => {
                ui.set_auto_notice(err.into());
                ui.set_rule_preview_rows(ModelRc::from(&[][..]));
            }
        }
    }

    fn sync_watch_rows(&self, ui: &App) {
        let rows: Vec<crate::WatchFolderRow> = self
            .profile
            .watch
            .folders
            .iter()
            .map(|w| crate::WatchFolderRow {
                id: w.id.clone().into(),
                folder: w.folder.to_string_lossy().as_ref().into(),
                save_folder: w
                    .save_folder
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "默认目录".into())
                    .into(),
                enabled: w.enabled,
                auto_start: w.auto_start,
            })
            .collect();
        ui.set_watch_folder_rows(ModelRc::from(rows.as_slice()));
    }

    fn sync_watch_candidate_rows(&self, ui: &App) {
        let rows: Vec<crate::WatchCandidateRow> = self
            .watch_candidates
            .iter()
            .map(|c| {
                let meta = format!(
                    "{} · {} 个文件 · {}",
                    c.torrent_name,
                    c.files_count,
                    size(c.total_bytes)
                );
                let target = c
                    .save_folder
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "跟随默认保存位置".into());
                crate::WatchCandidateRow {
                    fingerprint: c.fingerprint.clone().into(),
                    title: c.file_name.clone().into(),
                    meta: meta.into(),
                    target: target.into(),
                    seen: c.already_seen,
                }
            })
            .collect();
        ui.set_watch_candidate_rows(ModelRc::from(rows.as_slice()));
    }
}
