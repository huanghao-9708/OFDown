//! Receipts cover a final no-replace rename interrupted before SQLite commit.
//! Reconcile only content with the same file identities. Never follow links
//! while determining whether a result already belongs to this task.
use super::*;
use std::io::Read;

fn open_file(path: &Path) -> Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    opts.open(path).map_err(io)
}

fn file_hash(file: &mut fs::File, size: u64, buf: &mut [u8]) -> Result<Sha256> {
    let mut left = size;
    let mut hash = Sha256::new();
    while left > 0 {
        let count = left.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..count]).map_err(io)?;
        hash.update(&buf[..count]);
        left -= count as u64;
    }
    if file.metadata().map_err(io)?.len() != size {
        return Err("文件长度在校验期间变化".into());
    }
    Ok(hash)
}

fn same_file(job: &Job, path: &Path, bytes: u64, digest: &str) -> bool {
    let Ok(mut file) = open_file(path) else {
        return false;
    };
    file_id(&file).ok() == job.file_id
        && file.metadata().is_ok_and(|m| m.len() == bytes)
        && file_hash(&mut file, bytes, &mut vec![0; 256 * 1024])
            .is_ok_and(|hash| hex(hash) == digest)
}

/// Each entry has fixed-size storage. The database retains only the final hash.
#[derive(Default)]
pub(crate) struct TreeReceipt {
    files: Vec<[u8; 32]>,
}
impl TreeReceipt {
    pub(crate) fn add(&mut self, relative: &Path, id: &str, len: u64, data: Sha256) {
        let mut entry = Sha256::new();
        // Windows accepts both separators. Hash actual name components so
        // the receipt agrees with native paths returned by read_dir.
        entry.update((relative.components().count() as u64).to_le_bytes());
        for name in relative.iter() {
            let field = name.as_encoded_bytes();
            entry.update((field.len() as u64).to_le_bytes());
            entry.update(field);
        }
        entry.update((id.len() as u64).to_le_bytes());
        entry.update(id.as_bytes());
        entry.update(len.to_le_bytes());
        entry.update(data.finalize());
        self.files.push(entry.finalize().into());
    }

    pub(crate) fn finish(mut self) -> String {
        self.files.sort_unstable();
        let mut tree = Sha256::new_with_prefix(b"OFDown directory v1");
        for hash in self.files {
            tree.update(hash);
        }
        hex(tree)
    }

    fn visit(
        &mut self,
        root: &Path,
        path: &Path,
        depth: u8,
        remaining: &mut u64,
        buf: &mut [u8],
    ) -> Result<()> {
        if depth >= 64 || !intake::plain_folder(path)? {
            return Err("目录类型或层级异常".into());
        }
        let before = self.files.len();
        for item in fs::read_dir(path).map_err(io)? {
            let child = item.map_err(io)?.path();
            let meta = fs::symlink_metadata(&child).map_err(io)?;
            if meta.is_dir() {
                self.visit(root, &child, depth + 1, remaining, buf)?;
            } else {
                if !meta.is_file() || meta.len() > *remaining || self.files.len() >= 20_000 {
                    return Err("目录内容与种子不符".into());
                }
                let mut f = open_file(&child)?;
                let id = file_id(&f)?;
                let hash = file_hash(&mut f, meta.len(), buf)?;
                let name = child.strip_prefix(root).map_err(|_| "目标路径异常")?;
                self.add(name, &id, meta.len(), hash);
                *remaining -= meta.len();
            }
        }
        if self.files.len() == before {
            return Err("目录为空".into());
        }
        Ok(())
    }

    fn scan(root: &Path, mut limit: u64) -> Result<String> {
        let mut tree = Self::default();
        tree.visit(root, root, 0, &mut limit, &mut vec![0; 256 * 1024])?;
        Ok(tree.finish())
    }
}

pub(crate) fn recover(job: &mut Job) -> bool {
    if !job.eof
        || job.file_id.is_none()
        || job.total != Some(job.bytes)
        || (!job.expected.is_empty() && job.expected != job.digest)
    {
        return false;
    }
    let pending = job.part();
    let Ok(exists) = pending.try_exists() else {
        return false;
    };
    if job.directory {
        if job.tree_digest.is_empty()
            || !TreeReceipt::scan(&job.target(), job.bytes).is_ok_and(|d| d == job.tree_digest)
        {
            return false;
        }
        // A second interruption here is safe. Recovery works with or without
        // the staging file, and never deletes a replaced or modified file.
        let (size, digest) = job
            .bt_staging
            .as_ref()
            .map_or((job.bytes, job.digest.as_str()), |(size, digest)| {
                (*size, digest.as_str())
            });
        let kept =
            exists && (!same_file(job, &pending, size, digest) || platform::clean(job).is_err());
        job.complete();
        if kept {
            job.message = "文件夹已保存，暂存文件未能安全清理".into();
        }
    } else {
        if exists || !same_file(job, &job.target(), job.bytes, &job.digest) {
            return false;
        }
        job.complete();
    }
    true
}
