//! Shared ordered sink for FTP and HLS. HLS only commits complete media
//! units. After interruption the writer discards the uncommitted tail.
use super::*;

pub(super) struct Sink<'a> {
    pub job: &'a mut Job,
    pub db: &'a Db,
    pub writer: BufferedWriter<'a>,
    pub hash: &'a mut Sha256,
    pub limits: &'a Limits,
    pub notify: &'a dyn Fn(&Job),
    prev: u64,
    last: Instant,
    saved: Instant,
    durable: u64,
}

impl<'a> Sink<'a> {
    pub fn new(
        job: &'a mut Job,
        db: &'a Db,
        file: &'a mut fs::File,
        hash: &'a mut Sha256,
        limits: &'a Limits,
        notify: &'a dyn Fn(&Job),
    ) -> Self {
        let prev = job.bytes;
        Self {
            job,
            db,
            writer: BufferedWriter::new(file),
            hash,
            limits,
            notify,
            prev,
            last: Instant::now(),
            saved: Instant::now(),
            durable: prev,
        }
    }

    pub fn start(&mut self, note: &str) -> Result<()> {
        if self.job.total.is_some_and(|n| n < self.job.bytes) {
            return Err("远端文件已变短，保留原进度".into());
        }
        if let Some(n) = self.job.total
            && n - self.job.bytes > available(&self.job.folder)?
        {
            return Err("保存盘空间不足，释放空间后可重试".into());
        }
        self.job.strategy = note.into();
        self.job.phase = Phase::Running;
        self.job.lanes = 1;
        self.db.save_progress(self.job)?;
        (self.notify)(self.job);
        Ok(())
    }

    pub async fn write(&mut self, buf: &[u8]) -> Result<()> {
        for chunk in buf.chunks(self.limits.quantum().clamp(1, 256 * 1024)) {
            self.limits.charge(chunk.len()).await;
            let n = self
                .job
                .bytes
                .checked_add(chunk.len() as u64)
                .ok_or("文件过大")?;
            if self.job.total.is_some_and(|total| n > total) {
                return Err("响应超过声明长度，已停止写入".into());
            }
            self.writer.write(chunk).map_err(io)?;
            self.hash.update(chunk);
            self.job.bytes = n;
            if self.job.protocol == Protocol::Ftp
                && (n - self.durable >= 16 * 1024 * 1024
                    || self.saved.elapsed() >= Duration::from_secs(2))
            {
                self.commit()?;
            }
            if self.last.elapsed() >= Duration::from_millis(250) {
                self.job.rate = (n - self.prev) as f64 / self.last.elapsed().as_secs_f64();
                self.prev = n;
                self.last = Instant::now();
                (self.notify)(self.job);
            }
        }
        Ok(())
    }
    pub fn commit(&mut self) -> Result<()> {
        self.writer.flush().map_err(io)?;
        checkpoint(self.db, self.job, self.writer.file(), self.hash)?;
        self.saved = Instant::now();
        self.durable = self.job.bytes;
        Ok(())
    }
    pub fn interrupted(&mut self) -> Result<()> {
        if self.job.protocol == Protocol::Ftp {
            return self.commit();
        }
        self.writer.discard();
        let prior = self.db.get(&self.job.id).ok_or("无法读取上次分片进度")?;
        self.job.bytes = prior.bytes;
        self.job.units_done = prior.units_done;
        self.job.digest = prior.digest;
        self.writer.file().set_len(self.job.bytes).map_err(io)?;
        self.writer.file().sync_all().map_err(io)
    }

    pub async fn transfer(
        &mut self,
        client: &Client,
        stop: &mut watch::Receiver<bool>,
    ) -> Result<bool> {
        let result = tokio::select! {
            biased;
            _ = stop.changed() => None,
            result = async {
                match self.job.protocol {
                    Protocol::Ftp => super::ftp::download(self).await,
                    Protocol::Hls => super::hls::download(self, client).await,
                    _ => unreachable!(),
                }
            } => Some(result),
        };
        match result {
            Some(Ok(())) => {
                if self.job.total.is_some_and(|total| total != self.job.bytes) {
                    self.interrupted()?;
                    return Err("文件长度与服务器声明不符，已保留进度".into());
                }
                self.job.total = Some(self.job.bytes);
                self.job.eof = true;
                self.job.phase = Phase::Checking;
                self.job.lanes = 0;
                self.job.rate = 0.;
                self.commit()?;
                (self.notify)(self.job);
                Ok(true)
            }
            other => {
                self.interrupted()?;
                other.transpose().map(|_| false)
            }
        }
    }
}
