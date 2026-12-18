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
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub(super) struct Factory {
    pub file: Arc<Mutex<Option<File>>>,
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
            file: Mutex::new(Some(self.file.clone())),
            ranges,
            selection: self.selection.clone(),
        })
    }
    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

type Shared = Arc<Mutex<Option<File>>>;
pub(super) struct Pieces {
    file: Mutex<Option<Shared>>,
    ranges: Vec<(u64, u64)>,
    selection: PieceMap,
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
    fn access(&self, abs: u64, op: impl FnOnce(&mut File) -> std::io::Result<()>) -> Result<()> {
        let owner = self
            .file
            .lock()
            .map_err(|_| anyhow::anyhow!("buffer unavailable"))?;
        let mut inner = owner
            .as_ref()
            .context("storage closed")?
            .lock()
            .map_err(|_| anyhow::anyhow!("storage unavailable"))?;
        let file = inner.as_mut().context("storage closed")?;
        file.seek(SeekFrom::Start(abs))?;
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
            self.access(abs, |f| f.read_exact(buf))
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
        self.access(abs, |f| f.write_all(buf))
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
            .lock()
            .map_err(|_| anyhow::anyhow!("storage unavailable"))?
            .take()
            .context("storage closed")?;
        Ok(Box::new(Self {
            file: Mutex::new(Some(shared)),
            ranges: self.ranges.clone(),
            selection: self.selection.clone(),
        }))
    }
}
