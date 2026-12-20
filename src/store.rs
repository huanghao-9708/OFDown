use super::*;
use crate::discovery::Discovery;
pub(crate) use crate::platform::crypt;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
pub(crate) struct Db(Connection, PathBuf);

pub const PAGE_SIZE: usize = 100;
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct HistoryFilter {
    pub query: String,
    pub kind: String,
    pub oldest: bool,
    pub page: usize,
}
#[derive(Default, Clone, Debug)]
pub struct History {
    pub filter: HistoryFilter,
    pub total: usize,
}
impl History {
    pub fn pages(&self) -> usize {
        self.total.div_ceil(PAGE_SIZE).max(1)
    }
}

fn decode(data: &str, order: i64, kib: u32) -> Result<Job> {
    let mut job =
        serde_json::from_str::<Job>(data).map_err(|_| "任务库格式异常，已保留原始数据")?;
    if !valid_name(&job.name)
        || !job.folder.is_absolute()
        || job.id.len() != 32
        || !job.id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("任务库包含无效路径或任务标识".into());
    }
    job.limit_kib = kib;
    job.order = order;
    Ok(job)
}
fn db_err(err: rusqlite::Error) -> String {
    format!("任务库操作失败 · {err}")
}
impl Db {
    pub fn open(root: &Path) -> Result<Self> {
        let mut c = Connection::open(root.join("tasks.sqlite3")).map_err(db_err)?;
        c.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(db_err)?;
        c.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")
            .map_err(db_err)?;
        let version: i32 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(db_err)?;
        if version > 2 {
            return Err("任务库来自更高版本，请用新版 OFDown 打开".into());
        }
        if version == 0 {
            c.execute_batch("PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS tasks(seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, data TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS limits(id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,kib INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS settings(id INTEGER PRIMARY KEY, data TEXT NOT NULL);").map_err(db_err)?;
            let tx = c.transaction().map_err(db_err)?;
            let has_name_key: bool = tx
                .query_row(
                    "SELECT count(*) > 0 FROM pragma_table_info('tasks') WHERE name='name_key'",
                    [],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            if !has_name_key {
                tx.execute_batch(
                    "ALTER TABLE tasks ADD COLUMN name_key TEXT;
                    ALTER TABLE tasks ADD COLUMN kind TEXT;",
                )
                .map_err(db_err)?;
            }
            {
                let mut rows=tx.prepare("SELECT seq,json_extract(data,'$.name') FROM tasks WHERE json_extract(data,'$.phase')='Done'").map_err(db_err)?;
                let mut update = tx
                    .prepare("UPDATE tasks SET name_key=?1,kind=?2 WHERE seq=?3")
                    .map_err(db_err)?;
                for r in rows
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                    .map_err(db_err)?
                {
                    let (seq, name) = r.map_err(db_err)?;
                    update
                        .execute(rusqlite::params![name.to_lowercase(), category(&name), seq])
                        .map_err(db_err)?;
                }
            }
            tx.execute_batch(
                "CREATE INDEX tasks_active ON tasks(seq) WHERE name_key IS NULL;
                CREATE INDEX tasks_history ON tasks(seq,kind,name_key) WHERE name_key IS NOT NULL;
                PRAGMA user_version=1;",
            )
            .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
        }
        Ok(Self(c, root.into()))
    }
    pub fn root(&self) -> &Path {
        &self.1
    }
    pub fn settings(&self) -> Result<Settings> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .0
            .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        match raw {
            Some(raw) => serde_json::from_str::<Settings>(&raw)
                .map_err(|_| "设置格式有误")?
                .validate(),
            None => Ok(Settings::default()),
        }
    }
    pub fn proxy(&self) -> Result<String> {
        use rusqlite::OptionalExtension;
        Ok(self
            .0
            .query_row("SELECT data FROM settings WHERE id=2", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?
            .unwrap_or_default())
    }
    fn read_discovery(c: &Connection, root: &Path) -> Result<Discovery> {
        let data: Option<Vec<u8>> = c
            .query_row("SELECT data FROM settings WHERE id=3", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        let Some(data) = data else {
            return Ok(Discovery::default());
        };
        serde_json::from_slice::<Discovery>(&crypt(root, &data, false)?)
            .map_err(|_| "BT 设置格式有误")?
            .validated()
    }
    pub fn discovery(&self) -> Result<Discovery> {
        Self::read_discovery(&self.0, self.root())
    }
    fn write_discovery(c: &Connection, root: &Path, bt: &Discovery) -> Result<()> {
        let bytes = serde_json::to_vec(bt).map_err(|_| "无法保存 BT 设置")?;
        let protected = crypt(root, &bytes, true)?;
        c.execute("INSERT OR REPLACE INTO settings VALUES (3,?1)", [protected])
            .map_err(db_err)?;
        Ok(())
    }
    fn read_credentials(c: &Connection, root: &Path) -> Result<ProxyCredentials> {
        let data: Option<Vec<u8>> = c
            .query_row("SELECT data FROM settings WHERE id=5", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        let Some(data) = data else {
            return Ok(ProxyCredentials::default());
        };
        let creds = serde_json::from_slice::<ProxyCredentials>(&crypt(root, &data, false)?)
            .map_err(|_| "代理凭据格式有误")?;
        creds.validate()?;
        Ok(creds)
    }
    pub fn credentials(&self) -> Result<ProxyCredentials> {
        Self::read_credentials(&self.0, self.root())
    }
    fn write_credentials(c: &Connection, root: &Path, creds: &ProxyCredentials) -> Result<()> {
        creds.validate()?;
        let bytes = serde_json::to_vec(creds).map_err(|_| "无法保存代理凭据")?;
        let protected = crypt(root, &bytes, true)?;
        c.execute("INSERT OR REPLACE INTO settings VALUES (5,?1)", [protected])
            .map_err(db_err)?;
        Ok(())
    }
    // No network work is performed inside a SQLite transaction. A short lease
    // coordinates concurrent starts, and a newer user edit wins over a late result.
    #[cfg(feature = "bt")]
    pub fn claim_refresh(&self, now: i64) -> Result<(Discovery, bool)> {
        let tx = rusqlite::Transaction::new_unchecked(&self.0, TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let mut current = Self::read_discovery(&tx, self.root())?;
        let claimed = current.due(now);
        if claimed {
            current.claim(now);
            Self::write_discovery(&tx, self.root(), &current)?;
        }
        tx.commit().map_err(db_err)?;
        Ok((current, claimed))
    }
    #[cfg(feature = "bt")]
    pub fn finish_refresh(
        &self,
        claim: &Discovery,
        result: Result<Discovery>,
    ) -> Result<Discovery> {
        let tx = rusqlite::Transaction::new_unchecked(&self.0, TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let mut current = Self::read_discovery(&tx, self.root())?;
        current.finish(claim, result);
        Self::write_discovery(&tx, self.root(), &current)?;
        tx.commit().map_err(db_err)?;
        Ok(current)
    }
    pub fn configure(&mut self, p: Settings, proxy: &str) -> Result<()> {
        self.configure_all(p, proxy, None)
    }
    pub fn configure_all(&mut self, p: Settings, proxy: &str, bt: Option<Discovery>) -> Result<()> {
        self.configure_profile(p, proxy, bt, None)
    }
    pub fn destinations(&self) -> Result<SaveOptions> {
        use rusqlite::OptionalExtension;
        let data: Option<String> = self
            .0
            .query_row("SELECT data FROM settings WHERE id=4", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        data.map(|s| serde_json::from_str(&s).map_err(|_| "保存目录设置格式有误".into()))
            .unwrap_or_else(|| Ok(SaveOptions::default()))
    }
    pub fn configure_profile(
        &mut self,
        p: Settings,
        proxy: &str,
        bt: Option<Discovery>,
        paths: Option<&SaveOptions>,
    ) -> Result<()> {
        self.configure_all_options(p, proxy, bt, paths, None)
    }
    pub fn configure_all_options(
        &mut self,
        p: Settings,
        proxy: &str,
        bt: Option<Discovery>,
        paths: Option<&SaveOptions>,
        creds: Option<&ProxyCredentials>,
    ) -> Result<()> {
        let previous = self.settings()?;
        p.logging.validate_changes(&previous.logging)?;
        let effective_creds = match creds {
            Some(c) => c.clone(),
            None => self.credentials()?,
        };
        p.network
            .validate_with(&previous.network, &effective_creds, proxy)?;
        let data = serde_json::to_string(&p.validate()?).map_err(|_| "无法保存设置")?;
        if let Some(wanted) = paths {
            wanted.validate_changes(&self.destinations()?)?;
        }
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        if let Some(bt) = bt {
            let mut bt = bt.validated()?;
            bt.preserve_fresher(&Self::read_discovery(&tx, &self.1)?);
            Self::write_discovery(&tx, &self.1, &bt)?;
        }
        if let Some(paths) = paths {
            let data = serde_json::to_string(paths).map_err(|_| "无法保存目录设置")?;
            tx.execute("INSERT OR REPLACE INTO settings VALUES (4,?1)", [data])
                .map_err(db_err)?;
        }
        if let Some(creds) = creds {
            Self::write_credentials(&tx, &self.1, creds)?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES (1,?1),(2,?2)",
            [data.as_str(), proxy],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }
    pub fn automation_profile(&self) -> Result<crate::automation::AutomationProfile> {
        use rusqlite::OptionalExtension;
        let data: Option<Vec<u8>> = self
            .0
            .query_row("SELECT data FROM settings WHERE id=6", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        let Some(blob) = data else {
            return Ok(crate::automation::AutomationProfile::default());
        };
        let plain = crypt(&self.1, &blob, false)?;
        let raw = String::from_utf8(plain).map_err(|_| "自动化配置解码失败")?;
        serde_json::from_str(&raw).map_err(|_| "自动化配置格式有误".into())
    }
    pub fn save_automation_profile(
        &self,
        profile: &crate::automation::AutomationProfile,
    ) -> Result<()> {
        let json = serde_json::to_vec(profile).map_err(|_| "无法序列化自动化配置")?;
        let blob = crypt(&self.1, &json, true)?;
        self.0
            .execute("INSERT OR REPLACE INTO settings VALUES (6,?1)", [blob])
            .map_err(db_err)?;
        Ok(())
    }
    pub fn automation_state(&self) -> Result<crate::automation::AutomationState> {
        use rusqlite::OptionalExtension;
        let data: Option<Vec<u8>> = self
            .0
            .query_row("SELECT data FROM settings WHERE id=7", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        let Some(blob) = data else {
            return Ok(crate::automation::AutomationState::default());
        };
        let plain = crypt(&self.1, &blob, false)?;
        let raw = String::from_utf8(plain).map_err(|_| "自动化状态解码失败")?;
        serde_json::from_str(&raw).map_err(|_| "自动化状态格式有误".into())
    }
    pub fn save_automation_state(&self, state: &crate::automation::AutomationState) -> Result<()> {
        let json = serde_json::to_vec(state).map_err(|_| "无法序列化自动化状态")?;
        let blob = crypt(&self.1, &json, true)?;
        self.0
            .execute("INSERT OR REPLACE INTO settings VALUES (7,?1)", [blob])
            .map_err(db_err)?;
        Ok(())
    }
    pub fn web_profile(&self) -> Result<crate::web::WebProfile> {
        use rusqlite::OptionalExtension;
        let data: Option<Vec<u8>> = self
            .0
            .query_row("SELECT data FROM settings WHERE id=8", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        let Some(blob) = data else {
            return Ok(crate::web::WebProfile::default());
        };
        let plain = crypt(&self.1, &blob, false)?;
        let raw = String::from_utf8(plain).map_err(|_| "Web 管理配置解码失败")?;
        serde_json::from_str(&raw).map_err(|_| "Web 管理配置格式有误".into())
    }
    pub fn save_web_profile(&self, profile: &crate::web::WebProfile) -> Result<()> {
        let json = serde_json::to_vec(profile).map_err(|_| "无法序列化 Web 管理配置")?;
        let blob = crypt(&self.1, &json, true)?;
        self.0
            .execute("INSERT OR REPLACE INTO settings VALUES (8,?1)", [blob])
            .map_err(db_err)?;
        Ok(())
    }
    pub fn set_limit(&self, id: &str, kib: u32) -> Result<()> {
        self.0
            .execute(
                "INSERT OR REPLACE INTO limits(id,kib) VALUES(?1,?2)",
                rusqlite::params![id, kib],
            )
            .map_err(db_err)?;
        Ok(())
    }
    pub fn insert_batch(&mut self, jobs: &mut [Job]) -> Result<()> {
        let tx = self.0.transaction().map_err(db_err)?;
        // An older binary would interpret the packed BT staging file as a
        // whole torrent. Mark the database when that feature is first used.
        if jobs.iter().any(|job| job.bt_files.is_some()) {
            tx.pragma_update(None, "user_version", 2).map_err(db_err)?;
        }
        for j in jobs {
            let data = serde_json::to_string(j).map_err(|_| "任务信息无法序列化")?;
            tx.execute("INSERT INTO tasks(id,data) VALUES(?1,?2)", [&j.id, &data])
                .map_err(db_err)?;
            j.order = tx.last_insert_rowid();
        }
        tx.commit().map_err(db_err)
    }
    pub fn insert_automation_batch(
        &mut self,
        jobs: &mut [Job],
        state: &crate::automation::AutomationState,
    ) -> Result<()> {
        let state_json = serde_json::to_vec(state).map_err(|_| "无法序列化自动化状态")?;
        let state_blob = crypt(&self.1, &state_json, true)?;
        let tx = self.0.transaction().map_err(db_err)?;
        if jobs.iter().any(|job| job.bt_files.is_some()) {
            tx.pragma_update(None, "user_version", 2).map_err(db_err)?;
        }
        for j in jobs {
            let data = serde_json::to_string(j).map_err(|_| "任务信息无法序列化")?;
            tx.execute("INSERT INTO tasks(id,data) VALUES(?1,?2)", [&j.id, &data])
                .map_err(db_err)?;
            j.order = tx.last_insert_rowid();
        }
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES (7,?1)",
            [state_blob],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }
    pub fn save(&self, j: &Job) -> Result<()> {
        let data = serde_json::to_string(j).map_err(|_| "任务信息无法序列化")?;
        let done = j.phase == Phase::Done;
        self.0.execute("INSERT INTO tasks(id,data,name_key,kind) VALUES (?1,?2,?3,?4)
              ON CONFLICT(id) DO UPDATE SET data=excluded.data,name_key=excluded.name_key,kind=excluded.kind",
              rusqlite::params![j.id,data,done.then(||j.name.to_lowercase()),done.then(||category(&j.name))]).map_err(db_err)?;
        Ok(())
    }
    /// 后台工作线程持久化传输进度专用：在 IMMEDIATE 事务内保留数据库最新的用户控制字段（如 allow_upload），
    /// 避免旧任务快照覆盖管理线程刚提交的撤权决定。
    pub fn save_progress(&self, j: &Job) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(&self.0, TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let existing: Option<String> = tx
            .query_row("SELECT data FROM tasks WHERE id=?1", [&j.id], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        let mut value = serde_json::to_value(j).map_err(|_| "任务信息无法序列化")?;
        if let Some(prev_raw) = existing
            && let Ok(prev) = serde_json::from_str::<serde_json::Value>(&prev_raw)
            && let Some(obj) = value.as_object_mut()
        {
            let allowed = prev
                .get("allow_upload")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if allowed {
                obj.insert("allow_upload".into(), serde_json::Value::Bool(true));
            } else {
                obj.remove("allow_upload");
            }
        }
        let data = serde_json::to_string(&value).map_err(|_| "任务信息无法序列化")?;
        let done = j.phase == Phase::Done;
        tx.execute(
            "INSERT INTO tasks(id,data,name_key,kind) VALUES (?1,?2,?3,?4)
              ON CONFLICT(id) DO UPDATE SET data=excluded.data,name_key=excluded.name_key,kind=excluded.kind",
            rusqlite::params![
                j.id,
                data,
                done.then(|| j.name.to_lowercase()),
                done.then(|| category(&j.name))
            ],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }
    pub fn get(&self, id: &str) -> Option<Job> {
        let data: String = self
            .0
            .query_row("SELECT data FROM tasks WHERE id=?1", [id], |r| r.get(0))
            .ok()?;
        let mut job = serde_json::from_str::<Job>(&data).ok()?;
        job.key_dir = self.1.clone();
        job.migrate_legacy_referrer();
        Some(job)
    }
    pub fn remove(&self, id: &str) -> Result<()> {
        self.0
            .execute("DELETE FROM tasks WHERE id=?1", [id])
            .map_err(db_err)?;
        clean_seed_cache(&self.1, id);
        Ok(())
    }
    pub fn load(&self) -> Result<Vec<Job>> {
        let mut stmt = self.0.prepare("SELECT seq,data,coalesce(kib,0) FROM tasks LEFT JOIN limits USING(id) WHERE name_key IS NULL ORDER BY seq DESC").map_err(db_err)?;
        let mut jobs = Vec::new();
        let mut recovered = Vec::new();
        for row in stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u32>(2)?,
                ))
            })
            .map_err(db_err)?
        {
            let (seq, data, kib) = row.map_err(db_err)?;
            let mut job = decode(&data, seq, kib)?;
            job.key_dir = self.1.clone();
            let migrated_ref = job.migrate_legacy_referrer();
            if job.phase == Phase::Scheduled
                && job
                    .start_at
                    .is_some_and(|t| t > chrono::Utc::now().timestamp())
            {
                if migrated_ref {
                    recovered.push(job.clone());
                }
                jobs.push(job);
                continue;
            }
            if job.phase == Phase::Seeding || (job.phase.group() == 1 && job.is_seeding_task()) {
                job.phase = Phase::Done;
                job.rate = 0.;
                job.upload_rate = 0.;
                job.queue_position = 0;
                job.bt = None;
                job.message = "上次做种未正常退出，已恢复完成状态".into();
                recovered.push(job);
                continue;
            }
            if job.phase.group() == 1 {
                if job.phase == Phase::Publishing && publication::recover(&mut job) {
                    recovered.push(job);
                    continue;
                }
                if job.phase == Phase::Publishing && !job.part().exists() {
                    job.phase = Phase::Problem;
                    job.message = "无法确认上次保存结果，请检查目标文件，原件未改动".into();
                } else {
                    job.message = if job.phase == Phase::Scheduled {
                        "错过定时，点击继续可立即下载"
                    } else {
                        "上次下载中断，继续时将核对本地文件"
                    }
                    .into();
                    job.phase = Phase::Paused;
                    job.start_at = None;
                }
                recovered.push(job.clone());
            } else if migrated_ref {
                recovered.push(job.clone());
            }
            if job.phase != Phase::Done {
                jobs.push(job);
            }
        }
        drop(stmt);
        for j in recovered {
            self.save(&j)?;
        }
        Ok(jobs)
    }

    pub fn history(&self, mut filter: HistoryFilter) -> Result<(History, Vec<Job>)> {
        filter.query = filter.query.trim().to_lowercase();
        let args = rusqlite::params![filter.query, filter.kind];
        let condition =
            "name_key IS NOT NULL AND (?1='' OR instr(name_key,?1)>0) AND (?2='' OR kind=?2)";
        let total: usize = self
            .0
            .query_row(
                &format!("SELECT count(*) FROM tasks INDEXED BY tasks_history WHERE {condition}"),
                args,
                |row| Ok(row.get::<_, i64>(0)?.max(0) as usize),
            )
            .map_err(db_err)?;
        let mut history = History { filter, total };
        history.filter.page = history.filter.page.min(history.pages() - 1);
        let order = if history.filter.oldest { "ASC" } else { "DESC" };
        let sql=format!("SELECT seq,data FROM tasks WHERE seq IN (
            SELECT seq FROM tasks INDEXED BY tasks_history WHERE {condition} ORDER BY seq {order} LIMIT ?3 OFFSET ?4
        ) ORDER BY seq DESC");
        let mut stmt = self.0.prepare(&sql).map_err(db_err)?;
        let mut jobs = Vec::new();
        let args = rusqlite::params![
            history.filter.query,
            history.filter.kind,
            PAGE_SIZE as i64,
            history.filter.page.saturating_mul(PAGE_SIZE) as i64
        ];
        for r in stmt
            .query_map(args, |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(db_err)?
        {
            let (seq, data) = r.map_err(db_err)?;
            let mut job = decode(&data, seq, 0)?;
            job.key_dir = self.1.clone();
            if job.migrate_legacy_referrer() {
                let _ = self.save(&job);
            }
            if job.phase == Phase::Done {
                jobs.push(job);
            }
        }
        Ok((history, jobs))
    }
    /// 直接统计已完成历史总条数（不受进程模式或桌面当前筛选页影响）。
    pub fn history_count(&self, query: &str, kind: &str) -> Result<usize> {
        let q = query.trim().to_lowercase();
        self.0
            .query_row(
                "SELECT count(*) FROM tasks INDEXED BY tasks_history WHERE name_key IS NOT NULL AND (?1='' OR instr(name_key,?1)>0) AND (?2='' OR kind=?2)",
                rusqlite::params![q, kind],
                |row| Ok(row.get::<_, i64>(0)?.max(0) as usize),
            )
            .map_err(db_err)
    }
    pub fn list(&self, offset: usize, count: usize) -> Result<Vec<Job>> {
        let mut stmt = self
            .0
            .prepare("SELECT seq,data FROM tasks ORDER BY seq DESC LIMIT ?1 OFFSET ?2")
            .map_err(db_err)?;
        let mut jobs = vec![];
        for row in stmt
            .query_map([count.min(PAGE_SIZE) as i64, offset as i64], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(db_err)?
        {
            let (seq, data) = row.map_err(db_err)?;
            jobs.push(decode(&data, seq, 0)?);
        }
        Ok(jobs)
    }
    pub fn remove_history(&mut self, ids: &[String]) -> Result<()> {
        let tx = self.0.transaction().map_err(db_err)?;
        for id in ids {
            tx.execute(
                "DELETE FROM tasks WHERE id=?1 AND name_key IS NOT NULL",
                [id],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        for id in ids {
            clean_seed_cache(&self.1, id);
        }
        Ok(())
    }
}

fn clean_seed_cache(root: &Path, id: &str) {
    if !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        let _ = fs::remove_file(root.join("seeds").join(format!("{id}.seed")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn job(folder: &Path) -> Job {
        Job::prepare(
            "https://example.org/f.bin",
            "f.bin",
            folder,
            "",
            false,
            &folder.join("state"),
            |_| false,
        )
        .unwrap()
    }

    #[test]
    fn upgrade_legacy_history_without_losing_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let conn = Connection::open(root.join("tasks.sqlite3")).unwrap();
        conn.execute_batch("CREATE TABLE tasks(seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,data TEXT NOT NULL)").unwrap();
        let mut completed = job(root);
        completed.complete();
        let mut raw = serde_json::to_value(&completed).unwrap();
        for key in [
            "protocol",
            "attempts",
            "directory",
            "units_done",
            "units_total",
            "completed_at",
            "start_at",
            "automatic_name",
        ] {
            raw.as_object_mut().unwrap().remove(key);
        }
        conn.execute(
            "INSERT INTO tasks(id,data) VALUES (?1,?2)",
            [completed.id.clone(), raw.to_string()],
        )
        .unwrap();
        let mut running = job(root);
        running.phase = Phase::Running;
        conn.execute(
            "INSERT INTO tasks(id,data) VALUES (?1,?2)",
            [running.id.clone(), serde_json::to_string(&running).unwrap()],
        )
        .unwrap();
        drop(conn);
        for _ in 0..2 {
            let db = Db::open(root).unwrap();
            let unfinished = db.load().unwrap();
            assert_eq!(unfinished.len(), 1);
            assert_eq!(unfinished[0].phase, Phase::Paused);
            let (page, rows) = db.history(HistoryFilter::default()).unwrap();
            assert_eq!(page.total, 1);
            assert_eq!(rows[0].id, completed.id);
            assert_eq!(rows[0].protocol, Protocol::Http);
        }
    }
    #[test]
    fn interrupted_publish_rechecks_identity_and_content() {
        for tamper in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let db = Db::open(root).unwrap();
            let mut j = job(root);
            fs::write(j.target(), b"test").unwrap();
            j.file_id = Some(file_id(&fs::File::open(j.target()).unwrap()).unwrap());
            j.bytes = 4;
            j.total = Some(4);
            j.digest = hex(Sha256::new_with_prefix(b"test"));
            j.phase = Phase::Publishing;
            j.eof = true;
            db.save(&j).unwrap();
            if tamper {
                fs::write(j.target(), b"fake").unwrap();
            }
            let rows = db.load().unwrap();
            if tamper {
                assert_eq!(rows[0].phase, Phase::Problem);
                assert_eq!(fs::read(j.target()).unwrap(), b"fake");
            } else {
                assert!(rows.is_empty());
                assert_eq!(db.get(&j.id).unwrap().phase, Phase::Done);
            }
        }
    }

    #[test]
    fn directory_publish_recovery_checks_names_identities_content_and_staging_file() {
        for case in [
            "before-cleanup",
            "after-cleanup",
            "altered-part",
            "altered-file",
            "replaced",
            "added",
            "renamed",
            "missing",
            "unrelated",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let db = Db::open(root).unwrap();
            let mut j = job(root);
            j.directory = true;
            j.protocol = Protocol::Torrent;
            j.phase = Phase::Publishing;
            j.eof = true;
            let stage = root.join("staging");
            fs::create_dir_all(stage.join("图书")).unwrap();
            let mut receipt = publication::TreeReceipt::default();
            for (name, bytes) in [("图书/b", b"bb"), ("a", b"aa")] {
                let path = stage.join(name);
                fs::write(&path, bytes).unwrap();
                let id = file_id(&fs::File::open(&path).unwrap()).unwrap();
                receipt.add(Path::new(name), &id, 2, Sha256::new_with_prefix(bytes));
            }
            j.tree_digest = receipt.finish();
            // Padding belongs to the torrent hash but not to the published tree.
            fs::write(j.part(), b"aa\0bb").unwrap();
            j.file_id = Some(file_id(&fs::File::open(j.part()).unwrap()).unwrap());
            j.bytes = 5;
            j.total = Some(j.bytes);
            j.digest = hex(Sha256::new_with_prefix(b"aa\0bb"));
            db.save(&j).unwrap();
            platform::rename_exclusive(&stage, &j.target()).unwrap();
            let a = j.target().join("a");
            match case {
                "before-cleanup" => (),
                "after-cleanup" => fs::remove_file(j.part()).unwrap(),
                "altered-part" => fs::write(j.part(), b"other").unwrap(),
                "altered-file" => fs::write(&a, b"xx").unwrap(),
                "added" => fs::write(j.target().join("extra"), b"").unwrap(),
                "renamed" => fs::rename(&a, j.target().join("other")).unwrap(),
                "replaced" => {
                    fs::rename(&a, root.join("original")).unwrap();
                    fs::write(&a, b"aa").unwrap();
                }
                "missing" => fs::remove_file(&a).unwrap(),
                "unrelated" => {
                    fs::write(&a, b"zz").unwrap();
                    fs::remove_file(j.part()).unwrap();
                }
                _ => unreachable!(),
            }
            let jobs = db.load().unwrap();
            let stored = db.get(&j.id).unwrap();
            match case {
                "before-cleanup" | "after-cleanup" | "altered-part" => {
                    assert!(jobs.is_empty(), "{case}");
                    assert_eq!(stored.phase, Phase::Done, "{case}");
                    assert!(stored.tree_digest.is_empty());
                    assert!(stored.source.is_empty());
                    if case == "altered-part" {
                        assert_eq!(fs::read(j.part()).unwrap(), b"other");
                        assert!(!stored.message.is_empty());
                    } else {
                        assert!(!j.part().exists());
                    }
                }
                "unrelated" => assert_eq!(stored.phase, Phase::Problem),
                _ => {
                    assert_eq!(stored.phase, Phase::Paused, "{case}");
                    assert_eq!(fs::read(j.part()).unwrap(), b"aa\0bb");
                }
            }
            assert!(j.target().is_dir());
        }
    }

    #[test]
    fn missed_schedule_never_starts_implicitly() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let db = Db::open(root).unwrap();
        let mut j = job(root);
        j.schedule(Some(chrono::Utc::now().timestamp() - 60));
        db.save(&j).unwrap();
        let paused = db.load().unwrap().remove(0);
        assert_eq!(paused.phase, Phase::Paused);
        assert!(paused.start_at.is_none() && paused.message.contains("错过"));
    }

    #[test]
    #[ignore = "Large deterministic history performance fixture"]
    fn hundred_thousand_tasks() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut db = Db::open(root).unwrap();
        let mut done = job(root);
        done.complete();
        let tx = db.0.transaction().unwrap();
        {
            let mut insert = tx
                .prepare("INSERT INTO tasks(id,data,name_key,kind) VALUES(?1,?2,?3,?4)")
                .unwrap();
            for seq in 1..=100_000 {
                done.id = format!("{seq:032x}");
                done.name = format!(
                    "Report-{seq:06}.{}",
                    if seq % 2 == 0 { "PDF" } else { "zip" }
                );
                insert
                    .execute(rusqlite::params![
                        done.id,
                        serde_json::to_string(&done).unwrap(),
                        done.name.to_lowercase(),
                        category(&done.name)
                    ])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
        let mut pending = job(root);
        pending.phase = Phase::Paused;
        db.save(&pending).unwrap();
        drop(db);
        let now = Instant::now();
        let mut db = Db::open(root).unwrap();
        assert_eq!(db.load().unwrap().len(), 1);
        let (page, rows) = db.history(Default::default()).unwrap();
        eprintln!(
            "100k history cold DB open + active + first page: {:?}",
            now.elapsed()
        );
        assert_eq!(
            (page.total, page.pages(), rows.len()),
            (100000, 1000, PAGE_SIZE)
        );
        assert_eq!(rows[0].name, "Report-100000.PDF");
        let filter = HistoryFilter {
            kind: "文档".into(),
            oldest: true,
            page: usize::MAX,
            query: "REPORT-0".into(),
        };
        let (last, rows) = db.history(filter).unwrap();
        assert_eq!(
            (last.total, last.filter.page, rows.len()),
            (49_999, 499, 99)
        );
        assert_eq!(rows[0].name, "Report-099998.PDF");
        assert_eq!(db.list(100_000, 1).unwrap()[0].name, "Report-000001.zip");
        let mut samples = vec![];
        for n in 0..40 {
            let now = Instant::now();
            let (page, rows) = db
                .history(HistoryFilter {
                    query: format!("report-{n:02}"),
                    ..Default::default()
                })
                .unwrap();
            assert!(rows.len() <= PAGE_SIZE && page.total <= 10_000);
            samples.push(now.elapsed());
        }
        samples.sort_unstable();
        eprintln!(
            "100k history, 40 substring queries: p50 {:?}, p95 {:?}, max {:?}",
            samples[19], samples[37], samples[39]
        );
        db.remove_history(&[pending.id.clone(), rows[0].id.clone()])
            .unwrap();
        assert!(db.get(&pending.id).is_some());
        assert_eq!(db.history(Default::default()).unwrap().0.total, 99999);
    }

    #[test]
    fn save_progress_preserves_revoked_upload_and_migrates_legacy_referrer() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("db");
        fs::create_dir(&data).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let db = Db::open(&data).unwrap();
        let mut worker_copy = Job::prepare(
            "magnet:?xt=urn:btih:0011223344556677889900112233445566778899",
            "seed.bin",
            dir.path(),
            "",
            false,
            &data,
            |_| false,
        )
        .unwrap();
        worker_copy.allow_upload = true;
        db.save(&worker_copy).unwrap();

        // 管理线程撤销授权
        let mut revoked = worker_copy.clone();
        revoked.allow_upload = false;
        db.save(&revoked).unwrap();

        // 后台工作线程随后用旧快照保存进度，不得把 allow_upload 写回 true
        worker_copy.bytes = 4096;
        db.save_progress(&worker_copy).unwrap();
        let loaded = db.get(&worker_copy.id).unwrap();
        assert!(!loaded.allow_upload);
        assert_eq!(loaded.bytes, 4096);

        // 旧版明文 referrer 迁移测试
        let mut legacy = Job::prepare(
            sample::URL,
            "legacy.bin",
            dir.path(),
            "",
            false,
            &data,
            |_| false,
        )
        .unwrap();
        let mut val = serde_json::to_value(&legacy).unwrap();
        val["referrer"] =
            serde_json::Value::String("https://legacy.example/private?token=OLD_TOK".into());
        let raw_legacy = serde_json::to_string(&val).unwrap();
        db.0.execute(
            "INSERT INTO tasks(id,data) VALUES(?1,?2)",
            rusqlite::params![legacy.id, raw_legacy],
        )
        .unwrap();
        let active_loaded = db.load().unwrap();
        let migrated = active_loaded.iter().find(|j| j.id == legacy.id).unwrap();
        assert!(migrated.referrer_url().as_deref().is_some());
        let raw_migrated: String =
            db.0.query_row("SELECT data FROM tasks WHERE id=?1", [&legacy.id], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(!raw_migrated.contains("OLD_TOK"));
        assert!(!raw_migrated.contains(r#""referrer":"#));
        legacy.complete();
        assert!(legacy.referrer_url().is_none());
    }
}
