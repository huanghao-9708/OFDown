//! Interpret an explicit task source without connecting to it. The browser
//! bridge continues to call address() and can never open local files or P2P.
use super::{Result, Url, address, valid_name};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub enum Protocol {
    #[default]
    Http,
    Ftp,
    Hls,
    Torrent,
    Magnet,
}

impl Protocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Http => "HTTP",
            Self::Ftp => "FTP",
            Self::Hls => "HLS",
            Self::Torrent => "BT 种子",
            Self::Magnet => "磁力链接",
        }
    }
    pub fn p2p(self) -> bool {
        matches!(self, Self::Magnet | Self::Torrent)
    }
}

pub fn parse_source(raw: &str) -> Result<(Protocol, Url)> {
    let s = raw.trim();
    if s.len() > 16384 || s.chars().any(char::is_control) {
        return Err("链接过长或包含控制字符".into());
    }
    let path = Path::new(s);
    if path.is_absolute()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"))
    {
        return Url::from_file_path(path)
            .map(|u| (Protocol::Torrent, u))
            .map_err(|_| "请选择本地 .torrent 文件".into());
    }
    if s.chars().any(char::is_whitespace) {
        return Err("请去掉链接中的空白字符".into());
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("magnet:?") {
        let url = Url::parse(s).map_err(|_| "磁力链接格式有误")?;
        let hash = url
            .query_pairs()
            .filter(|(k, _)| k == "xt")
            .find_map(|(_, v)| v.strip_prefix("urn:btih:").map(str::to_owned))
            .ok_or("磁力链接需要 BT v1 信息哈希")?;
        if !(hash.len() == 40 && hash.bytes().all(|c| c.is_ascii_hexdigit())
            || hash.len() == 32
                && hash
                    .bytes()
                    .all(|c| c.is_ascii_alphabetic() || (b'2'..=b'7').contains(&c)))
        {
            return Err("磁力链接的 BT 信息哈希无效".into());
        }
        return Ok((Protocol::Magnet, url));
    }
    if lower.starts_with("ftp://") {
        let u = Url::parse(s).map_err(|_| "FTP 地址格式有误")?;
        let decoded = ftp_path(&u)?;
        if u.host_str().is_none()
            || !u.username().is_empty()
            || u.password().is_some()
            || u.query().is_some()
            || u.fragment().is_some()
            || decoded.ends_with('/')
        {
            return Err("请输入匿名 FTP 文件地址，请勿带账号、密码、查询参数或目录".into());
        }
        return Ok((Protocol::Ftp, u));
    }
    let force_hls = lower.starts_with("hls+");
    let url = address(if force_hls { &s[4..] } else { s })
        .map_err(|_| "请输入 HTTP(S)、匿名 FTP、M3U8、磁力链接或本地种子文件".to_owned())?;
    if url.as_str().len() > 16384 {
        return Err("规范化后的链接超过 16 KiB".into());
    }
    let hls = force_hls || url.path().to_ascii_lowercase().ends_with(".m3u8");
    Ok((if hls { Protocol::Hls } else { Protocol::Http }, url))
}

pub(crate) fn normalized(raw: &str) -> Result<String> {
    let (kind, url) = parse_source(raw)?;
    Ok(match kind {
        Protocol::Torrent => raw.trim().into(),
        Protocol::Hls if !url.path().to_ascii_lowercase().ends_with(".m3u8") => {
            format!("hls+{url}")
        }
        _ => url.into(),
    })
}

pub(crate) fn ftp_path(url: &Url) -> Result<String> {
    let path = percent_encoding::percent_decode_str(url.path())
        .decode_utf8()
        .map_err(|_| "FTP 路径需要 UTF-8 编码")?;
    if path.is_empty() || path.chars().any(char::is_control) {
        return Err("FTP 文件路径无效".into());
    }
    Ok(path.into_owned())
}

pub fn suggested_name(raw: &str) -> String {
    let Ok((kind, url)) = parse_source(raw) else {
        return String::new();
    };
    let tail = url
        .path_segments()
        .and_then(|mut p| p.next_back())
        .unwrap_or("");
    let name = percent_encoding::percent_decode_str(tail).decode_utf8_lossy();
    let guess = match kind {
        Protocol::Hls => {
            let stem = Path::new(name.as_ref())
                .file_stem()
                .and_then(|v| v.to_str())
                .unwrap_or("video");
            format!("{stem}.ts")
        }
        Protocol::Torrent => Path::new(name.as_ref())
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        Protocol::Magnet => url
            .query_pairs()
            .find(|(k, _)| k == "dn")
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default(),
        _ => name.into_owned(),
    };
    if valid_name(&guess) && guess.encode_utf16().count() <= 240 {
        guess
    } else if kind.p2p() {
        "BT 下载".into()
    } else if kind == Protocol::Hls {
        "video.ts".into()
    } else {
        "download.bin".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn types_and_unsafe_fields() {
        let magnet = "magnet:?xt=urn:btih:0011223344556677889900112233445566778899&dn=example";
        assert_eq!(parse_source(magnet).unwrap().0, Protocol::Magnet);
        assert_eq!(suggested_name(magnet), "example");
        assert_eq!(
            suggested_name("https://example.org/a/list.M3U8?token=1"),
            "list.ts"
        );
        assert_eq!(
            parse_source("hls+https://example.org/player?id=1")
                .unwrap()
                .0,
            Protocol::Hls
        );
        assert_eq!(
            parse_source("ftp://127.0.0.1/test%20bin").unwrap().0,
            Protocol::Ftp
        );
        for raw in [
            "magnet:?xt=urn:btih:a",
            "ftp://user:pw@127.0.0.1/a",
            "ftp://example.org/a%0D%0Ab",
            "ftp://example.org/",
            "file:///etc/passwd",
        ] {
            assert!(parse_source(raw).is_err(), "{raw}");
        }
        assert!(address(magnet).is_err());
    }
}
