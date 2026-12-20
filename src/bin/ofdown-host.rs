//! Chrome, Edge and Firefox native messaging host. One request and one answer.
use ofdown::{bridge, data_folder};
use serde::Deserialize;
use std::io::{self, Read, Write};

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Message {
    Link { url: String },
    Probe { probe: bool },
    Download(bridge::BrowserDownload),
}

fn read_request(mut input: impl Read) -> Option<Message> {
    let mut header = [0; 4];
    input.read_exact(&mut header).ok()?;
    let len = u32::from_le_bytes(header) as usize;
    if !(1..=96 * 1024).contains(&len) {
        return None;
    }
    let mut frame = vec![0; len];
    input.read_exact(&mut frame).ok()?;
    serde_json::from_slice(&frame).ok()
}

fn run() -> &'static str {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().unwrap_or_default();
    let manifest = std::path::Path::new(&first);
    let firefox = manifest.is_absolute()
        && manifest.file_name().is_some_and(|n| {
            n == "org.ofdown.bridge.firefox.json" || n == "org.ofdown.bridge.json"
        })
        && args.next().as_deref() == Some(bridge::FIREFOX_ORIGIN.as_ref());
    if !firefox && first != bridge::ORIGIN {
        return "invalid";
    }
    let Some(message) = read_request(io::stdin().lock()) else {
        return "invalid";
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return "offline";
    };
    let root = data_folder();
    runtime.block_on(async {
        match message {
            Message::Link { url } => bridge::send(&root, &url).await,
            Message::Probe { probe: true } => bridge::probe(&root).await,
            Message::Probe { probe: false } => "invalid",
            Message::Download(item) => bridge::send_download(&root, &item).await,
        }
    })
}

fn main() -> io::Result<()> {
    let response = serde_json::json!({ "status": run() }).to_string();
    let mut out = io::stdout().lock();
    out.write_all(&(response.len() as u32).to_le_bytes())?;
    out.write_all(response.as_bytes())?;
    out.flush()
}
