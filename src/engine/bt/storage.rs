//! The peer engine sees only bounded offsets in one exclusive, OFDown-owned
//! staging file. It never opens a path supplied by a peer or a torrent.
use super::selection::PieceMap;
use anyhow::{Context, Result, ensure};
use librqbit::{
    ManagedTorrentShared, TorrentMetadata,
    storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage},
};
use std::{
    fs::File,
    path::Path,
    sync::{Arc, RwLock},
};

#[derive(Clone)]
pub(super) struct Factory {
    pub file: Arc<RwLock<Option<File>>>,
    pub info_hash: String,
    pub selection: PieceMap,
}

impl StorageFactory for Factory {
    type Storage = Pieces;
    fn create(
        &self,
        shared: &ManagedTorrentShared,
        meta: &TorrentMetadata,
    ) -> Result<Self::Storage> {
        ensure!(
            shared.info_hash.as_string() == self.info_hash,
            "torrent identity changed"
        );
        let ranges = meta
            .file_infos
            .iter()
            .map(|f| (f.offset_in_torrent, f.len))
            .collect();
        Ok(Pieces {
            file: RwLock::new(Some(self.file.clone())),
            ranges,
            selection: self.selection.clone(),
        })
    }
    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

type Shared = Arc<RwLock<Option<File>>>;
pub(super) struct Pieces {
    file: RwLock<Option<Shared>>,
    ranges: Vec<(u64, u64)>,
    selection: PieceMap,
}

fn read_at_exact(file: &File, mut pos: u64, mut buf: &mut [u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = file.seek_read(buf, pos)?;
        #[cfg(unix)]
        let n = file.read_at(buf, pos)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "unexpected eof",
            ));
        }
        pos += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

fn write_at_all(file: &File, mut pos: u64, mut buf: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = file.seek_write(buf, pos)?;
        #[cfg(unix)]
        let n = file.write_at(buf, pos)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "write zero",
            ));
        }
        pos += n as u64;
        buf = &buf[n..];
    }
    Ok(())
}

impl Pieces {
    fn position(&self, id: usize, offset: u64, size: usize) -> Result<Option<u64>> {
        let &(start, len) = self.ranges.get(id).context("bad file index")?;
        ensure!(
            offset <= len && size as u64 <= len - offset,
            "piece out of bounds"
        );
        let abs = start.checked_add(offset).context("invalid offset")?;
        Ok(self.selection.position(abs, size as u64))
    }
    fn access(&self, op: impl FnOnce(&File) -> std::io::Result<()>) -> Result<()> {
        let owner = self
            .file
            .read()
            .map_err(|_| anyhow::anyhow!("buffer unavailable"))?;
        let inner = owner
            .as_ref()
            .context("storage closed")?
            .read()
            .map_err(|_| anyhow::anyhow!("storage unavailable"))?;
        let file = inner.as_ref().context("storage closed")?;
        op(file)?;
        Ok(())
    }
}
impl TorrentStorage for Pieces {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> Result<()> {
        Ok(())
    }
    fn pread_exact(&self, id: usize, offset: u64, buf: &mut [u8]) -> Result<()> {
        if let Some(abs) = self.position(id, offset, buf.len())? {
            self.access(|f| read_at_exact(f, abs, buf))
        } else {
            // Initial checking walks the entire torrent. Returning an error for
            // a skipped piece would cause it to skip the rest of that file too.
            buf.fill(0);
            Ok(())
        }
    }
    fn pwrite_all(&self, id: usize, offset: u64, buf: &[u8]) -> Result<()> {
        let position = self.position(id, offset, buf.len())?;
        // The engine can end a vectored write with an empty slice at EOF.
        if buf.is_empty() {
            return Ok(());
        }
        let abs = position.context("unselected piece")?;
        self.access(|f| write_at_all(f, abs, buf))
    }
    fn remove_file(&self, _: usize, _: &Path) -> Result<()> {
        Ok(())
    }
    fn remove_directory_if_empty(&self, _: &Path) -> Result<()> {
        Ok(())
    }
    fn ensure_file_length(&self, id: usize, len: u64) -> Result<()> {
        ensure!(
            self.ranges.get(id).is_some_and(|r| r.1 == len),
            "torrent length changed"
        );
        Ok(())
    }
    fn take(&self) -> Result<Box<dyn TorrentStorage>> {
        let shared = self
            .file
            .write()
            .map_err(|_| anyhow::anyhow!("storage unavailable"))?
            .take()
            .context("storage closed")?;
        Ok(Box::new(Self {
            file: RwLock::new(Some(shared)),
            ranges: self.ranges.clone(),
            selection: self.selection.clone(),
        }))
    }
}

/// 已完成发布的成品只读映射槽位；padding 条目为 `None`（按 BEP-47 返回全零字节）。
#[derive(Clone)]
pub(super) struct SeedFileSlot {
    pub file: Option<Arc<File>>,
    pub len: u64,
}

/// 用于纯做种模式的只读存储后端：以只读句柄按片偏移读出已交付文件，严格拒绝任何写入或删除请求。
#[derive(Clone)]
pub(super) struct ReadOnlyFactory {
    pub info_hash: String,
    pub slots: Vec<SeedFileSlot>,
}

impl StorageFactory for ReadOnlyFactory {
    type Storage = ReadOnlyPieces;
    fn create(
        &self,
        shared: &ManagedTorrentShared,
        meta: &TorrentMetadata,
    ) -> Result<Self::Storage> {
        ensure!(
            shared.info_hash.as_string() == self.info_hash,
            "做种元数据信息哈希不一致"
        );
        ensure!(
            meta.file_infos.len() == self.slots.len(),
            "做种文件条目数量不一致"
        );
        for (slot, fi) in self.slots.iter().zip(meta.file_infos.iter()) {
            ensure!(slot.len == fi.len, "做种文件长度不一致");
        }
        Ok(ReadOnlyPieces {
            slots: RwLock::new(self.slots.clone()),
        })
    }
    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

pub(super) struct ReadOnlyPieces {
    slots: RwLock<Vec<SeedFileSlot>>,
}

impl TorrentStorage for ReadOnlyPieces {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> Result<()> {
        Ok(())
    }
    fn pread_exact(&self, id: usize, offset: u64, buf: &mut [u8]) -> Result<()> {
        let slot = {
            let guard = self
                .slots
                .read()
                .map_err(|_| anyhow::anyhow!("read storage unavailable"))?;
            guard.get(id).cloned().context("bad seed file index")?
        };
        ensure!(
            offset <= slot.len && buf.len() as u64 <= slot.len - offset,
            "seed read out of bounds"
        );
        match slot.file {
            Some(ref file) => read_at_exact(file, offset, buf).map_err(Into::into),
            None => {
                buf.fill(0);
                Ok(())
            }
        }
    }
    fn pwrite_all(&self, _: usize, _: u64, _: &[u8]) -> Result<()> {
        anyhow::bail!("只读做种模式禁止向本地文件写入")
    }
    fn remove_file(&self, _: usize, _: &Path) -> Result<()> {
        Ok(())
    }
    fn remove_directory_if_empty(&self, _: &Path) -> Result<()> {
        Ok(())
    }
    fn ensure_file_length(&self, id: usize, len: u64) -> Result<()> {
        let guard = self
            .slots
            .read()
            .map_err(|_| anyhow::anyhow!("read storage unavailable"))?;
        let slot = guard.get(id).context("bad seed file index")?;
        ensure!(slot.len == len, "seed file length changed");
        Ok(())
    }
    fn take(&self) -> Result<Box<dyn TorrentStorage>> {
        let cloned = self
            .slots
            .read()
            .map_err(|_| anyhow::anyhow!("read storage unavailable"))?
            .clone();
        Ok(Box::new(Self {
            slots: RwLock::new(cloned),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn readonly_pieces_reads_cleanly_and_blocks_all_writes_or_removes() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("asset.bin");
        let original = b"immutable-seed-bytes-0123456789";
        fs::write(&file_path, original).unwrap();

        let ro = fs::File::open(&file_path).unwrap();
        let pieces = ReadOnlyPieces {
            slots: RwLock::new(vec![
                SeedFileSlot {
                    file: Some(Arc::new(ro)),
                    len: original.len() as u64,
                },
                SeedFileSlot {
                    file: None,
                    len: 16,
                },
            ]),
        };
        let mut buf = vec![0u8; original.len()];
        pieces.pread_exact(0, 0, &mut buf).unwrap();
        assert_eq!(&buf, original);

        let mut pad = vec![1u8; 16];
        pieces.pread_exact(1, 0, &mut pad).unwrap();
        assert!(pad.iter().all(|&b| b == 0));

        assert!(pieces.ensure_file_length(0, original.len() as u64).is_ok());
        assert!(pieces.ensure_file_length(0, 4).is_err());

        let err = pieces.pwrite_all(0, 0, b"tamper").unwrap_err().to_string();
        assert!(err.contains("禁止"), "{err}");
        pieces.remove_file(0, &file_path).unwrap();
        assert_eq!(fs::read(&file_path).unwrap(), original);
    }
}
