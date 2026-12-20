//! Expand verified multi-file torrents in a fresh directory on the same
//! volume. The final directory appears in one no-replace rename.
use super::*;

pub(super) fn publish(
    db: &Db,
    j: &mut Job,
    mut file: fs::File,
    plan: &Layout,
    selected: &selection::Selection,
    stop: &watch::Receiver<bool>,
    notify: &dyn Fn(&Job),
) -> Result<()> {
    let mut staging = tempfile::Builder::new();
    staging.prefix(".ofdown-unpack-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage = staging.tempdir_in(&j.folder).map_err(io)?;
    let mut receipt = publication::TreeReceipt::default();
    j.phase = Phase::Publishing;
    j.strategy = "BT · 正在保存文件夹".into();
    notify(j);
    let mut buf = vec![0u8; 512 * 1024];
    let mut checked_dirs = std::collections::HashSet::new();
    for entry in plan.entries.iter().filter(|entry| selected.includes(entry)) {
        if *stop.borrow() {
            return Ok(());
        }
        let mut path = stage.path().to_owned();
        if let Some(parent) = entry.name.parent() {
            for part in parent.components() {
                path.push(part.as_os_str());
                if checked_dirs.insert(path.clone()) {
                    if let Err(e) = fs::create_dir(&path)
                        && e.kind() != std::io::ErrorKind::AlreadyExists
                    {
                        return Err(io(e));
                    }
                    if !intake::plain_folder(&path)? {
                        return Err("BT 目标目录类型发生变化".into());
                    }
                }
            }
        }
        path.push(entry.name.file_name().ok_or("种子文件名无效")?);
        let mut out = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(io)?;
        if entry.len > 0 {
            let pos = selected
                .map
                .position(entry.start, entry.len)
                .ok_or("BT 文件偏移异常")?;
            file.seek(SeekFrom::Start(pos)).map_err(io)?;
        }
        let mut hash = Sha256::new();
        let mut left = entry.len;
        while left > 0 {
            if *stop.borrow() {
                return Ok(());
            }
            let n = left.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n]).map_err(io)?;
            out.write_all(&buf[..n]).map_err(io)?;
            hash.update(&buf[..n]);
            left -= n as u64;
        }
        out.sync_all().map_err(io)?;
        receipt.add(&entry.name, &file_id(&out)?, entry.len, hash);
        drop(out);
        mark_internet(&path)?;
    }
    j.tree_digest = receipt.finish();
    let original = j.name.clone();
    for _ in 0..32 {
        j.name = candidate(&j.folder, &original, |_| false)?;
        db.save_progress(j)?;
        match platform::rename_exclusive(stage.path(), &j.target()) {
            Ok(()) => {
                let _ = stage.keep();
                drop(file);
                let cleaned = platform::clean(j);
                j.complete();
                if cleaned.is_err() {
                    j.message = "文件夹已保存，暂存文件未能安全清理".into();
                }
                return db.save_progress(j);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io(e)),
        }
    }
    Err("文件夹重名，请重试".into())
}

/// 当策略要求“不建子目录”且仅选中单个有效文件（如剔除了填充文件或从多文件种子单选其一）时，
/// 将该文件单独提取至同盘临时文件并原子重命名至目标目录。
pub(super) fn publish_single(
    db: &Db,
    j: &mut Job,
    mut file: fs::File,
    entry: &Entry,
    selected: &selection::Selection,
    stop: &watch::Receiver<bool>,
) -> Result<()> {
    let mut staging = tempfile::Builder::new();
    staging.prefix(".ofdown-one-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(fs::Permissions::from_mode(0o600));
    }
    let mut temp = staging.tempfile_in(&j.folder).map_err(io)?;
    j.phase = Phase::Publishing;
    j.strategy = "BT · 正在保存文件".into();
    if entry.len > 0 {
        let pos = selected
            .map
            .position(entry.start, entry.len)
            .ok_or("BT 文件偏移异常")?;
        file.seek(SeekFrom::Start(pos)).map_err(io)?;
    }
    let mut buf = vec![0u8; 512 * 1024];
    let mut left = entry.len;
    let mut hash = Sha256::new();
    while left > 0 {
        if *stop.borrow() {
            return Ok(());
        }
        let n = left.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n]).map_err(io)?;
        temp.write_all(&buf[..n]).map_err(io)?;
        hash.update(&buf[..n]);
        left -= n as u64;
    }
    temp.as_file().sync_all().map_err(io)?;
    mark_internet(temp.path())?;
    j.digest = hex(hash);
    let original = j.name.clone();
    for _ in 0..32 {
        j.name = candidate(&j.folder, &original, |_| false)?;
        db.save_progress(j)?;
        match crate::platform::rename_checked(temp.as_file(), temp.path(), &j.target()) {
            Ok(()) => {
                let _ = temp.keep();
                drop(file);
                let cleaned = platform::clean(j);
                j.complete();
                if cleaned.is_err() {
                    j.message = "文件已保存，暂存文件未能安全清理".into();
                }
                return db.save_progress(j);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io(e)),
        }
    }
    Err("目标文件名冲突，请重试".into())
}
