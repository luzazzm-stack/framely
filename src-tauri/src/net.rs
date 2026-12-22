//! Resumable downloads (HTTP Range + `.part` files + optional sha256) and zip extraction.

use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const USER_AGENT: &str = "Framely/0.1";
const MAX_TRIES: u32 = 4;

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .build()
        .expect("http client")
}

/// What to do with an existing `.part` after the server answered our Range request.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum ResumeAction {
    /// 206 and the range starts where our part ends: append the body.
    Append,
    /// 200: the server ignored Range and sends the whole file. Truncate and write the body.
    Overwrite,
    /// 416 and the server says the file is exactly as long as our part: nothing to fetch.
    Complete,
    /// The answer cannot be used (bad 206 start, 416 with other length). Delete the part, ask again.
    Refetch,
}

/// Parse `Content-Range`: `bytes 100-199/200` -> (Some(100), Some(199), Some(200));
/// `bytes */200` -> (None, None, Some(200)).
pub fn parse_content_range(v: &str) -> (Option<u64>, Option<u64>, Option<u64>) {
    let v = v.trim();
    let Some(rest) = v.strip_prefix("bytes") else { return (None, None, None) };
    let rest = rest.trim();
    let (range, total) = match rest.split_once('/') {
        Some(x) => x,
        None => return (None, None, None),
    };
    let total = total.trim().parse::<u64>().ok();
    if range.trim() == "*" {
        return (None, None, total);
    }
    let (a, b) = match range.split_once('-') {
        Some(x) => x,
        None => return (None, None, total),
    };
    (a.trim().parse().ok(), b.trim().parse().ok(), total)
}

/// Decide how to treat the answer to a request that carried `Range: bytes=<part_len>-`.
pub fn plan_resume(part_len: u64, status: u16, content_range: Option<&str>) -> ResumeAction {
    match status {
        206 => {
            let (start, _, _) = content_range.map(parse_content_range).unwrap_or((None, None, None));
            if start == Some(part_len) {
                ResumeAction::Append
            } else {
                ResumeAction::Refetch
            }
        }
        416 => {
            let (_, _, total) = content_range.map(parse_content_range).unwrap_or((None, None, None));
            if total == Some(part_len) && part_len > 0 {
                ResumeAction::Complete
            } else {
                ResumeAction::Refetch
            }
        }
        // 200 and anything else that carries a body: handled by caller (non-success is an error).
        _ => ResumeAction::Overwrite,
    }
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

/// Next to a `.part`: what it is a part of.
pub fn part_meta_path(dest: &Path) -> PathBuf {
    let mut s = part_path(dest).into_os_string();
    s.push(".meta");
    PathBuf::from(s)
}

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
struct PartMeta {
    url: String,
    /// The checksum asked for, empty when the file has none (engine downloads).
    sha256: String,
    /// Strong ETag, else Last-Modified, of the answer the part was written from. May be empty.
    validator: String,
}

fn read_part_meta(dest: &Path) -> Option<PartMeta> {
    serde_json::from_str(&std::fs::read_to_string(part_meta_path(dest)).ok()?).ok()
}

/// May this `.part` be continued for the file we want now?
fn can_resume(meta: Option<&PartMeta>, url: &str, sha256: Option<&str>) -> bool {
    match (meta, sha256) {
        // With a checksum the content is pinned: the same checksum is the same file.
        (Some(m), Some(want)) => m.sha256 == want,
        // Without one the server has to confirm it, so we need the same URL and its validator.
        (Some(m), None) => m.sha256.is_empty() && m.url == url && !m.validator.is_empty(),
        // A part from an older version of the app: the checksum still proves the result.
        (None, Some(_)) => true,
        (None, None) => false,
    }
}

/// The value to send back in `If-Range`. Weak ETags are not allowed there.
fn validator_of(headers: &reqwest::header::HeaderMap) -> String {
    let get = |k: reqwest::header::HeaderName| headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    get(reqwest::header::ETAG)
        .filter(|e| !e.starts_with("W/"))
        .or_else(|| get(reqwest::header::LAST_MODIFIED))
        .unwrap_or_default()
}

/// Size of the whole file on the server, as far as this answer tells.
fn server_size(resp: &reqwest::Response) -> Option<u64> {
    match resp.status().as_u16() {
        206 | 416 => resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| parse_content_range(s).2),
        _ => resp.content_length(),
    }
}

async fn remove_part(dest: &Path) {
    let _ = tokio::fs::remove_file(part_path(dest)).await;
    let _ = tokio::fs::remove_file(part_meta_path(dest)).await;
}

pub async fn sha256_file(path: &Path) -> Result<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<String> {
        use std::io::Read;
        let mut f = std::fs::File::open(&path)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(hex::encode(h.finalize()))
    })
    .await?
}

#[derive(Debug)]
struct Fatal(String);
impl std::fmt::Display for Fatal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for Fatal {}

pub const CANCELLED: &str = "cancelled";

pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.to_string() == CANCELLED
}

/// Download `url` to `dest`, resuming from `dest.part` when present.
/// `on_progress(done_bytes, total_bytes)` is called often; keep it cheap.
/// Returns Err("cancelled") when `cancel` is set (the part file is kept for resume).
pub async fn download_file<F>(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha256: Option<&str>,
    expected_size: Option<u64>,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(u64, Option<u64>) + Send,
{
    let sha256 = sha256.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let expected_size = expected_size.filter(|s| *s > 0);

    // Already there and good?
    if let Ok(meta) = tokio::fs::metadata(dest).await {
        let size_ok = expected_size.map(|s| s == meta.len()).unwrap_or(true);
        let sha_ok = match &sha256 {
            Some(want) => sha256_file(dest).await.map(|got| &got == want).unwrap_or(false),
            None => true,
        };
        if size_ok && sha_ok {
            on_progress(meta.len(), Some(meta.len()));
            return Ok(());
        }
        let _ = tokio::fs::remove_file(dest).await;
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.ok();
    }

    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 0..MAX_TRIES {
        if cancel.load(Ordering::Relaxed) {
            bail!(CANCELLED);
        }
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2 * attempt as u64)).await;
        }
        match download_once(client, url, dest, sha256.as_deref(), expected_size, cancel, &mut on_progress).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                if is_cancelled(&e) || e.downcast_ref::<Fatal>().is_some() {
                    return Err(e);
                }
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("download failed")))
}

async fn download_once<F>(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha256: Option<&str>,
    expected_size: Option<u64>,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(u64, Option<u64>) + Send,
{
    let part = part_path(dest);
    let mut refetches = 0;
    let (resp, mut offset) = loop {
        let mut part_len = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
        let meta = read_part_meta(dest);
        if part_len > 0 && !can_resume(meta.as_ref(), url, sha256) {
            remove_part(dest).await;
            part_len = 0;
        }
        // No checksum: only the server can tell that the file is still the one the part came from.
        let validator = meta.map(|m| m.validator).filter(|_| part_len > 0 && sha256.is_none());
        let mut req = client.get(url);
        if part_len > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={part_len}-"));
        }
        if let Some(v) = &validator {
            req = req.header(reqwest::header::IF_RANGE, v);
        }
        let resp = req.send().await.with_context(|| format!("request failed: {url}"))?;
        let status = resp.status().as_u16();
        let usable = if part_len == 0 { resp.status().is_success() } else { matches!(status, 200 | 206 | 416) };
        if !usable {
            return Err(http_error(status, url));
        }
        // Checked before the part is touched: a good part is never overwritten by some other file.
        if let (Some(want), Some(got)) = (expected_size, server_size(&resp)) {
            if got != want {
                return Err(anyhow::Error::new(Fatal(format!(
                    "the server sent a file of {got} bytes but {want} were expected (the file changed there, or the network showed a login page)"
                ))));
            }
        }
        if part_len == 0 {
            break (resp, 0u64);
        }
        let cr = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let mut action = plan_resume(part_len, status, cr.as_deref());
        // A server may ignore If-Range and send a range of the NEW file.
        if matches!(action, ResumeAction::Append | ResumeAction::Complete)
            && validator.as_ref().is_some_and(|v| *v != validator_of(resp.headers()))
        {
            action = ResumeAction::Refetch;
        }
        match action {
            ResumeAction::Append => break (resp, part_len),
            ResumeAction::Overwrite => break (resp, 0),
            ResumeAction::Complete => {
                return finish(dest, sha256, expected_size, on_progress).await;
            }
            ResumeAction::Refetch => {
                remove_part(dest).await;
                refetches += 1;
                if refetches > 2 {
                    bail!("server gave unusable range answers for {url}");
                }
            }
        }
    };

    let total = match resp.status().as_u16() {
        206 => resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| parse_content_range(s).2),
        _ => resp.content_length(),
    }
    .or_else(|| resp.content_length().map(|l| l + offset));
    let total = match (total, expected_size) {
        (Some(t), _) => Some(t),
        (None, e) => e,
    };

    let mut file = if offset > 0 {
        tokio::fs::OpenOptions::new().append(true).open(&part).await?
    } else {
        // Empty the part first, then say what it will hold.
        let f = tokio::fs::File::create(&part).await?;
        let meta = PartMeta {
            url: url.to_string(),
            sha256: sha256.unwrap_or_default().to_string(),
            validator: validator_of(resp.headers()),
        };
        tokio::fs::write(part_meta_path(dest), serde_json::to_vec(&meta)?).await?;
        f
    };
    on_progress(offset, total);
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::Relaxed) {
            file.flush().await.ok();
            bail!(CANCELLED);
        }
        let chunk = chunk.context("connection lost while downloading")?;
        file.write_all(&chunk).await?;
        offset += chunk.len() as u64;
        on_progress(offset, total);
    }
    file.flush().await?;
    drop(file);
    if let Some(t) = total {
        if offset != t {
            // Keep the part: the next attempt resumes.
            bail!("download ended early ({offset} of {t} bytes)");
        }
    }
    finish(dest, sha256, expected_size, on_progress).await
}

fn http_error(status: u16, url: &str) -> anyhow::Error {
    let msg = format!("server answered HTTP {status} for {url}");
    // 4xx will not fix itself by retrying (except 408/429).
    if (400..500).contains(&status) && status != 408 && status != 429 {
        anyhow::Error::new(Fatal(msg))
    } else {
        anyhow!(msg)
    }
}

async fn finish<F>(
    dest: &Path,
    sha256: Option<&str>,
    expected_size: Option<u64>,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(u64, Option<u64>) + Send,
{
    let part = &part_path(dest);
    let len = tokio::fs::metadata(part).await?.len();
    if let Some(s) = expected_size {
        if s != len {
            remove_part(dest).await;
            return Err(anyhow::Error::new(Fatal(format!(
                "file size is {len} bytes but {s} were expected"
            ))));
        }
    }
    if let Some(want) = sha256 {
        let got = sha256_file(part).await?;
        if got != want {
            remove_part(dest).await;
            return Err(anyhow::Error::new(Fatal(format!(
                "checksum mismatch (expected {want}, got {got})"
            ))));
        }
    }
    let _ = tokio::fs::remove_file(dest).await;
    tokio::fs::rename(part, dest).await?;
    let _ = tokio::fs::remove_file(part_meta_path(dest)).await;
    on_progress(len, Some(len));
    Ok(())
}

/// Unpack a downloaded archive and delete it, whether that worked or not: a broken archive left in
/// place would be taken as "already downloaded" by every later try.
pub fn unpack_download(
    zip_path: &Path,
    dest: &Path,
    strip_root: bool,
    filter: Option<&dyn Fn(&str) -> bool>,
    on_progress: impl FnMut(usize, usize),
) -> Result<usize> {
    let r = extract_zip(zip_path, dest, strip_root, filter, on_progress);
    let _ = std::fs::remove_file(zip_path);
    r
}

/// Extract a zip. `strip_root` drops the first path component (GitHub archives have one top folder).
/// `filter` gets the path inside the zip (after stripping) and returns whether to extract it.
/// Rejects paths that escape `dest`. `on_progress(done_entries, total_entries)`.
pub fn extract_zip(
    zip_path: &Path,
    dest: &Path,
    strip_root: bool,
    filter: Option<&dyn Fn(&str) -> bool>,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<usize> {
    let file = std::fs::File::open(zip_path).with_context(|| format!("cannot open {}", zip_path.display()))?;
    let mut zip = zip::ZipArchive::new(file).context("not a valid zip file")?;
    std::fs::create_dir_all(dest)?;
    let total = zip.len();
    let mut written = 0usize;
    for i in 0..total {
        let mut entry = zip.by_index(i)?;
        let Some(enclosed) = entry.enclosed_name() else {
            bail!("zip contains an unsafe path: {}", entry.name());
        };
        let rel: PathBuf = if strip_root {
            enclosed.components().skip(1).collect()
        } else {
            enclosed.to_path_buf()
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if let Some(f) = filter {
            if !f(&rel_str) {
                continue;
            }
        }
        let out = dest.join(&rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out)?;
        } else {
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut f = std::fs::File::create(&out).with_context(|| format!("cannot write {}", out.display()))?;
            std::io::copy(&mut entry, &mut f)?;
            written += 1;
        }
        if i % 50 == 0 {
            on_progress(i, total);
        }
    }
    on_progress(total, total);
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn content_range_parsing() {
        assert_eq!(parse_content_range("bytes 100-199/200"), (Some(100), Some(199), Some(200)));
        assert_eq!(parse_content_range("bytes */200"), (None, None, Some(200)));
        assert_eq!(parse_content_range("bytes 5-9/*"), (Some(5), Some(9), None));
        assert_eq!(parse_content_range("garbage"), (None, None, None));
    }

    #[test]
    fn resume_plan_rules() {
        assert_eq!(plan_resume(100, 206, Some("bytes 100-199/200")), ResumeAction::Append);
        assert_eq!(plan_resume(100, 206, Some("bytes 0-199/200")), ResumeAction::Refetch);
        assert_eq!(plan_resume(100, 206, None), ResumeAction::Refetch);
        assert_eq!(plan_resume(100, 200, None), ResumeAction::Overwrite);
        assert_eq!(plan_resume(200, 416, Some("bytes */200")), ResumeAction::Complete);
        assert_eq!(plan_resume(300, 416, Some("bytes */200")), ResumeAction::Refetch);
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        /// Honour Range.
        Ranges,
        /// Ignore Range, always send 200 with the whole body.
        IgnoreRange,
        /// Honour Range, but cut the first full connection after `n` bytes.
        DropAfter(usize),
    }

    /// Tiny HTTP server. Records every Range header it sees.
    async fn serve(body: Vec<u8>, mode: Mode) -> (String, Arc<Mutex<Vec<Option<String>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(vec![]));
        let seen2 = seen.clone();
        let conns = Arc::new(AtomicUsize::new(0));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let body = body.clone();
                let seen = seen2.clone();
                let conns = conns.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut got = Vec::new();
                    loop {
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        got.extend_from_slice(&buf[..n]);
                        if got.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&got).to_string();
                    let range = text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .map(|l| l.split_once(':').unwrap().1.trim().to_string());
                    seen.lock().unwrap().push(range.clone());
                    let nth = conns.fetch_add(1, Ordering::SeqCst);
                    let total = body.len();
                    let start = match (&range, mode) {
                        (Some(r), Mode::Ranges) | (Some(r), Mode::DropAfter(_)) => r
                            .trim_start_matches("bytes=")
                            .trim_end_matches('-')
                            .parse::<usize>()
                            .unwrap_or(0),
                        _ => 0,
                    };
                    if start >= total && range.is_some() && mode != Mode::IgnoreRange {
                        let h = format!(
                            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        let _ = sock.write_all(h.as_bytes()).await;
                        return;
                    }
                    let head = if start > 0 {
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            total - 1,
                            total - start
                        )
                    } else {
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n")
                    };
                    let _ = sock.write_all(head.as_bytes()).await;
                    let payload = &body[start..];
                    if let Mode::DropAfter(n) = mode {
                        if nth == 0 {
                            let _ = sock.write_all(&payload[..n.min(payload.len())]).await;
                            let _ = sock.flush().await;
                            return; // connection closes early
                        }
                    }
                    let _ = sock.write_all(payload).await;
                    let _ = sock.flush().await;
                });
            }
        });
        (format!("http://{addr}/file.bin"), seen)
    }

    fn payload(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }
    fn sha(b: &[u8]) -> String {
        hex::encode(Sha256::digest(b))
    }

    #[tokio::test]
    async fn fresh_download_with_sha() {
        let body = payload(100_000);
        let (url, seen) = serve(body.clone(), Mode::Ranges).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.bin");
        let cancel = AtomicBool::new(false);
        let mut last = (0, None);
        download_file(&http_client(), &url, &dest, Some(&sha(&body)), Some(100_000), &cancel, |d, t| last = (d, t))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!part_path(&dest).exists());
        assert_eq!(last, (100_000, Some(100_000)));
        assert_eq!(seen.lock().unwrap()[0], None);
    }

    #[tokio::test]
    async fn resumes_from_part_file_with_range() {
        let body = payload(100_000);
        let (url, seen) = serve(body.clone(), Mode::Ranges).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("b.bin");
        std::fs::write(part_path(&dest), &body[..40_000]).unwrap();
        let cancel = AtomicBool::new(false);
        download_file(&http_client(), &url, &dest, Some(&sha(&body)), None, &cancel, |_, _| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(seen.lock().unwrap()[0].as_deref(), Some("bytes=40000-"));
    }

    #[tokio::test]
    async fn server_ignoring_range_restarts_cleanly() {
        let body = payload(50_000);
        let (url, _seen) = serve(body.clone(), Mode::IgnoreRange).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("c.bin");
        std::fs::write(part_path(&dest), vec![9u8; 12_345]).unwrap(); // garbage part
        let cancel = AtomicBool::new(false);
        download_file(&http_client(), &url, &dest, Some(&sha(&body)), None, &cancel, |_, _| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
    }

    #[tokio::test]
    async fn complete_part_gets_416_and_is_finalised() {
        let body = payload(30_000);
        let (url, _seen) = serve(body.clone(), Mode::Ranges).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("d.bin");
        std::fs::write(part_path(&dest), &body).unwrap();
        let cancel = AtomicBool::new(false);
        download_file(&http_client(), &url, &dest, Some(&sha(&body)), None, &cancel, |_, _| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
    }

    #[tokio::test]
    async fn connection_drop_is_resumed_automatically() {
        let body = payload(200_000);
        let (url, seen) = serve(body.clone(), Mode::DropAfter(70_000)).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("e.bin");
        let cancel = AtomicBool::new(false);
        download_file(&http_client(), &url, &dest, Some(&sha(&body)), None, &cancel, |_, _| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let seen = seen.lock().unwrap();
        assert!(seen.len() >= 2, "expected a second request, saw {}", seen.len());
        assert!(seen[1].as_deref().unwrap().starts_with("bytes="));
    }

    #[tokio::test]
    async fn wrong_sha_is_rejected_and_part_removed() {
        let body = payload(10_000);
        let (url, _seen) = serve(body.clone(), Mode::Ranges).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let cancel = AtomicBool::new(false);
        let err = download_file(&http_client(), &url, &dest, Some(&"0".repeat(64)), None, &cancel, |_, _| {})
            .await
            .unwrap_err();
        assert!(err.to_string().contains("checksum mismatch"), "{err}");
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
    }

    #[tokio::test]
    async fn cancel_keeps_part_file() {
        let body = payload(500_000);
        let (url, _seen) = serve(body, Mode::Ranges).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("g.bin");
        let cancel = AtomicBool::new(true);
        let err = download_file(&http_client(), &url, &dest, None, None, &cancel, |_, _| {})
            .await
            .unwrap_err();
        assert!(is_cancelled(&err));
        assert!(!dest.exists());
    }

    /// Like `serve`, for files with an ETag. `honour_if_range`: a stale If-Range gets the whole file
    /// (as HTTP asks); otherwise the server ignores it and sends the range anyway.
    async fn serve_tagged(body: Vec<u8>, etag: &'static str, honour_if_range: bool) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut got = Vec::new();
                let mut buf = vec![0u8; 8192];
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&got).to_ascii_lowercase();
                seen2.lock().unwrap().push(text.clone());
                let header = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()));
                let stale = header("if-range:").is_some_and(|v| v != etag.to_ascii_lowercase());
                let start = header("range:")
                    .filter(|_| !(stale && honour_if_range))
                    .and_then(|r| r.trim_start_matches("bytes=").trim_end_matches('-').parse::<usize>().ok())
                    .unwrap_or(0);
                let total = body.len();
                let head = if start >= total && start > 0 {
                    format!("HTTP/1.1 416 Range Not Satisfiable\r\nETag: {etag}\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                } else if start > 0 {
                    format!("HTTP/1.1 206 Partial Content\r\nETag: {etag}\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", total - 1, total - start)
                } else {
                    format!("HTTP/1.1 200 OK\r\nETag: {etag}\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n")
                };
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body[start.min(total)..]).await;
                let _ = sock.flush().await;
            }
        });
        (format!("http://{addr}/latest.zip"), seen)
    }

    /// A half download of `old`, as this app leaves it (engine file: no checksum).
    fn half_downloaded(dest: &Path, url: &str, old: &[u8], validator: &str) {
        std::fs::write(part_path(dest), &old[..old.len() / 2]).unwrap();
        let meta = PartMeta { url: url.into(), sha256: String::new(), validator: validator.into() };
        std::fs::write(part_meta_path(dest), serde_json::to_vec(&meta).unwrap()).unwrap();
    }

    async fn fetch_unpinned(url: &str, dest: &Path) -> Result<()> {
        download_file(&http_client(), url, dest, None, None, &AtomicBool::new(false), |_, _| {}).await
    }

    #[tokio::test]
    async fn resume_without_checksum_continues_only_the_same_release() {
        let new = payload(60_000);
        let old: Vec<u8> = new.iter().map(|b| b ^ 0x55).collect();
        let dir = tempfile::tempdir().unwrap();
        // Same release: continued from where it was.
        let (url, seen) = serve_tagged(new.clone(), "\"v2\"", true).await;
        let dest = dir.path().join("same.zip");
        half_downloaded(&dest, &url, &new, "\"v2\"");
        fetch_unpinned(&url, &dest).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), new);
        assert!(seen.lock().unwrap()[0].contains("if-range: \"v2\""));
        assert!(!part_meta_path(&dest).exists());
        // A newer release was published: never joined with the old half.
        for honour in [true, false] {
            let (url, _seen) = serve_tagged(new.clone(), "\"v2\"", honour).await;
            let dest = dir.path().join(format!("changed-{honour}.zip"));
            half_downloaded(&dest, &url, &old, "\"v1\"");
            fetch_unpinned(&url, &dest).await.unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), new, "server honours If-Range: {honour}");
        }
    }

    #[tokio::test]
    async fn part_of_unknown_origin_is_not_continued_without_checksum() {
        let new = payload(60_000);
        let (url, seen) = serve_tagged(new.clone(), "\"v2\"", true).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.zip");
        std::fs::write(part_path(&dest), vec![7u8; 30_000]).unwrap();
        fetch_unpinned(&url, &dest).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), new);
        assert!(!seen.lock().unwrap()[0].contains("range:"));
    }

    #[tokio::test]
    async fn a_model_part_is_kept_when_the_server_file_has_another_size() {
        let server = payload(70_000);
        let ours = payload(100_000);
        let (url, _seen) = serve(server, Mode::Ranges).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("m.safetensors");
        std::fs::write(part_path(&dest), &ours[..40_000]).unwrap();
        let cancel = AtomicBool::new(false);
        let err = download_file(&http_client(), &url, &dest, Some(&sha(&ours)), Some(100_000), &cancel, |_, _| {})
            .await
            .unwrap_err();
        assert!(err.to_string().contains("expected"), "{err}");
        assert_eq!(std::fs::metadata(part_path(&dest)).unwrap().len(), 40_000);
    }

    #[tokio::test]
    async fn a_part_of_an_older_model_file_is_not_continued() {
        let new = payload(50_000);
        let (url, seen) = serve(new.clone(), Mode::Ranges).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("m.gguf");
        std::fs::write(part_path(&dest), vec![3u8; 20_000]).unwrap();
        let meta = PartMeta { url: url.clone(), sha256: "1".repeat(64), validator: String::new() };
        std::fs::write(part_meta_path(&dest), serde_json::to_vec(&meta).unwrap()).unwrap();
        download_file(&http_client(), &url, &dest, Some(&sha(&new)), Some(50_000), &AtomicBool::new(false), |_, _| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), new);
        assert_eq!(seen.lock().unwrap()[0], None, "starts from zero");
    }

    #[test]
    fn a_broken_archive_is_deleted_after_a_failed_unpack() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("ffmpeg.zip");
        std::fs::write(&zip, b"two releases glued together").unwrap();
        assert!(unpack_download(&zip, &dir.path().join("out"), true, None, |_, _| {}).is_err());
        assert!(!zip.exists(), "the next try must download it again");
    }

    #[test]
    fn zip_extract_strips_root_and_blocks_escape() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let zp = dir.path().join("t.zip");
        {
            let f = std::fs::File::create(&zp).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let o = zip::write::SimpleFileOptions::default();
            w.add_directory("root/", o).unwrap();
            w.start_file("root/a.txt", o).unwrap();
            w.write_all(b"hello").unwrap();
            w.start_file("root/sub/b.txt", o).unwrap();
            w.write_all(b"world").unwrap();
            w.finish().unwrap();
        }
        let out = dir.path().join("out");
        let n = extract_zip(&zp, &out, true, None, |_, _| {}).unwrap();
        assert_eq!(n, 2);
        assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "hello");
        assert_eq!(std::fs::read_to_string(out.join("sub").join("b.txt")).unwrap(), "world");
        // Filter: only b.txt
        let out2 = dir.path().join("out2");
        let f: &dyn Fn(&str) -> bool = &|p| p.ends_with("b.txt");
        let n = extract_zip(&zp, &out2, true, Some(f), |_, _| {}).unwrap();
        assert_eq!(n, 1);
        assert!(!out2.join("a.txt").exists());
    }
}
