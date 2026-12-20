//! Single-request, local handoff. Named pipes on Windows, private Unix
//! sockets on Linux and macOS. Neither API opens a network control port.
use crate::{
    SeedingControl, SeedingOptions, address,
    automation::{AutomationControl, AutomationReply},
    control::{Answer, Control},
    store::crypt,
    web::{WebControl, WebStatus},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{io, path::Path, time::Duration};
#[cfg(windows)]
use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::oneshot,
    time::timeout,
};

pub const ORIGIN: &str = "chrome-extension://macbmhegdelidgfioppnpekccnnhgnih/";
pub const FIREFOX_ORIGIN: &str = "ofdown@openfastdown.local";
const MAX_PACKET: usize = 512 * 1024;

/// 浏览器扩展传递的结构化下载请求（严禁包含 Cookie 或自定义请求头）。
#[derive(Clone, Debug, Default, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BrowserDownload {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referrer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
    #[serde(default)]
    pub auto_start: bool,
}

/// 桌面端通过本机管道接收到的外部唤醒或浏览器下载请求。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Incoming {
    Show,
    Link(String),
    OpenBt(String),
    Download(BrowserDownload),
}

pub fn validate_download(item: &BrowserDownload) -> crate::Result<BrowserDownload> {
    let url = address(&item.url)?.to_string();
    let referrer = match item.referrer.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => Some(address(raw)?.to_string()),
        _ => None,
    };
    let filename = match item.filename.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => Some(crate::valid_browser_filename(raw)?),
        _ => None,
    };
    let mime = match item.mime.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            if raw.len() > 128 || raw.chars().any(char::is_control) {
                return Err("MIME 类型无效".into());
            }
            Some(raw.to_owned())
        }
        _ => None,
    };
    Ok(BrowserDownload {
        url,
        filename,
        referrer,
        mime,
        file_size: item.file_size,
        auto_start: item.auto_start,
    })
}

#[derive(Serialize, Deserialize)]
enum Request {
    Show,
    Link(String),
    Download(BrowserDownload),
    Command(Control),
    Automation(AutomationControl),
    Web(WebControl),
    Seeding(SeedingControl),
    Ping,
    OpenBt(String),
}
/// 浏览器扩展接收到的宿主回执（`task_id` 仅在自动接管已写入任务库后返回）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DownloadReply {
    pub status: &'static str,
    pub task_id: Option<String>,
}

/// 桌面端处理结构化浏览器下载请求后的回执状态。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrowserAck {
    /// 自动接管任务已写入数据库并返回真实任务编号。
    Created(String),
    /// 确认模式仅打开了桌面弹窗，尚未建立任务，浏览器应保留原下载。
    Opened,
    /// 桌面正忙或超时。
    Busy,
    /// 校验失败、目录不可用或协议不受支持，明确拒绝接管。
    Rejected,
}

#[derive(Serialize, Deserialize)]
enum Response {
    Accepted,
    Created(String),
    Opened,
    Rejected,
    Busy,
    Invalid,
    Report(Answer),
    Automation(crate::Result<AutomationReply>),
    Web(crate::Result<WebStatus>),
    Seeding(crate::Result<SeedingOptions>),
}

#[cfg(windows)]
fn pipe_name(root: &Path) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(root.as_os_str().as_encoded_bytes());
    format!(r"\\.\pipe\ofdown-handoff-{hash:x}")
}

pub(crate) fn listen(
    root: &Path,
    accept: impl Fn(Incoming, oneshot::Sender<bool>) + Send + Sync + 'static,
    download_accept: impl Fn(BrowserDownload, oneshot::Sender<BrowserAck>) + Send + Sync + 'static,
    control: impl Fn(Control, oneshot::Sender<Answer>) + Send + Sync + 'static,
    automation: impl Fn(AutomationControl, oneshot::Sender<crate::Result<AutomationReply>>)
    + Send
    + Sync
    + 'static,
    web: impl Fn(WebControl, oneshot::Sender<crate::Result<WebStatus>>) + Send + Sync + 'static,
    seeding: impl Fn(SeedingControl, oneshot::Sender<crate::Result<SeedingOptions>>)
    + Send
    + Sync
    + 'static,
) -> io::Result<()> {
    let home = root.to_owned();
    #[cfg(windows)]
    {
        let name = pipe_name(root);
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)?;
        tokio::spawn(async move {
            while server.connect().await.is_ok() {
                let Ok(next) = ServerOptions::new()
                    .reject_remote_clients(true)
                    .create(&name)
                else {
                    break;
                };
                let _ = receive(
                    &home,
                    &mut server,
                    &accept,
                    &download_accept,
                    &control,
                    &automation,
                    &web,
                    &seeding,
                )
                .await;
                server = next;
            }
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        let path = root.join("control.sock");
        if let Ok(m) = path.symlink_metadata() {
            if !m.file_type().is_socket() || std::os::unix::net::UnixStream::connect(&path).is_ok()
            {
                return Err(io::ErrorKind::AddrInUse.into());
            }
            std::fs::remove_file(&path)?;
        }
        let listener = tokio::net::UnixListener::bind(&path)?;
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = receive(
                    &home,
                    &mut stream,
                    &accept,
                    &download_accept,
                    &control,
                    &automation,
                    &web,
                    &seeding,
                )
                .await;
            }
        });
    }
    Ok(())
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

async fn read<T: DeserializeOwned>(
    root: &Path,
    pipe: &mut (impl AsyncRead + Unpin),
) -> io::Result<T> {
    let len = pipe.read_u32_le().await? as usize;
    if !(1..=MAX_PACKET).contains(&len) {
        return Err(invalid());
    }
    let mut buf = vec![0; len];
    pipe.read_exact(&mut buf).await?;
    let plain = crypt(root, &buf, false).map_err(|_| invalid())?;
    serde_json::from_slice(&plain).map_err(|_| invalid())
}

async fn write<T: Serialize>(
    root: &Path,
    pipe: &mut (impl AsyncWrite + Unpin),
    item: &T,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(item)?;
    let sealed = crypt(root, &bytes, true).map_err(|_| invalid())?;
    if sealed.len() > MAX_PACKET {
        return Err(invalid());
    }
    pipe.write_u32_le(sealed.len() as u32).await?;
    pipe.write_all(&sealed).await
}

#[allow(clippy::too_many_arguments)]
async fn receive(
    root: &Path,
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    accept: &(impl Fn(Incoming, oneshot::Sender<bool>) + Sync),
    download_accept: &(impl Fn(BrowserDownload, oneshot::Sender<BrowserAck>) + Sync),
    control: &(impl Fn(Control, oneshot::Sender<Answer>) + Sync),
    automation: &(impl Fn(AutomationControl, oneshot::Sender<crate::Result<AutomationReply>>) + Sync),
    web: &(impl Fn(WebControl, oneshot::Sender<crate::Result<WebStatus>>) + Sync),
    seeding: &(impl Fn(SeedingControl, oneshot::Sender<crate::Result<SeedingOptions>>) + Sync),
) -> io::Result<()> {
    let req = timeout(Duration::from_secs(5), read::<Request>(root, pipe))
        .await
        .map_err(|_| invalid())??;
    let is_refresh = matches!(
        req,
        Request::Automation(AutomationControl::RefreshRss { .. })
    );
    let wait = if is_refresh {
        Duration::from_secs(45)
    } else {
        Duration::from_secs(5)
    };
    let response = match req {
        Request::Ping => Response::Accepted,
        Request::Command(cmd) => {
            let (tx, rx) = oneshot::channel();
            control(cmd, tx);
            Response::Report(
                timeout(wait, rx)
                    .await
                    .map_err(|_| invalid())?
                    .map_err(|_| invalid())?,
            )
        }
        Request::Automation(cmd) => {
            let (tx, rx) = oneshot::channel();
            automation(cmd, tx);
            Response::Automation(
                timeout(wait, rx)
                    .await
                    .map_err(|_| invalid())?
                    .map_err(|_| invalid())?,
            )
        }
        Request::Web(cmd) => {
            let (tx, rx) = oneshot::channel();
            web(cmd, tx);
            Response::Web(
                timeout(wait, rx)
                    .await
                    .map_err(|_| invalid())?
                    .map_err(|_| invalid())?,
            )
        }
        Request::Seeding(cmd) => {
            let (tx, rx) = oneshot::channel();
            seeding(cmd, tx);
            Response::Seeding(
                timeout(wait, rx)
                    .await
                    .map_err(|_| invalid())?
                    .map_err(|_| invalid())?,
            )
        }
        Request::Link(url) if address(&url).is_err() => Response::Invalid,
        Request::OpenBt(input) if !is_bt(&input) => Response::Invalid,
        Request::Download(item) => match validate_download(&item) {
            Ok(clean) => {
                let (tx, rx) = oneshot::channel();
                download_accept(clean, tx);
                // 严格控制在 Chromium 2.5s 放行窗口以内，避免迟到回执与已放行下载竞态。
                match timeout(Duration::from_millis(2000), rx).await {
                    Ok(Ok(BrowserAck::Created(id))) => Response::Created(id),
                    Ok(Ok(BrowserAck::Opened)) => Response::Opened,
                    Ok(Ok(BrowserAck::Rejected)) => Response::Rejected,
                    _ => Response::Busy,
                }
            }
            Err(_) => Response::Invalid,
        },
        action => {
            let (tx, rx) = oneshot::channel();
            let incoming = match action {
                Request::Link(url) => Incoming::Link(url),
                Request::OpenBt(url) => Incoming::OpenBt(url),
                _ => Incoming::Show,
            };
            accept(incoming, tx);
            if timeout(wait, rx)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or(false)
            {
                Response::Accepted
            } else {
                Response::Busy
            }
        }
    };
    timeout(Duration::from_secs(5), async {
        write(root, pipe, &response).await?;
        let _ = pipe.read_u8().await;
        Ok(())
    })
    .await
    .map_err(|_| invalid())?
}

async fn exchange_with(root: &Path, req: Request, wait: Duration) -> io::Result<Response> {
    #[cfg(windows)]
    let mut client = ClientOptions::new().open(pipe_name(root))?;
    #[cfg(unix)]
    let mut client = tokio::net::UnixStream::connect(root.join("control.sock")).await?;
    timeout(wait, async {
        write(root, &mut client, &req).await?;
        let result = read(root, &mut client).await?;
        let _ = client.write_u8(0).await;
        Ok(result)
    })
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

async fn exchange(root: &Path, req: Request) -> io::Result<Response> {
    exchange_with(root, req, Duration::from_secs(6)).await
}

pub async fn automation(root: &Path, cmd: AutomationControl) -> crate::Result<AutomationReply> {
    let wait = if matches!(cmd, AutomationControl::RefreshRss { .. }) {
        Duration::from_secs(46)
    } else {
        Duration::from_secs(6)
    };
    match exchange_with(root, Request::Automation(cmd), wait).await {
        Ok(Response::Automation(result)) => result,
        _ => Err("未连接到本机 OFDown，自动化操作未确认".into()),
    }
}

pub async fn web(root: &Path, cmd: WebControl) -> crate::Result<WebStatus> {
    match exchange_with(root, Request::Web(cmd), Duration::from_secs(6)).await {
        Ok(Response::Web(result)) => result,
        _ => Err("未连接到本机 OFDown，Web 管理操作未确认".into()),
    }
}

pub async fn seeding(root: &Path, cmd: SeedingControl) -> crate::Result<SeedingOptions> {
    match exchange_with(root, Request::Seeding(cmd), Duration::from_secs(6)).await {
        Ok(Response::Seeding(result)) => result,
        _ => Err("未连接到本机 OFDown，做种配置未确认".into()),
    }
}

pub async fn control(root: &Path, cmd: Control) -> Answer {
    match exchange(root, Request::Command(cmd)).await {
        Ok(Response::Report(result)) => result,
        _ => Err("未连接到本机 OFDown，操作未确认，请检查任务列表".into()),
    }
}

pub async fn activate(root: &Path) -> bool {
    matches!(exchange(root, Request::Show).await, Ok(Response::Accepted))
}

pub async fn probe(root: &Path) -> &'static str {
    match exchange(root, Request::Ping).await {
        Ok(Response::Accepted) => "ready",
        Err(e) if e.raw_os_error() == Some(231) => "busy",
        _ => "offline",
    }
}

fn is_bt(input: &str) -> bool {
    crate::parse_source(input).is_ok_and(|(protocol, _)| protocol.p2p())
}

pub async fn open_bt(root: &Path, source: &str) -> bool {
    is_bt(source)
        && matches!(
            exchange(root, Request::OpenBt(source.into())).await,
            Ok(Response::Accepted)
        )
}

/// A browser acknowledgement only means that the confirmation form opened.
pub async fn send(root: &Path, input: &str) -> &'static str {
    let Ok(url) = address(input) else {
        return "invalid";
    };
    match exchange(root, Request::Link(url.into())).await {
        Ok(Response::Accepted) => "accepted",
        Ok(Response::Busy) => "busy",
        Ok(Response::Invalid) => "invalid",
        Err(e) if e.raw_os_error() == Some(231) => "busy",
        _ => "offline",
    }
}

/// 发送带建议文件名、来源页与自动开始标志的结构化浏览器下载请求。
pub async fn send_download(root: &Path, item: &BrowserDownload) -> DownloadReply {
    let Ok(clean) = validate_download(item) else {
        return DownloadReply {
            status: "invalid",
            task_id: None,
        };
    };
    match exchange_with(root, Request::Download(clean), Duration::from_millis(2200)).await {
        Ok(Response::Created(id)) => DownloadReply {
            status: "accepted",
            task_id: (!id.is_empty()).then_some(id),
        },
        Ok(Response::Opened) => DownloadReply {
            status: "opened",
            task_id: None,
        },
        Ok(Response::Rejected) => DownloadReply {
            status: "rejected",
            task_id: None,
        },
        Ok(Response::Accepted) => DownloadReply {
            status: "accepted",
            task_id: None,
        },
        Ok(Response::Busy) => DownloadReply {
            status: "busy",
            task_id: None,
        },
        Ok(Response::Invalid) => DownloadReply {
            status: "invalid",
            task_id: None,
        },
        Err(e) if e.raw_os_error() == Some(231) => DownloadReply {
            status: "busy",
            task_id: None,
        },
        _ => DownloadReply {
            status: "offline",
            task_id: None,
        },
    }
}
