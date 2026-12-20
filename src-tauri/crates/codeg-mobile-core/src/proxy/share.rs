//! A file the page hands the app (`share-file`, `save-file`): the WebView
//! cannot download (`a[download]`, blob and data URLs go nowhere), so the
//! page posts the bytes and the app offers them to the system's share sheet
//! or save dialog. The body is written to a file of its own in the app's
//! cache as it arrives, never held in memory.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use http_body_util::BodyDataStream;
use hyper::body::Incoming;
use tokio::io::AsyncWriteExt;

/// The largest file the page can hand over. Far beyond what Codeg's pages
/// make (images, exports, logs), and still something a phone's cache holds.
pub(super) const MAX_SHARE_BYTES: u64 = 200 * 1024 * 1024;
/// A file name longer than this is cut (keeping its extension).
const MAX_NAME_CHARS: usize = 120;
const MAX_EXTENSION_CHARS: usize = 16;
/// Files shared longer ago than this are deleted when the next one comes:
/// the app that took one has read it by then (Android hands out a link to
/// the file, read whenever that app gets to it).
const KEEP_SHARED_FOR: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, thiserror::Error)]
pub(super) enum ReceiveError {
    #[error("the file is larger than {MAX_SHARE_BYTES} bytes")]
    TooLarge,
    #[error("reading the file from the page: {0}")]
    Body(String),
    #[error("writing the file: {0}")]
    Io(#[from] std::io::Error),
}

/// A plain file name from what the page asked for: no directories, no
/// characters a file system or a receiving app may refuse, not hidden.
pub(super) fn file_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = last
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        return "file".to_string();
    }
    if trimmed.chars().count() <= MAX_NAME_CHARS {
        return trimmed.to_string();
    }
    let (stem, extension) = match trimmed.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.chars().count() <= MAX_EXTENSION_CHARS => {
            (stem, Some(ext))
        }
        _ => (trimmed, None),
    };
    let room = MAX_NAME_CHARS - extension.map_or(0, |ext| ext.chars().count() + 1);
    let stem: String = stem.chars().take(room).collect();
    match extension {
        Some(ext) => format!("{}.{ext}", stem.trim_end()),
        None => stem,
    }
}

/// `type/subtype` from what the page said the file is (parameters dropped:
/// Android matches share targets on the bare type), or a generic one.
pub(super) fn mime_type(raw: &str) -> String {
    let bare = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    match bare.split_once('/') {
        Some((kind, sub)) if bare.len() <= 127 && token(kind) && token(sub) => bare,
        _ => "application/octet-stream".to_string(),
    }
}

/// Writes the request body to `<dir>/<random>/<name>`; returns the file.
/// Deletes what is left of earlier shares first.
pub(super) async fn receive(
    dir: &Path,
    name: &str,
    body: Incoming,
    limit: u64,
) -> Result<PathBuf, ReceiveError> {
    sweep(dir).await;
    let own = dir.join(super::random_hex(8));
    tokio::fs::create_dir_all(&own).await?;
    let path = own.join(name);
    match write(&path, body, limit).await {
        Ok(()) => Ok(path),
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(&own).await;
            Err(err)
        }
    }
}

async fn write(path: &Path, body: Incoming, limit: u64) -> Result<(), ReceiveError> {
    let mut file = tokio::fs::File::create(path).await?;
    let mut written: u64 = 0;
    let mut stream = BodyDataStream::new(body);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| ReceiveError::Body(err.to_string()))?;
        written += chunk.len() as u64;
        if written > limit {
            return Err(ReceiveError::TooLarge);
        }
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    Ok(())
}

/// Deletes a shared file's directory once the app is done with it.
pub(super) async fn discard(path: &Path) {
    if let Some(own) = path.parent() {
        let _ = tokio::fs::remove_dir_all(own).await;
    }
}

/// Deletes the directories of files shared long enough ago.
async fn sweep(dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    let now = SystemTime::now();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let old = entry
            .metadata()
            .await
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > KEEP_SHARED_FOR);
        if old {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_stay_plain() {
        assert_eq!(file_name("report.pdf"), "report.pdf");
        assert_eq!(file_name("../../etc/passwd"), "passwd");
        assert_eq!(file_name("C:\\Users\\a\\b.txt"), "b.txt");
        assert_eq!(file_name("a<b>:c?.png"), "a_b__c_.png");
        assert_eq!(file_name(".hidden"), "hidden");
        assert_eq!(file_name("tab\there.txt"), "tab_here.txt");
        assert_eq!(file_name(""), "file");
        assert_eq!(file_name(".."), "file");
        assert_eq!(file_name("/"), "file");
        assert_eq!(file_name("图表 1.png"), "图表 1.png");
    }

    #[test]
    fn long_names_keep_their_extension() {
        let long = format!("{}.png", "a".repeat(300));
        let name = file_name(&long);
        assert_eq!(name.chars().count(), MAX_NAME_CHARS);
        assert!(name.ends_with(".png"));
        let no_ext = "b".repeat(300);
        assert_eq!(file_name(&no_ext).chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn mime_types_are_bare_and_plain() {
        assert_eq!(mime_type("image/png"), "image/png");
        assert_eq!(mime_type("Image/SVG+XML; charset=utf-8"), "image/svg+xml");
        assert_eq!(mime_type("text/plain;charset=utf-8"), "text/plain");
        for bad in [
            "",
            "png",
            "image/",
            "/png",
            "a/b/c",
            "text/pl ain",
            "x/\"y\"",
        ] {
            assert_eq!(mime_type(bad), "application/octet-stream", "{bad}");
        }
    }
}
