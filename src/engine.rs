use super::*;
use crate::limits::Limits;
#[cfg(feature = "bt")]
pub(crate) mod bt;
mod ftp;
mod hls;
#[cfg(test)]
mod recovery_tests;
mod segments;
mod stream;
use crate::platform::{mark_internet, open_part, rename_checked};
use crate::store::Db;
use reqwest::{Client, StatusCode, header::*};
use std::{
    io::{Read, Seek, SeekFrom, Write},
    time::{Duration, Instant},
};
use tokio::sync::watch;
#[cfg(test)]
pub fn client(proxy: &str) -> Result<Client> {
    client_with(proxy, None, None)
}

pub fn client_with(
    proxy: &str,
    auth: Option<(&str, &str)>,
    bind_ip: Option<std::net::IpAddr>,
) -> Result<Client> {
    let builder = Client::builder();
    let builder = if let Some(ip) = bind_ip {
        builder.local_address(Some(ip))
    } else {
        builder
    };
    let builder = match proxy {
        "" => builder,
        "direct" => builder.no_proxy(),
        raw => {
            let invalid = "代理地址仅支持 http(s)://主机:端口，请勿填写账号、密码或路径";
            let url = address(raw).map_err(|_| invalid)?;
            if url.path() != "/" || url.query().is_some() || raw.contains('#') || raw.contains('@')
            {
                return Err(invalid.into());
            }
            let mut p = reqwest::Proxy::all(url).map_err(|_| invalid)?;
            if let Some((user, pass)) = auth {
                p = p.basic_auth(user, pass);
            }
            builder.proxy(p)
        }
    };
    builder
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .user_agent(concat!("OFDown/", env!("CARGO_PKG_VERSION")))
        .referer(false)
        .no_gzip()
        .no_deflate()
        .no_brotli()
        .no_zstd()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() > 5
                || a.previous()
                    .last()
                    .is_some_and(|p| p.scheme() == "https" && a.url().scheme() != "https")
                || address(a.url().as_str()).is_err()
            {
                a.stop()
            } else {
                a.follow()
            }
        }))
        .build()
        .map_err(|_| "无法初始化网络客户端".into())
}

fn existing(j: &Job) -> Result<fs::File> {
    let f = open_part(j, false)?;
    if Some(file_id(&f)?) != j.file_id {
        return Err("临时文件已被替换，已停止操作".into());
    }
    Ok(f)
}
pub fn clean(j: &Job) -> Result<()> {
    platform::clean(j)
}

fn checkpoint(db: &Db, j: &mut Job, f: &fs::File, h: &Sha256) -> Result<()> {
    if let Err(e) = f.sync_all() {
        // Never persist a progress counter ahead of the last durable prefix.
        if let Some(prior) = db.get(&j.id) {
            j.bytes = prior.bytes;
            j.digest = prior.digest;
            j.eof = prior.eof;
        } else {
            j.bytes = 0;
            j.digest = hex(Sha256::new());
            j.eof = false;
        }
        return Err(io(e));
    }
    j.digest = hex(h.clone());
    db.save(j)
}
const WRITE_BUF_CAP: usize = 256 * 1024;

/// 合并小块写入的系统调用，在显式检查点、暂停或校验前统一刷入内核句柄。
pub(super) struct BufferedWriter<'a> {
    file: &'a mut fs::File,
    buf: Vec<u8>,
}

impl<'a> BufferedWriter<'a> {
    pub(super) fn new(file: &'a mut fs::File) -> Self {
        Self {
            file,
            buf: Vec::with_capacity(WRITE_BUF_CAP),
        }
    }

    pub(super) fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        if self.buf.is_empty() && data.len() >= WRITE_BUF_CAP {
            return self.file.write_all(data);
        }
        if self.buf.len() + data.len() > WRITE_BUF_CAP {
            self.flush()?;
        }
        if data.len() >= WRITE_BUF_CAP {
            self.file.write_all(data)
        } else {
            self.buf.extend_from_slice(data);
            Ok(())
        }
    }

    pub(super) fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            self.file.write_all(&self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }

    pub(super) fn discard(&mut self) {
        self.buf.clear();
    }

    pub(super) fn file(&mut self) -> &mut fs::File {
        self.file
    }
}

fn prepare(db: &Db, j: &mut Job, stop: &watch::Receiver<bool>) -> Result<(fs::File, Sha256)> {
    let mut h = Sha256::new();
    if j.file_id.is_none() {
        let f = open_part(j, true)?;
        j.file_id = Some(file_id(&f)?);
        // 新建零字节暂存文件尚未写入载荷，仅落库 file_id 即可识别归属，避免冗余空文件 sync_all。
        j.digest = hex(h.clone());
        db.save(j)?;
        return Ok((f, h));
    }
    let mut f = existing(j)?;
    if f.metadata().map_err(io)?.len() < j.bytes {
        return Err("临时文件长度不足，已保留现场".into());
    }
    let mut buf = vec![0u8; 256 * 1024];
    let mut left = j.bytes;
    while left > 0 {
        if *stop.borrow() {
            return Ok((f, h));
        }
        let n = left.min(buf.len() as u64) as usize;
        f.read_exact(&mut buf[..n]).map_err(io)?;
        h.update(&buf[..n]);
        left -= n as u64;
    }
    if hex(h.clone()) != j.digest {
        return Err("本地文件内容已变化，不能安全续传".into());
    }
    f.set_len(j.bytes).map_err(io)?;
    f.seek(SeekFrom::Start(j.bytes)).map_err(io)?;
    Ok((f, h))
}
fn parse_range(value: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    if [start, end, total]
        .iter()
        .any(|v| !v.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let (a, b, t) = (start.parse().ok()?, end.parse().ok()?, total.parse().ok()?);
    (a <= b && b < t).then_some((a, b, t))
}
fn transport(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "连接或读取超时，请检查网络后重试"
    } else if e.is_connect() {
        "连接失败，请检查地址、证书与网络"
    } else {
        "传输中断，已保留可确认的数据"
    }
    .into()
}
fn resource_key(source: &str, r: &reqwest::Response) -> String {
    hex(Sha256::new_with_prefix(if source == sample::URL {
        sample::URL
    } else {
        r.url().as_str()
    }))
}
pub(super) fn safe_referer(target_url: &str, referrer: &str) -> Option<HeaderValue> {
    if referrer.is_empty() {
        return None;
    }
    let ref_url = address(referrer).ok()?;
    let target = Url::parse(target_url).ok()?;
    // 禁止从 HTTPS 来源页向 HTTP 下载地址泄露 Referer
    if ref_url.scheme() == "https" && target.scheme() == "http" {
        return None;
    }
    HeaderValue::from_str(ref_url.as_str()).ok()
}

async fn open(j: &mut Job, client: &Client) -> Result<reqwest::Response> {
    let url = j.url()?;
    let req_url = if url == sample::URL {
        sample::serve(j.bytes as usize, None)?
    } else {
        url
    };
    let mut req = client.get(&req_url).header(ACCEPT_ENCODING, "identity");
    if let Some(referer) = safe_referer(&req_url, &j.referrer) {
        req = req.header(REFERER, referer);
    }
    if j.bytes > 0 {
        req = req
            .header(RANGE, format!("bytes={}-", j.bytes))
            .header(IF_RANGE, j.tag.as_deref().ok_or("缺少文件版本信息")?);
    }
    req.send().await.map_err(|e| {
        let mut source = std::error::Error::source(&e);
        let mut transient = e.is_timeout();
        while let Some(cause) = source {
            use std::io::ErrorKind::*;
            if let Some(error) = cause.downcast_ref::<std::io::Error>() {
                transient |= matches!(
                    error.kind(),
                    TimedOut
                        | ConnectionRefused
                        | ConnectionAborted
                        | ConnectionReset
                        | UnexpectedEof
                        | NetworkUnreachable
                        | HostUnreachable
                );
            }
            source = cause.source();
        }
        if transient {
            j.retry_after = Some(0)
        }
        transport(e)
    })
}
fn retry_delay(headers: &HeaderMap) -> Option<u64> {
    let Some(value) = headers.get(RETRY_AFTER) else {
        return Some(0);
    };
    let text = value.to_str().ok()?;
    let seconds = text.parse::<u64>().ok().or_else(|| {
        let when = chrono::DateTime::parse_from_rfc2822(text).ok()?;
        Some((when.timestamp() - chrono::Utc::now().timestamp()).max(0) as u64)
    })?;
    (seconds <= 300).then_some(seconds)
}

fn validate(j: &mut Job, r: &reqwest::Response) -> Result<()> {
    let headers = r.headers();
    let val = |name: HeaderName| headers.get(name).and_then(|v| v.to_str().ok());
    if headers.contains_key(CONTENT_ENCODING) && val(CONTENT_ENCODING) != Some("identity") {
        return Err("不支持该响应的内容编码".into());
    }
    if headers.get_all(CONTENT_TYPE).iter().any(|v| {
        v.to_str().is_ok_and(|s| {
            s.trim()
                .to_ascii_lowercase()
                .starts_with("multipart/byteranges")
        })
    }) {
        return Err("不支持多区间混合响应，已保留原进度".into());
    }
    let tag = val(ETAG)
        .filter(|s| {
            s.len() >= 2
                && s.starts_with('"')
                && s.ends_with('"')
                && !s[1..s.len() - 1].contains('"')
        })
        .map(str::to_owned);
    if headers.get_all(ETAG).iter().count() > 1
        || headers.get_all(CONTENT_RANGE).iter().count() > 1
        || headers.get_all(CONTENT_ENCODING).iter().count() > 1
    {
        return Err("响应中存在重复的文件标识或区间信息".into());
    }
    let resource = resource_key(&j.url()?, r);
    let len = r.content_length();
    let ranged = r.status() == StatusCode::PARTIAL_CONTENT;
    let total = match r.status() {
        StatusCode::PARTIAL_CONTENT => {
            let (a, b, t) = val(CONTENT_RANGE)
                .and_then(parse_range)
                .ok_or("服务器未提供有效的下载区间")?;
            if a != j.bytes || b + 1 != t || len.is_some_and(|n| n != t - a) {
                return Err("服务器返回的区间不一致，已保留原进度".into());
            }
            Some(t)
        }
        StatusCode::OK if j.bytes == 0 => {
            if headers.contains_key(CONTENT_RANGE) {
                return Err("完整响应包含异常的范围信息".into());
            }
            if len.is_none()
                && matches!(
                    r.version(),
                    reqwest::Version::HTTP_10 | reqwest::Version::HTTP_11
                )
                && !val(TRANSFER_ENCODING).is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
                && j.expected.is_empty()
            {
                return Err("无法确认响应长度，请提供 SHA-256 后新建下载".into());
            }
            len
        }
        StatusCode::OK => {
            j.ranges = false;
            return Err("来源已变化或不支持续传，已保留原进度。请另建任务".into());
        }
        code => {
            if matches!(code.as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
                j.retry_after = retry_delay(headers);
            }
            return Err(format!("HTTP {} · 请检查链接或稍后重试", code.as_u16()));
        }
    };
    if j.bytes > 0 && (tag.is_none() || tag != j.tag || resource != j.resource || total != j.total)
    {
        j.ranges = false;
        return Err("来源文件已改变，不能安全续传".into());
    }
    j.total = total;
    j.resource = resource;
    j.tag = tag;
    j.ranges = ranged || val(ACCEPT_RANGES).is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
    Ok(())
}

// A pause or crash can occur between the last data write and protocol EOF.
// Never request bytes=N- for length N or publish on a 416 response alone.
async fn confirm_tail(j: &mut Job, client: &Client, f: &mut fs::File) -> Result<()> {
    if !j.expected.is_empty() && j.expected == j.digest {
        return Ok(());
    }
    let mut probe = j.clone();
    probe.bytes -= 1;
    let mut response = match open(&mut probe, client).await {
        Ok(response) => response,
        Err(error) => {
            j.retry_after = probe.retry_after;
            return Err(error);
        }
    };
    if let Err(error) = validate(&mut probe, &response) {
        j.retry_after = probe.retry_after;
        j.ranges = probe.ranges;
        return Err(error);
    }
    if probe.tag != j.tag || probe.resource != j.resource || probe.total != j.total {
        j.ranges = false;
        return Err("来源文件已改变，不能安全续传".into());
    }
    f.seek(SeekFrom::End(-1)).map_err(io)?;
    let mut last = [0u8];
    f.read_exact(&mut last).map_err(io)?;
    let mut confirmed = false;
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if chunk.is_empty() {
            continue;
        }
        if confirmed || chunk.as_ref() != last {
            j.ranges = false;
            return Err("文件末尾与来源不一致，请另建任务".into());
        }
        confirmed = true;
    }
    if !confirmed {
        return Err("未能确认文件末尾，已保留进度".into());
    }
    Ok(())
}

fn publish(db: &Db, j: &mut Job, file: &fs::File) -> Result<()> {
    if Some(file_id(file)?) != j.file_id || file.metadata().map_err(io)?.len() != j.bytes {
        return Err("待保存文件身份或长度有变化，已停止发布".into());
    }
    mark_internet(&j.part())?;
    let original = j.name.clone();
    for _ in 0..32 {
        j.name = candidate(&j.folder, &original, |_| false)?;
        j.phase = Phase::Publishing;
        db.save(j)?;
        match rename_checked(file, &j.part(), &j.target()) {
            Ok(()) => {
                j.complete();
                return db.save(j);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(io(err)),
        }
    }
    Err("目标文件名冲突，请重试".into())
}

pub async fn run(
    j: &mut Job,
    db: &Db,
    client: &Client,
    extra: crate::limits::RangeBudget,
    limits: Limits,
    mut stop: watch::Receiver<bool>,
    notify: impl Fn(&Job),
) -> Result<()> {
    j.message.clear();
    j.retry_after = None;
    j.rate = 0.;
    j.upload_rate = 0.;
    j.yielded = false;
    j.bt_can_yield = false;
    if j.protocol.p2p() {
        #[cfg(feature = "bt")]
        {
            if j.is_seeding_task() {
                return bt::seed(j, db, &limits, &mut stop, &notify).await;
            }
            return bt::run(j, db, &limits, &mut stop, &notify).await;
        }
        #[cfg(not(feature = "bt"))]
        return Err("当前构建未包含 BT 引擎".into());
    }
    j.phase = if j.bytes > 0 {
        Phase::Checking
    } else {
        Phase::Connecting
    };
    notify(j);
    let (mut f, mut h) = prepare(db, j, &stop)?;
    if *stop.borrow() {
        return Ok(());
    }
    if !j.eof && matches!(j.protocol, Protocol::Hls | Protocol::Ftp) {
        let mut sink = stream::Sink::new(j, db, &mut f, &mut h, &limits, &notify);
        if !sink.transfer(client, &mut stop).await? {
            return Ok(());
        }
    }
    if j.protocol == Protocol::Http
        && !j.eof
        && j.bytes > 0
        && j.total == Some(j.bytes)
        && !j.needs_restart()
    {
        tokio::select! {
            _=stop.changed()=>return Ok(()),
            result=confirm_tail(j,client,&mut f)=>result?
        }
        j.eof = true;
        j.phase = Phase::Checking;
        checkpoint(db, j, &f, &h)?;
    }
    if !j.eof {
        if j.needs_restart() {
            return Err("来源无法安全续传，请另建任务".into());
        }
        j.phase = Phase::Connecting;
        notify(j);
        let response = tokio::select! {
            _=stop.changed()=>return Ok(()),
            res=open(j,client)=>res?
        };
        validate(j, &response)?;
        if let Some(total) = j.total
            && total.saturating_sub(j.bytes) > available(&j.folder)?
        {
            return Err("保存盘可用空间不足，释放空间后可重试".into());
        }
        let mut body = segments::Reader::new(j, response, extra, limits);
        j.phase = Phase::Running;
        // 已知不超过 512 KiB 且首次下载的小文件，省去写入前的中间状态刷盘以降低小文件写放大。
        if j.bytes > 0 || j.total.is_none_or(|t| t > 512 * 1024) {
            db.save(j)?;
        }
        notify(j);
        let mut writer = BufferedWriter::new(&mut f);
        let mut last = Instant::now();
        let mut saved = last;
        let mut saved_bytes = j.bytes;
        let mut prev = j.bytes;
        loop {
            let chunk = tokio::select! {
                biased;
                _=stop.changed()=>{
                    writer.flush().map_err(io)?;
                    checkpoint(db,j,writer.file(),&h)?;
                    return Ok(())
                },
                res=body.next(j,client,&notify)=>res
            };
            let chunk = match chunk {
                Ok(Some(c)) => c,
                Ok(None) => break,
                Err(e) => {
                    writer.flush().map_err(io)?;
                    checkpoint(db, j, writer.file(), &h)?;
                    return Err(e);
                }
            };
            let next = j.bytes.checked_add(chunk.len() as u64).ok_or("文件过大")?;
            if j.total.is_some_and(|t| next > t) {
                writer.flush().map_err(io)?;
                checkpoint(db, j, writer.file(), &h)?;
                return Err("响应超过声明长度".into());
            }
            if let Err(e) = writer.write(&chunk) {
                let _ = writer.flush();
                checkpoint(db, j, writer.file(), &h)?;
                return Err(io(e));
            }
            h.update(&chunk);
            j.bytes = next;
            if saved.elapsed() >= Duration::from_secs(2)
                || j.bytes - saved_bytes >= 16 * 1024 * 1024
            {
                writer.flush().map_err(io)?;
                checkpoint(db, j, writer.file(), &h)?;
                saved = Instant::now();
                saved_bytes = j.bytes;
            }
            if last.elapsed() >= Duration::from_millis(250) {
                // 上报实时进度前将数据写入内核句柄，避免用户态滞留超出界面所见进度的未落盘字节。
                writer.flush().map_err(io)?;
                let instant = (j.bytes - prev) as f64 / last.elapsed().as_secs_f64();
                j.rate = if j.rate > 0. {
                    0.35 * j.rate + 0.65 * instant
                } else {
                    instant
                };
                last = Instant::now();
                prev = j.bytes;
                notify(j)
            }
        }
        writer.flush().map_err(io)?;
        if j.total.is_some_and(|n| j.bytes != n) {
            checkpoint(db, j, &f, &h)?;
            j.retry_after = Some(0);
            return Err("下载提前结束，已保留进度".into());
        }
        j.total = Some(j.bytes);
        j.eof = true;
        j.phase = Phase::Checking;
        j.lanes = 0;
        j.rate = 0.;
        checkpoint(db, j, &f, &h)?;
        notify(j);
    }
    if !j.expected.is_empty() && j.expected != j.digest {
        return Err(format!("SHA-256 不匹配，未发布文件。实际值 {}", j.digest));
    }
    if *stop.borrow() {
        return Ok(());
    }
    publish(db, j, &f)
}
