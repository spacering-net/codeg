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
/// What the files kept for the apps they went to may take together: the
/// oldest go to make room for a new one.
pub(super) const MAX_SHARE_DIR_BYTES: u64 = 500 * 1024 * 1024;
/// A file name longer than this is cut (keeping its extension).
const MAX_NAME_CHARS: usize = 120;
const MAX_EXTENSION_CHARS: usize = 16;
/// Files shared longer ago than this are deleted when the next one comes
/// and when the app returns to the foreground: the app that took one has
/// read it by then (Android hands out a link to the file, read whenever
/// that app gets to it).
const KEEP_SHARED_FOR: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, thiserror::Error)]
pub(super) enum ReceiveError {
    #[error("the file is larger than the app has room for")]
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
/// Deletes what is left of earlier shares first, then as many of the
/// oldest as a file of `declared` bytes (the request's length; `limit`
/// when it has none) needs to fit in `total`. A file that does not fit is
/// refused. One call at a time for a directory (the caller's lock): what
/// the others are writing is not counted, and could be deleted. `open`:
/// the directories of files a sheet or dialog still has open, which stay.
pub(super) async fn receive(
    dir: &Path,
    name: &str,
    body: Incoming,
    declared: Option<u64>,
    limit: u64,
    total: u64,
    open: &[PathBuf],
) -> Result<PathBuf, ReceiveError> {
    let room = make_room(dir, declared.unwrap_or(limit), total, open)
        .await
        .min(limit);
    if declared.is_some_and(|len| len > room) {
        return Err(ReceiveError::TooLarge);
    }
    let own = dir.join(super::random_hex(8));
    tokio::fs::create_dir_all(&own).await?;
    let path = own.join(name);
    match write(&path, body, room).await {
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

/// A file kept in the directory: its own directory, its size, and when it
/// was written.
struct Kept {
    path: PathBuf,
    bytes: u64,
    written: SystemTime,
}

/// What the directory holds, oldest first.
async fn kept(dir: &Path) -> Vec<Kept> {
    let mut kept = Vec::new();
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return kept;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        let mut item = Kept {
            path: entry.path(),
            bytes: 0,
            written: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        };
        if meta.is_dir() {
            // The file's own times: a directory's change with what is in it.
            if let Ok(mut files) = tokio::fs::read_dir(&item.path).await {
                while let Ok(Some(file)) = files.next_entry().await {
                    if let Ok(meta) = file.metadata().await {
                        item.bytes += meta.len();
                        if let Ok(written) = meta.modified() {
                            item.written = written;
                        }
                    }
                }
            }
        } else {
            item.bytes = meta.len();
        }
        kept.push(item);
    }
    kept.sort_by_key(|item| item.written);
    kept
}

async fn remove(path: &Path) {
    if tokio::fs::remove_dir_all(path).await.is_err() {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// Deletes the files shared long enough ago, but for those still `open`
/// (their directories): a save dialog reads its file only once the person
/// has chosen where, however long that takes.
pub(super) async fn sweep(dir: &Path, open: &[PathBuf]) {
    let now = SystemTime::now();
    for item in kept(dir).await {
        let old = now
            .duration_since(item.written)
            .is_ok_and(|age| age > KEEP_SHARED_FOR);
        if old && !open.contains(&item.path) {
            remove(&item.path).await;
        }
    }
}

/// Sweeps, then deletes the oldest files (not those still `open`) until
/// `needed` more bytes fit in `total`. Returns the room there is then.
async fn make_room(dir: &Path, needed: u64, total: u64, open: &[PathBuf]) -> u64 {
    sweep(dir, open).await;
    let kept = kept(dir).await;
    let mut used: u64 = kept.iter().map(|item| item.bytes).sum();
    for item in kept.iter().filter(|item| !open.contains(&item.path)) {
        if used.saturating_add(needed) <= total {
            break;
        }
        remove(&item.path).await;
        used -= item.bytes;
    }
    total.saturating_sub(used)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file kept in `dir` as `receive` leaves it, written `ago`.
    fn keep(dir: &Path, name: &str, bytes: usize, ago: Duration) -> PathBuf {
        let own = dir.join(name);
        std::fs::create_dir_all(&own).unwrap();
        let path = own.join("file.bin");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(bytes as u64).unwrap();
        file.set_modified(SystemTime::now() - ago).unwrap();
        own
    }

    #[tokio::test]
    async fn the_oldest_files_make_room_for_a_new_one() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let minute = Duration::from_secs(60);
        let a = keep(dir, "a", 100, minute * 3);
        let b = keep(dir, "b", 100, minute * 2);
        let c = keep(dir, "c", 100, minute);
        // Fits as it is.
        assert_eq!(make_room(dir, 50, 350, &[]).await, 50);
        assert!(a.exists());
        // The oldest goes.
        assert_eq!(make_room(dir, 120, 350, &[]).await, 150);
        assert!(!a.exists() && b.exists() && c.exists());
        // All go, and the room is still short of it.
        assert_eq!(make_room(dir, 400, 350, &[]).await, 350);
        assert!(!b.exists() && !c.exists());
    }

    #[tokio::test]
    async fn files_shared_long_ago_go() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let old = keep(dir, "old", 10, KEEP_SHARED_FOR + Duration::from_secs(60));
        let new = keep(dir, "new", 10, Duration::from_secs(60));
        sweep(dir, &[]).await;
        assert!(!old.exists());
        assert!(new.exists());
        // No directory yet is nothing to do.
        sweep(&dir.join("missing"), &[]).await;
        assert_eq!(make_room(&dir.join("missing"), 10, 20, &[]).await, 20);
    }

    #[tokio::test]
    async fn a_file_still_open_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let hour = KEEP_SHARED_FOR + Duration::from_secs(60);
        let open = keep(dir, "open", 100, hour);
        let other = keep(dir, "other", 100, Duration::from_secs(60));
        let still_open = [open.clone()];
        sweep(dir, &still_open).await;
        assert!(open.exists());
        // Making room passes it over, and counts what it takes.
        assert_eq!(make_room(dir, 150, 250, &still_open).await, 150);
        assert!(open.exists() && !other.exists());
        // Closed, it goes like any other.
        sweep(dir, &[]).await;
        assert!(!open.exists());
    }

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
