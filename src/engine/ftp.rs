//! Anonymous FTP only. Never follow a PASV response to a different host.
use super::{stream::Sink, *};
use suppaftp::{Mode, tokio::AsyncFtpStream, types::FileType};
use tokio::{io::AsyncReadExt, time::timeout};

async fn command<T>(
    future: impl std::future::Future<Output = suppaftp::FtpResult<T>>,
    reason: &str,
) -> Result<T> {
    timeout(Duration::from_secs(30), future)
        .await
        .map_err(|_| "FTP 请求超时，请检查网络后重试".to_owned())?
        .map_err(|_| reason.to_owned())
}

pub(super) async fn download(sink: &mut Sink<'_>) -> Result<()> {
    let url = Url::parse(&sink.job.url()?).map_err(|_| "FTP 地址无效")?;
    let path = source::ftp_path(&url)?;
    let host = url
        .host_str()
        .ok_or("缺少 FTP 服务器地址")?
        .trim_matches(['[', ']']);
    let mut ftp = command(
        AsyncFtpStream::connect((host, url.port().unwrap_or(21))),
        "无法连接 FTP 服务器",
    )
    .await?;
    ftp.set_passive_nat_workaround(true);
    ftp.set_mode(if host.contains(':') {
        Mode::ExtendedPassive
    } else {
        Mode::Passive
    });
    command(
        ftp.login("anonymous", "ofdown@example.invalid"),
        "服务器不接受匿名 FTP",
    )
    .await?;
    command(
        ftp.transfer_type(FileType::Binary),
        "FTP 服务器不支持二进制模式",
    )
    .await?;
    let size = command(ftp.size(&path), "服务器未返回文件长度")
        .await
        .ok()
        .map(|n| n as u64);
    if sink.job.bytes > 0 && sink.job.total.is_some() && size != sink.job.total {
        return Err("FTP 文件大小有变化，已保留原进度".into());
    }
    sink.job.total = size;
    let mut skip = sink.job.bytes;
    if skip > 0
        && size != Some(skip)
        && !sink.job.expected.is_empty()
        && size.is_some()
        && command(
            ftp.resume_transfer(usize::try_from(skip).map_err(|_| "断点过大")?),
            "FTP 服务器未接受续传",
        )
        .await
        .is_ok()
    {
        skip = 0;
    }
    let mut stream = command(
        ftp.retr_as_stream(&path),
        "无法读取 FTP 文件，请检查文件名和访问权限",
    )
    .await?;
    let mut buf = vec![0; 64 * 1024];
    let mut prefix = Sha256::new();
    sink.start(if skip > 0 {
        "FTP · 正在复核原有前缀"
    } else {
        "FTP · 匿名被动模式"
    })?;
    loop {
        let n = timeout(Duration::from_secs(30), stream.read(&mut buf))
            .await
            .map_err(|_| "FTP 读取超时")?
            .map_err(|_| "FTP 数据连接中断")?;
        if n == 0 {
            break;
        }
        let matched = skip.min(n as u64) as usize;
        if matched != 0 {
            sink.limits.charge(matched).await;
            prefix.update(&buf[..matched]);
            skip -= matched as u64;
            if skip == 0 {
                if hex(prefix.clone()) != sink.job.digest {
                    return Err("FTP 文件内容已改变，原进度已保留".into());
                }
                sink.job.strategy = "FTP · 已核对原有前缀".into();
            }
        }
        sink.write(&buf[matched..n]).await?;
    }
    if skip != 0 {
        return Err("FTP 文件长度不足，原进度已保留".into());
    }
    command(stream.finish(), "FTP 未确认传输成功，已保留进度").await?;
    Ok(())
}
