//! Parallel HTTP ranges with bounded read-ahead and a single ordered writer.
//! Futures live inside Reader, so dropping the reader cancels unfinished ranges.
use super::*;
use crate::limits::{RangeBudget, RangePermit};
use bytes::Bytes;
use futures_util::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use reqwest::Response;
use std::{collections::BTreeMap, sync::Arc};

const MIB: u64 = 1024 * 1024;
const MIN_SIZE: u64 = 4 * MIB;
const SAMPLE: u64 = MIB / 2;
const READ_AHEAD: u64 = 8 * MIB;

#[derive(Clone)]
struct Source {
    limits: Limits,
    client: Client,
    url: Arc<str>,
    referrer: Option<HeaderValue>,
    tag: Arc<str>,
    resource: Arc<str>,
    total: u64,
}

#[derive(Debug)]
enum Failure {
    Limited,
    Unsafe(String),
    Ignored,
    Transient(u64),
}
type Fetch<T> = std::result::Result<T, Failure>;
type Piece = BoxFuture<'static, Fetch<(u64, Bytes)>>;

impl Source {
    async fn request(&self, start: u64, end: u64) -> Fetch<Response> {
        let url = if self.url.as_ref() == sample::URL {
            sample::serve(start as usize, Some(end as usize)).map_err(Failure::Unsafe)?
        } else {
            self.url.to_string()
        };
        let mut req = self
            .client
            .get(url)
            .header(ACCEPT_ENCODING, "identity")
            .header(RANGE, format!("bytes={start}-{}", end - 1))
            .header(IF_RANGE, self.tag.as_ref());
        if let Some(referer) = &self.referrer {
            req = req.header(REFERER, referer.clone());
        }
        let r = req.send().await.map_err(|_| Failure::Transient(1))?;
        if matches!(r.status().as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
            let delay = retry_delay(r.headers()).unwrap_or(u64::MAX);
            if delay > 15 {
                return Err(Failure::Unsafe(
                    "来源要求延后请求，请稍后使用单流重试".into(),
                ));
            }
            return Err(Failure::Transient(delay.max(1)));
        }
        if r.status() == StatusCode::OK {
            return Err(Failure::Ignored);
        }
        if r.status() != StatusCode::PARTIAL_CONTENT {
            return Err(Failure::Unsafe(format!(
                "分段请求返回 HTTP {}，已停止拼接并保留进度",
                r.status().as_u16()
            )));
        }
        let headers = r.headers();
        let string = |key: HeaderName| headers.get(key).and_then(|v| v.to_str().ok());
        let valid_range =
            string(CONTENT_RANGE).and_then(parse_range) == Some((start, end - 1, self.total));
        let resource = resource_key(self.url.as_ref(), &r);
        if !valid_range
            || headers.get_all(CONTENT_RANGE).iter().count() != 1
            || headers.get_all(ETAG).iter().count() != 1
            || string(ETAG) != Some(self.tag.as_ref())
            || resource != self.resource.as_ref()
            || r.content_length().is_some_and(|n| n != end - start)
            || (headers.contains_key(CONTENT_ENCODING)
                && string(CONTENT_ENCODING) != Some("identity"))
            || headers.get_all(CONTENT_ENCODING).iter().count() > 1
            || string(CONTENT_TYPE)
                .is_some_and(|s| s.to_ascii_lowercase().starts_with("multipart/"))
        {
            return Err(Failure::Unsafe(
                "分段区间或文件版本不一致，已停止拼接".into(),
            ));
        }
        Ok(r)
    }
    fn piece(self, start: u64, end: u64, first: Option<Response>) -> Piece {
        async move {
            let mut r = match first {
                Some(r) => r,
                None => self.request(start, end).await?,
            };
            let length = (end - start) as usize;
            let mut data = Vec::with_capacity(length);
            while let Some(chunk) = r.chunk().await.map_err(|_| Failure::Transient(1))? {
                if chunk.len() > length - data.len() {
                    return Err(Failure::Unsafe("分段超出预期长度".into()));
                }
                self.limits.charge(chunk.len()).await;
                data.extend_from_slice(&chunk)
            }
            if data.len() != length {
                return Err(Failure::Transient(1));
            }
            Ok((start, Bytes::from(data)))
        }
        .boxed()
    }
}

struct Controller {
    target: usize,
    baseline: f64,
    since: Instant,
    received: u64,
    samples: usize,
    ceiling: usize,
}
impl Controller {
    fn new(rate: f64, ceiling: usize) -> Self {
        Self {
            target: 2,
            baseline: rate,
            since: Instant::now(),
            received: 0,
            samples: 0,
            ceiling,
        }
    }
    fn tune(&mut self, rate: f64) {
        if rate > self.baseline * 1.10 {
            self.target = (self.target + (self.target / 3).max(1)).min(self.ceiling);
        } else if rate < self.baseline * 0.85 {
            self.target = (self.target - 1).max(1);
            self.ceiling = self.target;
        }
        self.baseline = rate;
    }
    fn observe(&mut self, bytes: u64) {
        self.received += bytes;
        self.samples += 1;
        // Sample whole waves. Measuring two near-simultaneous completions
        // individually would give a misleading throughput spike.
        if self.samples >= self.target && self.since.elapsed() >= Duration::from_millis(250) {
            self.tune(self.received as f64 / self.since.elapsed().as_secs_f64());
            self.since = Instant::now();
            self.received = 0;
            self.samples = 0;
        }
    }
}

struct Parallel {
    source: Source,
    next: u64,
    block: u64,
    inflight: FuturesUnordered<Piece>,
    ready: BTreeMap<u64, Bytes>,
    permits: Vec<RangePermit>,
    control: Controller,
}
impl Parallel {
    fn schedule(&mut self, extra: &RangeBudget) {
        // Count completed out-of-order blocks too, so a slow first range
        // can't consume a second window of memory in every task.
        let target = self.control.target.min(extra.ceiling());
        while self.next < self.source.total
            && self.inflight.len() < target
            && self.ready.len() + self.inflight.len() <= target
        {
            if self.ready.len() + self.inflight.len() > self.permits.len() {
                let Some(p) = extra.acquire() else {
                    break;
                };
                self.permits.push(p);
            }
            let start = self.next;
            let remaining = self.source.total - start;
            // Subdivide the tail to prevent one last large range holding up all lanes.
            let slice = if remaining < self.block * self.control.target as u64 {
                remaining.div_ceil(self.control.target as u64).max(MIB / 4)
            } else {
                self.block
            };
            let end = start + slice.min(remaining);
            self.inflight
                .push(self.source.clone().piece(start, end, None));
            self.next = end;
        }
        self.permits
            .truncate((self.ready.len() + self.inflight.len()).saturating_sub(1));
    }
    async fn read(&mut self, j: &mut Job, extra: &RangeBudget) -> Fetch<Option<Bytes>> {
        loop {
            self.schedule(extra);
            j.lanes = self.inflight.len() as u8;
            j.peak = j.peak.max(j.lanes);
            if let Some(data) = self.ready.remove(&j.bytes) {
                self.permits
                    .truncate((self.ready.len() + self.inflight.len()).saturating_sub(1));
                return Ok(Some(data));
            }
            let Some(item) = self.inflight.next().await else {
                if j.bytes == self.source.total && self.ready.is_empty() {
                    return Ok(None);
                }
                return Err(Failure::Unsafe("分段未连续覆盖目标文件，已停止保存".into()));
            };
            let (start, data) = item?;
            self.control.observe(data.len() as u64);
            self.ready.insert(start, data);
        }
    }
}

pub(super) struct Reader {
    limits: Limits,
    pending: Bytes,
    original: Option<Response>,
    parallel: Option<Parallel>,
    extra: RangeBudget,
    started: Instant,
    initial: u64,
    consider: bool,
}
impl Reader {
    pub(super) fn new(j: &mut Job, response: Response, extra: RangeBudget, limits: Limits) -> Self {
        j.lanes = 1;
        j.peak = j.peak.max(1);
        let reason = if j.single {
            "已选单流"
        } else if limits.enabled() {
            "已限速，使用单流"
        } else if j.total.is_none() {
            "大小未知"
        } else if j
            .total
            .is_some_and(|n| n.saturating_sub(j.bytes) < MIN_SIZE)
        {
            "剩余不足 4 MiB"
        } else if !j.resumable() {
            "缺少可验证的区间支持"
        } else {
            ""
        };
        j.strategy = reason.into();
        Self {
            limits,
            pending: Bytes::new(),
            original: Some(response),
            parallel: None,
            extra,
            started: Instant::now(),
            initial: j.bytes,
            consider: reason.is_empty(),
        }
    }
    async fn probe(&mut self, j: &mut Job, client: &Client) -> Result<()> {
        self.consider = false;
        if self.limits.enabled() {
            j.strategy = "已限速，使用单流".into();
            return Ok(());
        }
        let total = j.total.ok_or("缺少文件长度")?;
        let rate =
            (j.bytes - self.initial) as f64 / self.started.elapsed().as_secs_f64().max(0.001);
        if (total - j.bytes) as f64 / rate < 1.5 {
            j.strategy = "单流预计很快完成".into();
            return Ok(());
        }
        let Some(permit) = self.extra.acquire() else {
            j.strategy = "并发名额已满".into();
            return Ok(());
        };
        let job_url = j.url()?;
        let referrer = j
            .referrer_url()
            .and_then(|r| safe_referer(&job_url, &r, j.full_referrer));
        let source = Source {
            limits: self.limits.clone(),
            client: client.clone(),
            url: job_url.into(),
            referrer,
            tag: j.tag.as_deref().ok_or("缺少强验证器")?.into(),
            resource: j.resource.as_str().into(),
            total,
        };
        let block = if rate > 8. * MIB as f64 {
            2 * MIB
        } else if rate < 0.75 * MIB as f64 {
            MIB / 2
        } else {
            MIB
        };
        let ceiling = self.extra.ceiling().min(match j.range_limit {
            2..=32 => usize::from(j.range_limit),
            _ => 32,
        });
        // High connection counts use smaller pieces. At 32 lanes a typical
        // block is 256 KiB, with at most one extra block for reordering.
        let block = block.min(READ_AHEAD / ceiling as u64);
        let end = j.bytes + block.min(total - j.bytes);
        // Keep the existing GET alive until the bounded request proves support.
        let first = match tokio::time::timeout(Duration::from_secs(4), source.request(j.bytes, end))
            .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(Failure::Ignored)) => {
                // Accept-Ranges is only a hint. A full response disproves it for this attempt.
                j.ranges = false;
                j.strategy = "服务器忽略分段，沿用原连接".into();
                return Ok(());
            }
            _ => {
                j.strategy = "分段探测未通过，沿用原连接".into();
                return Ok(());
            }
        };
        self.original.take();
        self.pending = Bytes::new();
        let inflight = FuturesUnordered::new();
        inflight.push(source.clone().piece(j.bytes, end, Some(first)));
        self.parallel = Some(Parallel {
            source,
            next: end,
            block,
            inflight,
            ready: BTreeMap::new(),
            permits: vec![permit],
            control: Controller::new(rate, ceiling),
        });
        if let Some(logger) = &self.limits.logger {
            logger.record(
                "HTTP",
                Some(&j.id),
                &format!("启用智能分段 ceiling={ceiling}"),
            );
        }
        j.strategy = "智能分段".into();
        Ok(())
    }
    pub(super) async fn next(
        &mut self,
        j: &mut Job,
        client: &Client,
        notify: &impl Fn(&Job),
    ) -> Result<Option<Bytes>> {
        if self.consider && j.bytes - self.initial >= SAMPLE && j.total.is_some_and(|t| t > j.bytes)
        {
            self.probe(j, client).await?;
        }
        if let Some(parallel) = &mut self.parallel {
            let result = tokio::select! {
                biased;
                _=async{while !self.limits.enabled(){tokio::time::sleep(Duration::from_millis(100)).await;}}=>Err(Failure::Limited),
                data=parallel.read(j,&self.extra)=>data,
            };
            match result {
                Err(Failure::Limited) => {
                    self.parallel.take();
                    if Some(j.bytes) == j.total {
                        return Ok(None);
                    }
                    j.rate = 0.;
                    j.lanes = 1;
                    j.strategy = "已限速，切换到单流".into();
                    notify(j);
                    let response = open(j, client).await?;
                    validate(j, &response)?;
                    self.original = Some(response);
                }
                Ok(data) => return Ok(data),
                Err(Failure::Unsafe(msg)) => return Err(msg),
                Err(Failure::Ignored) => {
                    return Err("服务器取消区间响应，已保留进度。请切换单流后重试".into());
                }
                Err(Failure::Transient(delay)) => {
                    // Cancel all other ranges before issuing a single conditional GET.
                    self.parallel.take();
                    j.lanes = 0;
                    j.rate = 0.;
                    j.strategy = format!("分段中断，{delay} 秒后回退单流");
                    notify(j);
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    let response = open(j, client).await?;
                    validate(j, &response)?;
                    self.original = Some(response);
                    j.lanes = 1;
                    j.strategy = "分段中断，已回退单流".into();
                    notify(j);
                }
            }
        }
        if self.pending.is_empty() {
            let Some(chunk) = self
                .original
                .as_mut()
                .ok_or("连接已关闭")?
                .chunk()
                .await
                .map_err(|e| {
                    j.retry_after = Some(0);
                    transport(e)
                })?
            else {
                return Ok(None);
            };
            self.pending = chunk;
        }
        let n = self.pending.len().min(self.limits.quantum());
        self.limits.charge(n).await;
        Ok(Some(self.pending.split_to(n)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_ceiling_requires_sustained_gains() {
        let mut c = Controller::new(100., 32);
        c.tune(105.);
        assert_eq!(c.target, 2);
        for _ in 0..16 {
            c.tune(c.baseline * 1.3);
        }
        assert_eq!(c.target, 32);
        let mut c = Controller::new(100., 2);
        c.tune(200.);
        assert_eq!(c.target, 2);
    }

    #[tokio::test]
    async fn thirty_two_ordered_local_ranges_reassemble_the_original() {
        use crate::limits::Bucket;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut j = Job::prepare(
            sample::URL,
            "verified.bin",
            root,
            sample::HASH,
            false,
            &root.join("data"),
            |_| false,
        )
        .unwrap();
        let total = 16 * MIB;
        let source = Source {
            limits: Limits {
                #[cfg(feature = "bt")]
                bt_queue: None,
                #[cfg(feature = "bt")]
                bt_policy: None,
                #[cfg(feature = "bt")]
                upload_allowed: None,
                logger: None,
                local: Bucket::new(0),
                global: Bucket::new(0),
                upload_global: Bucket::new(0),
                upload_local: Bucket::new(0),
            },
            client: client("direct").unwrap(),
            url: sample::URL.into(),
            referrer: None,
            tag: "\"ofdown-v1\"".into(),
            resource: hex(Sha256::new_with_prefix(sample::URL)).into(),
            total,
        };
        let extra = RangeBudget::new(32);
        let mut control = Controller::new(100., extra.ceiling());
        // Simulate previous sustained throughput gains, then exercise all
        // real HTTP range requests and validate the resulting byte stream.
        for _ in 0..16 {
            control.tune(control.baseline * 1.3);
        }
        let mut h = Sha256::new();
        let prefix: Vec<u8> = (0..65536).map(|i| i as u8).collect();
        for _ in 0..128 {
            h.update(&prefix);
        }
        j.bytes = 8 * MIB;
        let mut reader = Parallel {
            source,
            next: j.bytes,
            block: READ_AHEAD / 32,
            inflight: FuturesUnordered::new(),
            ready: BTreeMap::new(),
            permits: vec![],
            control,
        };
        while let Some(chunk) = reader.read(&mut j, &extra).await.unwrap() {
            h.update(&chunk);
            j.bytes += chunk.len() as u64;
            assert!(reader.inflight.len() + reader.ready.len() <= 32);
        }
        assert_eq!(j.peak, 32);
        assert_eq!(j.bytes, total);
        assert_eq!(hex(h), sample::HASH);
        assert!(reader.permits.is_empty());
    }

    #[test]
    fn adapt_with_ceiling() {
        let mut c = Controller::new(100., 4);
        c.tune(165.);
        assert_eq!(c.target, 3);
        c.tune(240.);
        assert_eq!(c.target, 4);
        c.tune(360.);
        assert_eq!(c.target, 4);
        c.tune(180.);
        assert_eq!(c.target, 3);
        c.tune(280.);
        assert_eq!(c.target, 3);
    }
}
