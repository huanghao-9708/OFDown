//! Linux/macOS local filesystem, process locks and user-private URL encryption.
use super::*;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use std::{
    ffi::CString,
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
};

fn cpath(p: &Path) -> Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| "无效路径".into())
}

pub fn available(path: &Path) -> Result<u64> {
    let raw = cpath(path)?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: stat is writable and the NUL-terminated path lives through the call.
    if unsafe { libc::statvfs(raw.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io(std::io::Error::last_os_error()));
    }
    // SAFETY: successful statvfs initialized all fields.
    let stat = unsafe { stat.assume_init() };
    Ok((u128::from(stat.f_bavail) * u128::from(stat.f_frsize)).min(u128::from(u64::MAX)) as u64)
}

pub(crate) fn file_id(f: &fs::File) -> Result<String> {
    let meta = f.metadata().map_err(io)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err("文件类型或链接数量发生变化".into());
    }
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

pub(crate) fn open_part(job: &Job, new: bool) -> Result<fs::File> {
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(new)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(job.part())
        .map_err(io)?;
    f.try_lock().map_err(|_| "临时文件正在使用")?;
    Ok(f)
}

pub(crate) fn clean(job: &Job) -> Result<()> {
    if job.completed_at.is_none()
        && !matches!(job.phase, Phase::Done | Phase::Seeding)
        && job.part().try_exists().map_err(io)?
    {
        let f = open_part(job, false)?;
        if Some(file_id(&f)?) != job.file_id {
            return Err("临时文件已被替换，未删除任何内容".into());
        }
        fs::remove_file(job.part()).map_err(io)?;
    }
    Ok(())
}

pub(crate) fn rename_checked(file: &fs::File, src: &Path, dest: &Path) -> std::io::Result<()> {
    let expected = file.metadata()?;
    let observed = src.symlink_metadata()?;
    if expected.dev() != observed.dev() || expected.ino() != observed.ino() || observed.nlink() != 1
    {
        return Err(std::io::Error::other("待保存文件发生变化"));
    }
    rename_exclusive(src, dest)
}

pub(crate) fn rename_exclusive(src: &Path, dest: &Path) -> std::io::Result<()> {
    let old = CString::new(src.as_os_str().as_bytes())?;
    let new = CString::new(dest.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    // SAFETY: both paths remain NUL-terminated until the system call returns.
    let result = unsafe {
        // Some musl releases expose the syscall number but no libc wrapper.
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            old.as_ptr(),
            libc::AT_FDCWD,
            new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    // SAFETY: both paths remain NUL-terminated until the system call returns.
    let result = unsafe { libc::renamex_np(old.as_ptr(), new.as_ptr(), libc::RENAME_EXCL) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub(crate) fn mark_internet(_path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let path = cpath(_path)?;
        let value = format!(
            "0081;{:x};OFDown;{}",
            chrono::Utc::now().timestamp(),
            uuid::Uuid::new_v4()
        );
        // SAFETY: name and path are C strings, the value buffer is valid for its byte length.
        if unsafe {
            libc::setxattr(
                path.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        } != 0
        {
            return Err(io(std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

pub(crate) fn private_folder(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(io)?;
    let meta = path.symlink_metadata().map_err(io)?;
    // SAFETY: geteuid takes no pointers.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err("数据目录必须属于当前用户且权限为 0700，请检查 OFDOWN_HOME".into());
    }
    Ok(())
}

fn local_key(root: &Path, protect: bool) -> Result<aead::LessSafeKey> {
    private_folder(root)?;
    let path = root.join("source.key");
    // Publish a complete key atomically. A second CLI or browser process
    // can race the first request before any task exists in this profile.
    if protect && !path.try_exists().map_err(io)? {
        let mut staged = tempfile::Builder::new()
            .prefix(".key-")
            .tempfile_in(root)
            .map_err(io)?;
        let mut new = [0u8; 32];
        SystemRandom::new()
            .fill(&mut new)
            .map_err(|_| "无法创建本地密钥")?;
        staged.write_all(&new).map_err(io)?;
        staged.as_file().sync_all().map_err(io)?;
        match rename_exclusive(staged.path(), &path) {
            Ok(()) => fs::File::open(root)
                .and_then(|d| d.sync_all())
                .map_err(io)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(io(e)),
        }
    }
    let mut f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(io)?;
    let meta = f.metadata().map_err(io)?;
    // SAFETY: geteuid takes no pointers.
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
        || meta.len() != 32
    {
        return Err("本地密钥权限或格式异常".into());
    }
    let mut raw = [0u8; 32];
    f.read_exact(&mut raw).map_err(io)?;
    let key = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &raw).map_err(|_| "本地密钥无效")?;
    Ok(aead::LessSafeKey::new(key))
}

pub(crate) fn crypt(root: &Path, input: &[u8], protect: bool) -> Result<Vec<u8>> {
    let key = local_key(root, protect)?;
    let aad = aead::Aad::from(b"OFDown source v1");
    let mut nonce = [0; 12];
    if protect {
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| "无法生成随机数")?;
        let mut out = input.to_vec();
        key.seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aad, &mut out)
            .map_err(|_| "无法保存下载地址")?;
        Ok([nonce.as_slice(), &out].concat())
    } else {
        let (prefix, data) = input.split_at_checked(12).ok_or("地址数据损坏")?;
        nonce.copy_from_slice(prefix);
        let mut buf = data.to_vec();
        let plain = key
            .open_in_place(aead::Nonce::assume_unique_for_key(nonce), aad, &mut buf)
            .map_err(|_| "无法解密下载地址")?;
        Ok(plain.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, sync::Barrier, thread};

    #[test]
    fn concurrent_first_use_publishes_one_complete_private_key() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("data");
        private_folder(&root).unwrap();
        let gate = Barrier::new(12);
        thread::scope(|scope| {
            for n in 0..12u8 {
                let root = &root;
                let gate = &gate;
                scope.spawn(move || {
                    gate.wait();
                    let frame = crypt(root, &[n], true).unwrap();
                    assert_eq!(crypt(root, &frame, false).unwrap(), [n]);
                });
            }
        });
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let key = root.join("source.key");
        let meta = key.metadata().unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600);
        let mut frame = crypt(&root, b"test", true).unwrap();
        frame[12] ^= 1;
        assert!(crypt(&root, &frame, false).is_err());
        fs::set_permissions(key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(crypt(&root, b"test", true).is_err());
    }
}
