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

#[derive(Serialize, Deserialize)]
enum Request {
    Show,
    Link(String),
    Command(Control),
    Automation(AutomationControl),
    Web(WebControl),
    Seeding(SeedingControl),
    Ping,
    OpenBt(String),
}
#[derive(Serialize, Deserialize)]
enum Response {
    Accepted,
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
    accept: impl Fn(String, oneshot::Sender<bool>) + Send + Sync + 'static,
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

async fn receive(
    root: &Path,
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    accept: &(impl Fn(String, oneshot::Sender<bool>) + Sync),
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
        action => {
            let (tx, rx) = oneshot::channel();
            let arg = match action {
                Request::Link(url) | Request::OpenBt(url) => url,
                _ => String::new(),
            };
            accept(arg, tx);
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
