//! VOD to a single transport stream or fragmented MP4. No decryption, live
//! capture, transcoding or external media processes.
use super::{stream::Sink, *};
use m3u8_rs::{ByteRange, MediaPlaylist, Playlist};

const MAX_PLAYLIST: usize = 2 * 1024 * 1024;
const MAX_FRAGMENTS: usize = 16384;

struct Unit {
    url: Url,
    range: Option<(u64, u64)>, // inclusive
}

fn resolve(base: &Url, raw: &str) -> Result<Url> {
    let url = base.join(raw).map_err(|_| "播放列表中的分片地址无效")?;
    if base.scheme() == "https" && url.scheme() != "https" {
        return Err("拒绝从 HTTPS 降级到不安全的分片地址".into());
    }
    address(url.as_str()).map_err(|_| "分片仅支持无账号密码的 HTTP(S) 地址".into())
}

async fn manifest(client: &Client, mut url: Url) -> Result<(Url, MediaPlaylist, String)> {
    for _ in 0..=3 {
        let mut response = client
            .get(url)
            .header(ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(transport)?;
        if response.status() != StatusCode::OK {
            return Err(format!(
                "HLS 播放列表返回 HTTP {}",
                response.status().as_u16()
            ));
        }
        let base = response.url().clone();
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if data.len() + chunk.len() > MAX_PLAYLIST {
                return Err("播放列表超过 2 MiB".into());
            }
            data.extend_from_slice(&chunk);
        }
        let text = std::str::from_utf8(&data).map_err(|_| "播放列表需要 UTF-8 编码")?;
        if !text.starts_with("#EXTM3U")
            || text.lines().any(|line| {
                let line = line.trim();
                line.starts_with("#EXT-X-SESSION-KEY:")
                    || (line.starts_with("#EXT-X-KEY:") && line != "#EXT-X-KEY:METHOD=NONE")
            })
        {
            return Err("需要有效、未加密的 M3U8 播放列表".into());
        }
        let (remaining, playlist) =
            m3u8_rs::parse_playlist(&data).map_err(|_| "播放列表格式无效")?;
        if !remaining.iter().all(u8::is_ascii_whitespace) {
            return Err("播放列表未能完整解析".into());
        }
        match playlist {
            Playlist::MasterPlaylist(master) => {
                let variant = master
                    .variants
                    .iter()
                    .filter(|v| !v.is_i_frame && v.audio.is_none() && v.video.is_none())
                    .max_by_key(|v| v.bandwidth)
                    .ok_or("未找到音视频合流的清晰度，请提供独立的媒体列表")?;
                url = resolve(&base, &variant.uri)?;
            }
            Playlist::MediaPlaylist(media) => {
                if !media.end_list || media.segments.is_empty() {
                    return Err("仅支持已结束的点播列表，暂不录制直播".into());
                }
                if media.i_frames_only
                    || media.segments.len() > MAX_FRAGMENTS
                    || text
                        .lines()
                        .any(|s| s.starts_with("#EXT-X-GAP") || s.starts_with("#EXT-X-PART:"))
                    || text
                        .lines()
                        .filter(|l| !l.trim().is_empty() && !l.trim().starts_with('#'))
                        .count()
                        != media.segments.len()
                {
                    return Err("播放列表包含缺失、不完整或过多分片".into());
                }
                let mut hash = Sha256::new();
                hash.update(base.as_str());
                hash.update([0]);
                hash.update(&data);
                return Ok((base, media, hex(hash)));
            }
        }
    }
    Err("播放列表嵌套过深".into())
}

fn unit(base: &Url, uri: &str, br: Option<&ByteRange>, prev: Option<&Unit>) -> Result<Unit> {
    let url = resolve(base, uri)?;
    let range = match br {
        Some(r) => {
            let from = r
                .offset
                .or_else(|| {
                    prev.filter(|p| p.url == url)
                        .and_then(|p| p.range?.1.checked_add(1))
                })
                .ok_or("HLS 区间缺少起点")?;
            let to = r
                .length
                .checked_sub(1)
                .and_then(|n| from.checked_add(n))
                .ok_or("HLS 分片长度无效")?;
            Some((from, to))
        }
        None => None,
    };
    Ok(Unit { url, range })
}

fn plan(base: &Url, media: &MediaPlaylist) -> Result<Vec<Unit>> {
    let mut units: Vec<Unit> = Vec::new();
    for seg in &media.segments {
        if seg.discontinuity || !seg.duration.is_finite() || seg.duration < 0. {
            return Err("暂不支持不连续或时长异常的媒体分片".into());
        }
        if let Some(map) = &seg.map {
            let init = unit(base, &map.uri, map.byte_range.as_ref(), None)?;
            if let Some(first) = units.first() {
                if first.url != init.url || first.range != init.range {
                    return Err("初始化分片发生变化，不能直接合并".into());
                }
            } else {
                units.push(init);
            }
        }
        units.push(unit(base, &seg.uri, seg.byte_range.as_ref(), units.last())?);
    }
    Ok(units)
}

async fn fetch(sink: &mut Sink<'_>, client: &Client, unit: &Unit) -> Result<()> {
    let mut req = client
        .get(unit.url.clone())
        .header(ACCEPT_ENCODING, "identity");
    if let Some((from, to)) = unit.range {
        req = req.header(RANGE, format!("bytes={from}-{to}"));
    }
    let mut response = req.send().await.map_err(|e| {
        if e.is_timeout() {
            sink.job.retry_after = Some(0);
        }
        transport(e)
    })?;
    let h = response.headers();
    if h.get_all(CONTENT_ENCODING).iter().any(|v| v != "identity")
        || h.get_all(CONTENT_TYPE).iter().any(|v| {
            v.to_str().is_ok_and(|s| {
                let mime = s.to_ascii_lowercase();
                mime.starts_with("text/html") || mime.starts_with("multipart/")
            })
        })
    {
        return Err("分片编码或类型错误，已保留完整分片".into());
    }
    if matches!(
        response.status().as_u16(),
        408 | 429 | 500 | 502 | 503 | 504
    ) {
        sink.job.retry_after = retry_delay(h);
    }
    let length = match (unit.range, response.status()) {
        (Some((a, b)), StatusCode::PARTIAL_CONTENT) => {
            let range = h
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_range);
            if !matches!(range, Some((x,y,_)) if (a,b)==(x,y))
                || h.get_all(CONTENT_RANGE).iter().count() != 1
            {
                return Err("媒体分片返回错误的字节区间".into());
            }
            Some(b - a + 1)
        }
        (None, StatusCode::OK) if !h.contains_key(CONTENT_RANGE) => response.content_length(),
        _ => {
            return Err(format!(
                "分片响应与请求不符 · HTTP {}",
                response.status().as_u16()
            ));
        }
    };
    if length.is_none()
        && matches!(
            response.version(),
            reqwest::Version::HTTP_10 | reqwest::Version::HTTP_11
        )
        && !h
            .get(TRANSFER_ENCODING)
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"chunked"))
    {
        return Err("无法确认分片完整性".into());
    }
    let mut read = 0u64;
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        sink.job.retry_after = Some(0);
        transport(e)
    })? {
        read = read.checked_add(chunk.len() as u64).ok_or("分片长度异常")?;
        if length.is_some_and(|n| read > n) {
            return Err("媒体分片超长".into());
        }
        sink.write(&chunk).await?;
    }
    if read == 0 || length.is_some_and(|n| read != n) {
        return Err("媒体分片为空或提前结束".into());
    }
    Ok(())
}

pub(super) async fn download(sink: &mut Sink<'_>, client: &Client) -> Result<()> {
    let original = sink.job.url()?;
    let (base, media, fingerprint) = manifest(client, address(&original)?).await?;
    let units = plan(&base, &media)?;
    if sink.job.units_done > 0
        && (sink.job.resource != fingerprint || sink.job.units_total as usize != units.len())
    {
        return Err("播放列表已变化，无法复用已有分片".into());
    }
    if media.segments[0].map.is_some() && sink.job.automatic_name && sink.job.name.ends_with(".ts")
    {
        sink.job.name = Path::new(&sink.job.name)
            .with_extension("mp4")
            .to_string_lossy()
            .into_owned();
    }
    sink.job.resource = fingerprint;
    sink.job.units_total = units.len() as u32;
    sink.start("HLS · 按播放列表顺序保存已验证的分片")?;
    for unit in units.iter().skip(sink.job.units_done as usize) {
        fetch(sink, client, unit).await?;
        sink.job.units_done += 1;
        sink.commit()?;
        (sink.notify)(sink.job);
    }
    Ok(())
}
