//! 默认关闭、严格脱敏的本地诊断日志模块。
//! 不记录带凭据或签名的完整来源地址、对等节点地址及用户私密路径。
use super::{Result, intake, io};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

/// 过期日志备份清理的时间单位。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogRetainUnit {
    #[default]
    Days,
    Months,
}

/// 诊断日志持久化与轮转清理设置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogOptions {
    pub enabled: bool,
    pub folder: Option<PathBuf>,
    pub rotate_on_size: bool,
    pub max_kib: u32,
    pub prune_old: bool,
    pub retain_value: u16,
    pub retain_unit: LogRetainUnit,
}

impl Default for LogOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            folder: None,
            rotate_on_size: true,
            max_kib: 1024,
            prune_old: true,
            retain_value: 30,
            retain_unit: LogRetainUnit::Days,
        }
    }
}

impl LogOptions {
    /// 验证默认参数合法性。
    pub fn validate(&self) -> Result<()> {
        self.validate_changes(&Self::default())
    }

    /// 校验日志设置，自定义保存路径在变更或启用时必须是已存在的常规目录。
    pub fn validate_changes(&self, previous: &Self) -> Result<()> {
        if !(16..=65_536).contains(&self.max_kib) {
            return Err("日志备份大小阈值应在 16 至 65536 KiB 之间".into());
        }
        if !(1..=365).contains(&self.retain_value) {
            return Err("日志备份保留时长应在 1 至 365 之间".into());
        }
        if let Some(path) = &self.folder
            && (Some(path) != previous.folder.as_ref() || self.enabled)
            && (!path.is_absolute()
                || !path.is_dir()
                || !intake::plain_folder(path).unwrap_or(false))
        {
            return Err("日志保存路径必须是已存在的普通绝对目录".into());
        }
        Ok(())
    }

    fn retain_duration(&self) -> Duration {
        let days = match self.retain_unit {
            LogRetainUnit::Days => u64::from(self.retain_value),
            LogRetainUnit::Months => u64::from(self.retain_value) * 30,
        };
        Duration::from_secs(days * 86_400)
    }
}

/// 剥离来源地址中的查询参数、路径、用户名密码与节点提示，仅保留协议与主机或散列前缀。
pub fn sanitize_source(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "<empty>".into();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        if let Ok(url) = Url::parse(trimmed) {
            for (k, v) in url.query_pairs() {
                if k.eq_ignore_ascii_case("xt")
                    && let Some(hash) = v
                        .strip_prefix("urn:btih:")
                        .or_else(|| v.strip_prefix("URN:BTIH:"))
                {
                    let prefix: String = hash.chars().take(8).collect();
                    return format!("magnet:btih:{prefix}...");
                }
            }
        }
        return "magnet:<redacted>".into();
    }
    let (prefix, candidate) = if let Some(rest) = lower.strip_prefix("hls+") {
        ("hls+", &trimmed[4..4 + rest.len()])
    } else {
        ("", trimmed)
    };
    if let Ok(url) = Url::parse(candidate) {
        if url.scheme() == "file" {
            return "<torrent>".into();
        }
        if let Some(host) = url.host_str() {
            let mut out = format!("{prefix}{}://{host}", url.scheme());
            if let Some(port) = url.port() {
                out.push_str(&format!(":{port}"));
            }
            return out;
        }
    }
    "<source>".into()
}

/// 对任意错误文本或策略说明脱敏，避免内嵌凭据、完整 URL 或本机用户路径落入日志。
pub fn sanitize_message(raw: &str) -> String {
    let mut parts = Vec::new();
    for token in raw.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ftp://")
            || lower.starts_with("hls+http://")
            || lower.starts_with("hls+https://")
            || lower.starts_with("socks5://")
            || lower.starts_with("socks5h://")
            || lower.starts_with("magnet:")
        {
            parts.push(sanitize_source(token));
        } else if token.contains('@') && token.contains("://") {
            parts.push("<url>".into());
        } else if (token.len() >= 3
            && token.as_bytes()[0].is_ascii_alphabetic()
            && token.as_bytes()[1] == b':'
            && matches!(token.as_bytes()[2], b'\\' | b'/'))
            || token.starts_with('/') && token.matches('/').count() >= 2
        {
            parts.push("<path>".into());
        } else {
            parts.push(token.to_owned());
        }
    }
    let joined = parts.join(" ");
    let mut clipped = joined.chars().take(480).collect::<String>();
    if clipped.len() < joined.len() {
        clipped.push_str("...");
    }
    clipped
}

struct LoggerState {
    root: PathBuf,
    options: LogOptions,
    last_prune: Option<Instant>,
}

/// 线程安全、与特定数据目录绑定的脱敏日志写入器。
pub struct Logger(Mutex<LoggerState>);

impl Logger {
    /// 创建绑定到指定数据目录的日志器。
    pub fn new(root: PathBuf, options: LogOptions) -> Self {
        Self(Mutex::new(LoggerState {
            root,
            options,
            last_prune: None,
        }))
    }

    /// 热更新日志配置，并重置过期扫描节流计时。
    pub fn reconfigure(&self, options: LogOptions) {
        let mut guard = self.0.lock().unwrap();
        guard.options = options;
        guard.last_prune = None;
    }

    /// 写入一条脱敏诊断日志；开启后如写入异常仅静默降级，不中断传输流程。
    pub fn record(&self, category: &str, task_id: Option<&str>, message: &str) {
        let mut guard = self.0.lock().unwrap();
        if !guard.options.enabled {
            return;
        }
        let _ = write_entry(&mut guard, category, task_id, message);
    }

    /// 手动触发目录初始化、轮转与清理检查，便于配置保存后即时验证权限。
    pub fn verify_directory(&self) -> Result<()> {
        let mut guard = self.0.lock().unwrap();
        if !guard.options.enabled {
            return Ok(());
        }
        let dir = ensure_log_dir(&guard.root, &guard.options)?;
        if guard.options.prune_old {
            prune_backups(&dir, guard.options.retain_duration(), SystemTime::now());
            guard.last_prune = Some(Instant::now());
        }
        Ok(())
    }
}

fn ensure_log_dir(root: &Path, options: &LogOptions) -> Result<PathBuf> {
    if let Some(custom) = &options.folder {
        if !custom.is_absolute() || !intake::plain_folder(custom).unwrap_or(false) {
            return Err("日志保存路径不可用或包含符号链接".into());
        }
        return Ok(custom.clone());
    }
    let dir = root.join("logs");
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(io)?;
        }
    }
    if !intake::plain_folder(&dir).unwrap_or(false) {
        return Err("默认日志目录不是普通目录".into());
    }
    Ok(dir)
}

fn open_append(path: &Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn rotate_if_needed(dir: &Path, active: &Path, max_kib: u32) -> std::io::Result<bool> {
    let Ok(meta) = fs::symlink_metadata(active) else {
        return Ok(false);
    };
    if !meta.is_file() || meta.len() < u64::from(max_kib) * 1024 {
        return Ok(false);
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    for suffix in 0..100u32 {
        let name = if suffix == 0 {
            format!("ofdown-{stamp}.log")
        } else {
            format!("ofdown-{stamp}-{suffix}.log")
        };
        let target = dir.join(name);
        if !target.exists() {
            fs::rename(active, target)?;
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_backup_log(name: &str) -> bool {
    name.starts_with("ofdown-") && name.ends_with(".log") && name != "ofdown.log"
}

fn prune_backups(dir: &Path, retain: Duration, now: SystemTime) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_backup_log(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if let Ok(age) = now.duration_since(modified)
            && age >= retain
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn write_entry(
    state: &mut LoggerState,
    category: &str,
    task_id: Option<&str>,
    message: &str,
) -> Result<()> {
    let dir = ensure_log_dir(&state.root, &state.options)?;
    let active = dir.join("ofdown.log");
    let rotated = if state.options.rotate_on_size {
        rotate_if_needed(&dir, &active, state.options.max_kib).unwrap_or(false)
    } else {
        false
    };
    if state.options.prune_old
        && (rotated
            || state
                .last_prune
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(600)))
    {
        prune_backups(&dir, state.options.retain_duration(), SystemTime::now());
        state.last_prune = Some(Instant::now());
    }
    let mut file = open_append(&active).map_err(io)?;
    let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%:z");
    let safe_msg = sanitize_message(message);
    if let Some(id) = task_id {
        let short: String = id.chars().take(8).collect();
        writeln!(file, "{ts} [{category}] task={short} {safe_msg}").map_err(io)?;
    } else {
        writeln!(file, "{ts} [{category}] {safe_msg}").map_err(io)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_tokens_credentials_and_local_paths() {
        assert_eq!(
            sanitize_source("https://user:secret@cdn.example.org:8443/path/a.zip?token=xyz#h"),
            "https://cdn.example.org:8443"
        );
        assert_eq!(
            sanitize_source(
                "magnet:?xt=urn:btih:00112233445566778899aabbccddeeff00112233&tr=https://secret.example/passkey&x.pe=1.2.3.4:51413"
            ),
            "magnet:btih:00112233..."
        );
        let msg = sanitize_message(
            "failed https://a:b@host.example/dl?k=1 at C:\\Users\\alice\\Downloads\\x.bin",
        );
        assert!(!msg.contains("secret") && !msg.contains("k=1") && !msg.contains("alice"));
        assert!(msg.contains("https://host.example"));
        assert!(msg.contains("<path>"));
    }

    #[test]
    fn rotates_by_size_and_prunes_only_old_backups() {
        let tmp = tempfile::tempdir().unwrap();
        let logs = tmp.path().join("logs");
        fs::create_dir(&logs).unwrap();
        let keep = logs.join("user-notes.log");
        fs::write(&keep, b"do not delete").unwrap();
        let old_backup = logs.join("ofdown-20200101-000000.log");
        fs::write(&old_backup, b"old").unwrap();

        let opts = LogOptions {
            enabled: true,
            folder: Some(logs.clone()),
            rotate_on_size: true,
            max_kib: 16,
            prune_old: true,
            retain_value: 30,
            retain_unit: LogRetainUnit::Days,
        };
        // 将 old_backup 修改时间设为 45 天前（通过 filetime 或使用独立 prune 函数精确验证）
        let future_now = SystemTime::now() + Duration::from_secs(45 * 86_400);
        prune_backups(&logs, opts.retain_duration(), future_now);
        assert!(!old_backup.exists());
        assert!(keep.exists());

        let logger = Logger::new(tmp.path().to_path_buf(), opts);
        let filler = "a".repeat(250);
        for _ in 0..80 {
            logger.record("TEST", Some("12345678abcd"), &filler);
        }
        let backups: Vec<_> = fs::read_dir(&logs)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_str().is_some_and(is_backup_log))
            .collect();
        assert!(!backups.is_empty());
        assert!(logs.join("ofdown.log").is_file());
        assert!(keep.exists());
    }
}
