//! The saving policy applies at submission. Existing jobs keep their resolved paths.
use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveOptions {
    pub default_folder: Option<PathBuf>,
    pub category_group: String,
    pub torrent_on_add: Option<PathBuf>,
    pub torrent_on_finish: Option<PathBuf>,
}

impl SaveOptions {
    pub fn validate(&self) -> Result<()> {
        self.validate_changes(&Self::default())
    }

    pub fn validate_changes(&self, previous: &Self) -> Result<()> {
        if !self.category_group.is_empty()
            && (!valid_name(&self.category_group)
                || self.category_group.encode_utf16().count() > 64)
        {
            return Err("分类父文件夹需为单个有效名称，最多 64 个字符".into());
        }
        for (folder, old, label) in [
            (
                &self.default_folder,
                &previous.default_folder,
                "默认保存目录",
            ),
            (
                &self.torrent_on_add,
                &previous.torrent_on_add,
                "添加时种子副本目录",
            ),
            (
                &self.torrent_on_finish,
                &previous.torrent_on_finish,
                "完成后种子副本目录",
            ),
        ] {
            if folder != old
                && let Some(path) = folder
                && (!path.is_absolute() || !path.is_dir())
            {
                return Err(format!("{label}必须是已存在的绝对目录"));
            }
        }
        Ok(())
    }

    pub fn preview(&self, base: &Path, name: &str, categorized: bool) -> PathBuf {
        if !categorized {
            return base.to_owned();
        }
        base.join(&self.category_group).join(category(name))
    }
}

#[cfg(all(test, feature = "bt"))]
#[test]
fn seed_archive_preserves_existing_files_and_reuses_identical_copy() {
    let dir = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let original = dir.path().join(format!("{id}.torrent"));
    fs::write(&original, b"existing").unwrap();
    archive_torrent(dir.path(), &id, b"test-seed").unwrap();
    archive_torrent(dir.path(), &id, b"test-seed").unwrap();
    assert_eq!(fs::read(&original).unwrap(), b"existing");
    assert_eq!(
        fs::read(dir.path().join(format!("{id} (1).torrent"))).unwrap(),
        b"test-seed"
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    assert!(archive_torrent(&original, &id, b"other").is_err());
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowClose {
    ActiveTray,
    #[default]
    AlwaysTray,
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopOptions {
    pub active_double_pause: bool,
    pub done_double_reveal: bool,
    pub start_minimized: bool,
    pub close: WindowClose,
    pub tray_always: bool,
    pub tray_hint: bool,
    pub prevent_sleep: bool,
    pub recent_folders: u8,
}

impl Default for DesktopOptions {
    fn default() -> Self {
        Self {
            active_double_pause: false,
            done_double_reveal: false,
            start_minimized: false,
            close: WindowClose::AlwaysTray,
            tray_always: true,
            tray_hint: false,
            prevent_sleep: false,
            recent_folders: 8,
        }
    }
}

#[cfg(test)]
#[test]
fn desktop_options_default_to_close_to_tray_and_preserve_legacy_json() {
    let defaults = DesktopOptions::default();
    assert_eq!(defaults.close, WindowClose::AlwaysTray);
    assert!(defaults.tray_always);
    assert!(!defaults.tray_hint);

    // 兼容旧版本已显式保存的配置值
    let legacy: DesktopOptions = serde_json::from_str(
        r#"{"close":"ActiveTray","tray_always":false,"tray_hint":true,"recent_folders":6}"#,
    )
    .unwrap();
    assert_eq!(legacy.close, WindowClose::ActiveTray);
    assert!(!legacy.tray_always);
    assert!(legacy.tray_hint);
    assert_eq!(legacy.recent_folders, 6);

    // 旧版空设置对象反序列化后应自动启用新的默认托盘行为
    let upgraded: DesktopOptions = serde_json::from_str("{}").unwrap();
    assert_eq!(upgraded, defaults);
}

#[cfg(feature = "bt")]
pub(crate) fn archive_torrent(dir: &Path, id: &str, bytes: &[u8]) -> Result<()> {
    use std::io::{Read, Write};
    if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("任务编号无效，副本未生成".into());
    }
    if !dir.is_absolute() || !dir.is_dir() {
        return Err("副本目录不可用，已保留原文件".into());
    }
    let mut staged = tempfile::Builder::new()
        .prefix(".ofdown-torrent-")
        .tempfile_in(dir)
        .map_err(io)?;
    staged.write_all(bytes).map_err(io)?;
    staged.as_file().sync_all().map_err(io)?;
    for number in 0..100 {
        let name = if number == 0 {
            format!("{id}.torrent")
        } else {
            format!("{id} ({number}).torrent")
        };
        let path = dir.join(name);
        match staged.persist_noclobber(&path) {
            Ok(_) => return Ok(()),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                staged = e.file;
                if fs::symlink_metadata(&path)
                    .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
                    && let Ok(file) = fs::File::open(&path)
                {
                    let mut existing = Vec::new();
                    if file
                        .take(bytes.len() as u64 + 1)
                        .read_to_end(&mut existing)
                        .is_ok()
                        && existing == bytes
                    {
                        return Ok(());
                    }
                }
            }
            Err(e) => return Err(io(e.error)),
        }
    }
    Err("种子副本重名过多，请更换目录".into())
}
