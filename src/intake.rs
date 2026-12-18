//! Pure link recognition for an explicit paste. Submission still validates every line.
use super::{Result, io, source};
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

pub struct Intake {
    pub urls: Vec<String>,
    pub duplicates: usize,
    pub invalid: usize,
}

pub fn extract_links(text: &str) -> Result<Intake> {
    if text.len() > 2 * 1024 * 1024 {
        return Err("文本超过 2 MiB，请分批粘贴".into());
    }
    let mut result = Intake {
        urls: Vec::new(),
        duplicates: 0,
        invalid: 0,
    };
    let mut seen = HashSet::new();
    for line in text.lines() {
        let line = line.trim();
        for word in line.split(|c: char| {
            c.is_whitespace() || "<>\"“”‘’《》【】（），。；！？、|".contains(c) || c == '\u{200b}'
        }) {
            let lower = word.to_ascii_lowercase();
            let Some(i) = lower.match_indices(['h', 'f', 'm']).find_map(|(i, _)| {
                let s = &lower[i..];
                let boundary =
                    i == 0 || lower[..i].ends_with(['(', '[', '\'', '\u{60}', ':', '：']);
                (boundary
                    && [
                        "https://",
                        "http://",
                        "ftp://",
                        "hls+http://",
                        "hls+https://",
                        "magnet:?",
                    ]
                    .iter()
                    .any(|prefix| s.starts_with(prefix)))
                .then_some(i)
            }) else {
                continue;
            };
            let mut raw = &word[i..];
            // Only drop surrounding punctuation. In particular, a comma or plus in a
            // signed query and balanced parentheses in a filename are significant.
            if i != 0 || word != line {
                if !raw.contains('?') {
                    raw = raw.trim_end_matches(['.', ',', ';', '!']);
                }
                if word[..i].ends_with(['\'', '\u{60}']) {
                    raw = raw.trim_end_matches(['\'', '\u{60}']);
                }
            }
            for (open, close) in [('(', ')'), ('[', ']')] {
                if raw.ends_with(close) {
                    let extra = raw
                        .matches(close)
                        .count()
                        .saturating_sub(raw.matches(open).count());
                    raw = &raw
                        [..raw.len() - extra.min(raw.len() - raw.trim_end_matches(close).len())];
                }
            }
            let Ok(url) = source::normalized(raw) else {
                result.invalid += 1;
                continue;
            };
            if seen.insert(url.clone()) {
                result.urls.push(url);
                if result.urls.len() > 100 {
                    return Err("识别到超过 100 条不同的链接，请分批粘贴".into());
                }
            } else {
                result.duplicates += 1;
            }
        }
    }
    if result.urls.is_empty() {
        return Err("未识别到可用的下载链接，请检查后重新粘贴".into());
    }
    Ok(result)
}

/// The return value is always one literal path component, never user input.
pub fn category(filename: &str) -> &'static str {
    let ext = Path::new(filename.trim())
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "tgz" => "压缩包",
        "mp4" | "mkv" | "avi" | "webm" | "mov" | "wmv" | "flv" | "m4v" | "ts" => "视频",
        "mp3" | "flac" | "wav" | "ogg" | "aac" | "m4a" | "opus" | "wma" => "音频",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "bmp" | "svg" | "heic" | "tiff" => {
            "图片"
        }
        "pdf" | "txt" | "md" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "csv"
        | "epub" | "rtf" => "文档",
        "exe" | "msi" | "msix" | "msixbundle" | "apk" | "dmg" | "iso" | "appx" => "软件",
        _ => "其他",
    }
}

pub(crate) fn category_folder(dir: &Path, name: &str, group: &str) -> Result<PathBuf> {
    let mut target = dir.to_owned();
    if !group.is_empty() {
        if !super::valid_name(group) {
            return Err("分类父文件夹名称无效".into());
        }
        target.push(group);
        ensure_category(&target)?;
    }
    target.push(category(name));
    ensure_category(&target)?;
    Ok(target)
}

/// 在已验证的基目录下创建显式指定分类目录（如 `"视频"`、`"软件"`）。
pub(crate) fn fixed_category_folder(dir: &Path, explicit: &str) -> Result<PathBuf> {
    if explicit.is_empty() || !crate::automation::VALID_CATEGORIES.contains(&explicit) {
        return Err("不支持的指定分类".into());
    }
    let target = dir.join(explicit);
    ensure_category(&target)?;
    Ok(target)
}

fn ensure_category(target: &Path) -> Result<()> {
    if let Err(e) = fs::create_dir(target)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(io(e));
    }
    if !plain_folder(target)? {
        return Err("分类目录不是普通文件夹，请检查或关闭自动分类".into());
    }
    Ok(())
}

pub(crate) fn plain_folder(path: &Path) -> Result<bool> {
    let metadata = fs::symlink_metadata(path).map_err(io)?;
    #[cfg(windows)]
    let linked = metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    #[cfg(unix)]
    let linked = metadata.file_type().is_symlink();
    Ok(metadata.is_dir() && !linked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prose_markdown_and_signed_query() {
        let found = extract_links("链接：[文档](https://EXAMPLE.org/a(2).pdf)；另见 <https://x.test/b?key=a+b%2Fc,2&v=1>。\nHTTPS://example.org/a(2).pdf#note\nhttps://name:secret@example.org/\nftp://example.org").unwrap();
        assert_eq!(
            found.urls,
            [
                "https://example.org/a(2).pdf",
                "https://x.test/b?key=a+b%2Fc,2&v=1"
            ]
        );
        assert_eq!((found.duplicates, found.invalid), (1, 2));
        assert_eq!(
            extract_links("https://example.org/f?sig=a+,;")
                .unwrap()
                .urls[0],
            "https://example.org/f?sig=a+,;"
        );
        assert_eq!(
            extract_links("请看：https://[::1]:8080/test，https://x.test")
                .unwrap()
                .urls
                .len(),
            2
        );
    }
    #[test]
    fn unsupported_or_excessive_paste() {
        assert_eq!(extract_links("ftp://host/video.mp4 magnet:?xt=urn:btih:0011223344556677889900112233445566778899 hls+https://host/a").unwrap().urls.len(),3);
        assert!(extract_links("file:///tmp/a ftp://host opaquehttps://host").is_err());
        assert!(extract_links("https://user:pass@host/").is_err());
        assert!(extract_links(&"a".repeat(2 * 1024 * 1024 + 1)).is_err());
        let list = (0..101)
            .map(|n| format!("https://example.org/{n}"))
            .collect::<Vec<_>>();
        assert!(extract_links(&list.join("\n")).is_err());
        assert_eq!(
            extract_links(&list[..100].join(" ")).unwrap().urls.len(),
            100
        );
    }
    #[test]
    fn fixed_folders_and_legacy_settings() {
        for (file, folder) in [
            ("a.Tar.GZ", "压缩包"),
            ("m.MP4", "视频"),
            ("a.mp3", "音频"),
            ("x.png", "图片"),
            ("a.docx", "文档"),
            ("b.pdf.exe", "软件"),
            ("README", "其他"),
        ] {
            assert_eq!(category(file), folder);
        }
        let old: crate::Settings =
            serde_json::from_str(r#"{"global_kib":128,"concurrent":2,"retries":1,"single":true}"#)
                .unwrap();
        assert_eq!(old.global_kib, 128);
        assert!(old.notify && !old.categorize && !old.reveal);
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("压缩包"), b"untouched").unwrap();
        assert!(category_folder(d.path(), "a.ZIP", "").is_err());
        assert_eq!(fs::read(d.path().join("压缩包")).unwrap(), b"untouched");
    }
}
