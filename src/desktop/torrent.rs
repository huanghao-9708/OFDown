use super::*;
use crate::TorrentRow;
use ofdown::{BtFile, BtPreview, BtSelection};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Draft {
    state: Arc<Mutex<Selection>>,
    request: Option<tokio::task::AbortHandle>,
}

#[derive(Default)]
struct Selection {
    preview: Option<BtPreview>,
    chosen: BTreeSet<usize>,
    prefix: String,
}

impl Draft {
    pub fn close(&mut self, ui: &App) {
        if let Some(request) = self.request.take() {
            request.abort();
        }
        ui.set_request_id(ui.get_request_id().wrapping_add(1));
        ui.set_torrent_loading(false);
    }

    pub fn open(&mut self, ui: &App, service: &Service) {
        self.close(ui);
        ui.set_modal(11);
        ui.set_warning("".into());
        ui.set_torrent_query("".into());
        ui.set_torrent_name("".into());
        ui.set_torrent_loading(true);
        self.state = Arc::new(Mutex::new(Selection::default()));
        self.state.lock().unwrap().render(ui);
        let id = ui.get_request_id();
        let state = self.state.clone();
        let weak = ui.as_weak();
        self.request = Some(service.preview_torrent(
            ui.get_url().to_string(),
            ui.get_public_magnet(),
            move |result| {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if ui.get_modal() != 11 || ui.get_request_id() != id {
                        return;
                    }
                    ui.set_torrent_loading(false);
                    match result {
                        Ok(preview) => {
                            let mut state = state.lock().unwrap();
                            state.chosen = preview.files.iter().map(|file| file.index).collect();
                            ui.set_torrent_name(preview.name.clone().into());
                            state.preview = Some(preview);
                            state.render(&ui);
                        }
                        Err(e) => ui.set_warning(e.into()),
                    }
                });
            },
        ));
    }

    pub fn action(&self, ui: &App, cmd: &str, id: &str) {
        let mut state = self.state.lock().unwrap();
        match cmd {
            "torrent-folder" => state.prefix = id.to_owned(),
            "torrent-parent" => {
                let parent = state
                    .prefix
                    .trim_end_matches('/')
                    .rfind('/')
                    .map_or(0, |i| i + 1);
                state.prefix.truncate(parent);
            }
            "torrent-file" => {
                if let Ok(index) = id.parse::<usize>()
                    && !state.chosen.remove(&index)
                {
                    state.chosen.insert(index);
                }
            }
            "torrent-all" | "torrent-none" | "torrent-invert" => {
                let ids = state
                    .visible(ui)
                    .into_iter()
                    .map(|file| file.index)
                    .collect::<Vec<_>>();
                for id in ids {
                    match cmd {
                        "torrent-all" => {
                            state.chosen.insert(id);
                        }
                        "torrent-none" => {
                            state.chosen.remove(&id);
                        }
                        _ => {
                            if !state.chosen.remove(&id) {
                                state.chosen.insert(id);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        state.render(ui);
    }

    pub fn selection(&self) -> Option<BtSelection> {
        let state = self.state.lock().unwrap();
        let preview = state.preview.as_ref()?;
        if !preview
            .files
            .iter()
            .any(|f| f.bytes > 0 && state.chosen.contains(&f.index))
        {
            return None;
        }
        Some(BtSelection {
            info_hash: preview.info_hash.clone(),
            files: state.chosen.iter().copied().collect(),
        })
    }
}

impl Selection {
    fn visible(&self, ui: &App) -> Vec<&BtFile> {
        let query = ui.get_torrent_query().trim().to_lowercase();
        self.preview
            .iter()
            .flat_map(|preview| &preview.files)
            .filter(|entry| {
                entry.path.starts_with(&self.prefix)
                    && (query.is_empty() || entry.path.to_lowercase().contains(&query))
            })
            .collect()
    }

    fn render(&self, ui: &App) {
        let mut files = Vec::new();
        let mut dirs = BTreeMap::new();
        let filtered = !ui.get_torrent_query().trim().is_empty();
        let visible = self.visible(ui);
        for file in &visible {
            let path = file.path.strip_prefix(&self.prefix).unwrap_or(&file.path);
            if !filtered && let Some((dir, _)) = path.split_once('/') {
                *dirs.entry(dir).or_insert(0u64) += file.bytes;
                continue;
            }
            files.push(TorrentRow {
                key: file.index.to_string().into(),
                name: path.into(),
                bytes: size(file.bytes).into(),
                folder: false,
                checked: self.chosen.contains(&file.index),
            });
        }
        let rows: Vec<_> = dirs
            .into_iter()
            .map(|(dir, bytes)| TorrentRow {
                key: format!("{}{dir}/", self.prefix).into(),
                name: dir.into(),
                bytes: size(bytes).into(),
                folder: true,
                checked: false,
            })
            .chain(files)
            .collect();
        ui.set_torrent_rows(ModelRc::from(rows.as_slice()));
        ui.set_torrent_folder(self.prefix.clone().into());
        ui.set_torrent_visible(!visible.is_empty());
        let Some(preview) = &self.preview else {
            ui.set_torrent_summary("".into());
            ui.set_torrent_ready(false);
            return;
        };
        let bytes = preview
            .files
            .iter()
            .filter(|f| self.chosen.contains(&f.index))
            .map(|f| f.bytes)
            .sum();
        ui.set_torrent_summary(
            format!(
                "已选 {} / {} 个文件 · {}",
                self.chosen.len(),
                preview.files.len(),
                size(bytes)
            )
            .into(),
        );
        ui.set_torrent_ready(bytes > 0);
    }
}
