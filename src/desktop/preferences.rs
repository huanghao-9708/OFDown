use super::*;
use ofdown::{DesktopOptions, SaveOptions, WindowClose};
use std::io::Write;

#[derive(Default)]
pub(super) struct RecentFolders {
    entries: Vec<PathBuf>,
    fallback: PathBuf,
}

impl RecentFolders {
    pub fn load(root: &Path, limit: u8) -> Self {
        let list = root.join("recent-folders.json");
        let mut entries: Vec<PathBuf> = if list.exists() {
            fs::read(&list)
                .ok()
                .and_then(|data| serde_json::from_slice(&data).ok())
                .unwrap_or_default()
        } else {
            fs::read_to_string(root.join("folder"))
                .ok()
                .map(PathBuf::from)
                .into_iter()
                .collect()
        };
        let fallback = dirs::download_dir()
            .filter(|p| p.is_dir())
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        #[cfg(feature = "smoke")]
        let fallback = std::env::var_os("OFDOWN_SMOKE_DIR")
            .map(PathBuf::from)
            .unwrap_or(fallback);
        entries.truncate(usize::from(limit));
        Self { entries, fallback }
    }

    pub fn initial<'a>(&'a self, options: &'a SaveOptions) -> &'a Path {
        // If a configured disk is temporarily unavailable, keep its path in the form.
        // The path is validated on submission, so no file goes to an unintended disk.
        if let Some(folder) = &options.default_folder {
            return folder;
        }
        self.entries
            .iter()
            .find(|p| p.is_dir())
            .unwrap_or(&self.fallback)
    }

    pub fn show(&self, ui: &App) {
        ui.set_recent_folders(ModelRc::new(VecModel::from(
            self.entries
                .iter()
                .filter(|p| p.is_dir())
                .map(|p| SharedString::from(p.to_string_lossy().as_ref()))
                .collect::<Vec<_>>(),
        )));
    }

    pub fn remember(&mut self, root: &Path, folder: &Path, limit: u8) -> ofdown::Result<()> {
        if !folder.is_absolute() || !folder.is_dir() || limit == 0 {
            return Ok(());
        }
        let path = std::path::absolute(folder).unwrap_or_else(|_| folder.to_owned());
        self.entries.retain(|existing| {
            if cfg!(windows) {
                !existing
                    .to_string_lossy()
                    .to_lowercase()
                    .eq(&path.to_string_lossy().to_lowercase())
            } else {
                existing != &path
            }
        });
        self.entries.insert(0, path);
        self.trim(root, limit)
    }

    pub fn trim(&mut self, root: &Path, limit: u8) -> ofdown::Result<()> {
        self.entries.truncate(usize::from(limit));
        self.save(root)
    }

    pub fn clear(&mut self, root: &Path) -> ofdown::Result<()> {
        self.trim(root, 0)
    }

    fn save(&self, root: &Path) -> ofdown::Result<()> {
        let save = || -> std::io::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(root)?;
            serde_json::to_writer(file.as_file_mut(), &self.entries)?;
            file.flush()?;
            file.as_file().sync_all()?;
            file.persist(root.join("recent-folders.json"))?;
            Ok(())
        };
        save().map_err(|_| "无法保存最近使用的目录".into())
    }
}

pub(super) fn load(ui: &App, root: &Path, settings: DesktopOptions, paths: &SaveOptions) {
    let display = |p: &Option<PathBuf>| -> SharedString {
        p.as_ref()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into()
    };
    let default_folder = paths
        .default_folder
        .clone()
        .unwrap_or_else(|| ofdown::config::default_download_folder(root));
    ui.set_default_folder(default_folder.to_string_lossy().as_ref().into());
    ui.set_torrent_add_folder(display(&paths.torrent_on_add));
    ui.set_torrent_done_folder(display(&paths.torrent_on_finish));
    ui.set_archive_group(paths.category_group.clone().into());
    ui.set_recent_limit(settings.recent_folders.to_string().into());
    ui.set_double_pause(settings.active_double_pause);
    ui.set_double_reveal(settings.done_double_reveal);
    ui.set_start_minimized(settings.start_minimized);
    ui.set_close_mode(match settings.close {
        WindowClose::ActiveTray => 0,
        WindowClose::AlwaysTray => 1,
        WindowClose::Exit => 2,
    });
    ui.set_tray_always(settings.tray_always);
    ui.set_tray_hint(settings.tray_hint);
    ui.set_prevent_sleep(settings.prevent_sleep);
}

pub(super) fn read(
    ui: &App,
    root: &Path,
    previous: &SaveOptions,
) -> ofdown::Result<(DesktopOptions, SaveOptions)> {
    let read_path = |raw: SharedString| (!raw.trim().is_empty()).then(|| PathBuf::from(raw.trim()));
    let default_folder = read_path(ui.get_default_folder())
        .or_else(|| Some(ofdown::config::default_download_folder(root)));
    let paths = SaveOptions {
        default_folder,
        category_group: ui.get_archive_group().trim().into(),
        torrent_on_add: read_path(ui.get_torrent_add_folder()),
        torrent_on_finish: read_path(ui.get_torrent_done_folder()),
    };
    let history = ui
        .get_recent_limit()
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|n| *n <= 20);
    let Some(recent_folders) = history else {
        ui.set_section(6);
        return Err("最近保存目录可保留 0–20 条".into());
    };
    paths
        .validate_changes(previous)
        .inspect_err(|_| ui.set_section(6))?;
    Ok((
        DesktopOptions {
            active_double_pause: ui.get_double_pause(),
            done_double_reveal: ui.get_double_reveal(),
            start_minimized: ui.get_start_minimized(),
            close: match ui.get_close_mode() {
                1 => WindowClose::AlwaysTray,
                2 => WindowClose::Exit,
                _ => WindowClose::ActiveTray,
            },
            tray_always: ui.get_tray_always(),
            tray_hint: ui.get_tray_hint(),
            prevent_sleep: ui.get_prevent_sleep(),
            recent_folders,
        },
        paths,
    ))
}

#[derive(Default)]
pub(super) struct Awake(bool);

impl Awake {
    pub fn update(&mut self, required: bool) -> bool {
        if required == self.0 {
            return true;
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Power::{
                ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
            };
            let state = ES_CONTINUOUS | if required { ES_SYSTEM_REQUIRED } else { 0 };
            // The window event loop owns the request and releases it on this thread.
            if unsafe { SetThreadExecutionState(state) } == 0 {
                return false;
            }
        }
        self.0 = required;
        true
    }
}
impl Drop for Awake {
    fn drop(&mut self) {
        let _ = self.update(false);
    }
}

#[cfg(test)]
#[test]
fn recent_directories_upgrade_trim_and_clear_without_deleting_files() {
    let tmp = tempfile::tempdir().unwrap();
    let first = tmp.path().join("视频");
    let second = tmp.path().join("文档");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    fs::write(
        tmp.path().join("folder"),
        first.to_string_lossy().as_bytes(),
    )
    .unwrap();
    let mut recent = RecentFolders::load(tmp.path(), 8);
    assert_eq!(recent.entries.as_slice(), std::slice::from_ref(&first));
    recent.remember(tmp.path(), &second, 1).unwrap();
    assert_eq!(
        RecentFolders::load(tmp.path(), 8).entries.as_slice(),
        std::slice::from_ref(&second)
    );
    recent.clear(tmp.path()).unwrap();
    assert!(RecentFolders::load(tmp.path(), 8).entries.is_empty());
    assert!(first.is_dir() && second.is_dir());
}
