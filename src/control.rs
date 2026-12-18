//! Same-user local control. Status is intentionally a small public projection:
//! the private address, validators and database fields never enter replies.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    List {
        offset: usize,
        count: usize,
    },
    Status(String),
    Pause(String),
    Resume(String),
    Prioritize(String),
    Add {
        input: String,
        folder: PathBuf,
        name: String,
        sha256: String,
        single: bool,
        #[serde(default)]
        at: Option<i64>,
    },
    AddBt {
        input: String,
        folder: PathBuf,
        name: String,
        sha256: String,
        selection: BtSelection,
        public: bool,
        paused: bool,
        at: Option<i64>,
    },
    AddHttp {
        input: String,
        folder: PathBuf,
        name: String,
        sha256: String,
        range_limit: u8,
        at: Option<i64>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub id: String,
    pub name: String,
    pub phase: Phase,
    pub protocol: Protocol,
    pub start_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub directory: bool,
    pub units_done: u32,
    pub units_total: u32,
    pub bytes: u64,
    pub total: Option<u64>,
    pub queue_position: usize,
    pub bytes_per_second: u64,
    #[serde(default, skip_serializing_if = "is_default")]
    pub range_limit: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_in_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub yielded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bt: Option<BtStats>,
    pub sha256: Option<String>,
    pub message: String,
}
impl From<&Job> for Status {
    fn from(job: &Job) -> Self {
        Self {
            id: job.id.clone(),
            name: job.name.clone(),
            phase: job.phase,
            protocol: job.protocol,
            start_at: job.start_at,
            completed_at: job.completed_at,
            directory: job.directory,
            units_done: job.units_done,
            units_total: job.units_total,
            bytes: job.bytes,
            total: job.total,
            queue_position: job.queue_position,
            bytes_per_second: job.rate as u64,
            range_limit: job.range_limit,
            retry_in_seconds: (job.phase == Phase::RetryWait).then_some(job.remaining),
            yielded: job.phase == Phase::RetryWait && job.yielded,
            bt: job.bt,
            sha256: (job.phase == Phase::Done && !job.digest.is_empty())
                .then(|| job.digest.clone()),
            message: if job.message.is_empty() {
                job.archive_notice.clone()
            } else {
                job.message.clone()
            },
        }
    }
}

pub type Answer = Result<Vec<Status>>;
