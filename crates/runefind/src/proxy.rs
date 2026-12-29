//! Loopback HTTP stream proxy, header pre-warmer and offline downloader.
//!
//! `libmpv` always opens `http://127.0.0.1:<port>/proxy/stream/<item_id>`. Bytes come from:
//! 1. a completed offline download, which works with no server at all;
//! 2. the pre-warmed head (MKV headers, embedded ASS fonts) and tail (MKV Cues), with any gap
//!    between them filled from Jellyfin once it proves it still has the same file;
//! 3. Jellyfin directly.
//!
//! Jellyfin credentials travel only in a request header. URLs are stripped from every transport
//! error, so no credential can reach the database, the event stream, logs or the player.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::body::{Body, Bytes};
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc;

use runefin_core::models::{DownloadJob, MediaItem};
use runefin_core::{JellyfinClient, sanitize_url_secrets};

use crate::AppState;

const MIB: u64 = 1024 * 1024;
const TAIL_PREWARM_BYTES: u64 = 512 * 1024;
/// Largest head any configuration can ask for.
const MAX_HEAD_MIB: u32 = 96;
const PREWARM_CACHE_CAP: u64 = 512 * MIB;
/// Allowance for one manifest when reserving cache space.
const MANIFEST_BYTES: u64 = 4096;
/// How long a cached head is trusted before asking Jellyfin whether the file changed.
const REVALIDATE_AFTER_MS: i64 = 5 * 60 * 1000;
/// A pre-warm that queued longer than this is stale speculation.
const PREWARM_QUEUE_WAIT: Duration = Duration::from_secs(30);
const PREWARM_TIMEOUT: Duration = Duration::from_secs(120);
/// Ask Jellyfin for the bytes after the cached head once this little of it is left to send.
const GAP_LEAD_BYTES: u64 = 4 * MIB;
const CHUNK_BYTES: usize = 256 * 1024;
const RECONNECT_DELAYS_MS: [u64; 5] = [250, 500, 1000, 2000, 4000];

fn sanitize_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Only the startup owner runs this, before workers can claim jobs.
pub fn recover(state: &AppState) -> Result<()> {
    if let Err(e) = make_room(&state.prewarm_dir, PREWARM_CACHE_CAP, 0) {
        tracing::warn!(error = %e, "could not trim prewarm cache");
    }
    let db = state.db.lock().map_err(|_| anyhow!("db lock"))?;
    for mut job in db.list_downloads()? {
        match job.status.as_str() {
            "queued" | "downloading" | "failed" if valid_id(&job.item_id) => {
                let item = db.get_item(&job.item_id)?;
                let source = Source::new(&job.item_id, item.as_ref());
                let part = partial_path(state, &job.item_id);
                let resume = resume_point(&part, &source);
                if job.status == "failed" && resume.is_none() {
                    continue;
                }
                if resume.is_none()
                    && let Err(error) = remove_partials(&state.offline_dir, &job.item_id)
                {
                    tracing::warn!(%error, "could not clean invalid download");
                }
                job.status = "queued".into();
                job.error = None;
                (job.bytes_downloaded, job.total_bytes) = resume
                    .map(|(len, meta)| (len, meta.total))
                    .unwrap_or_default();
            }
            "completed" if intact_download(&job).is_none() => {
                job.status = "failed".into();
                job.error = Some("download missing or incomplete; retry to repair".into());
                job.updated_at = chrono::Utc::now().to_rfc3339();
            }
            _ => continue,
        }
        db.upsert_download(&job)?;
    }
    Ok(())
}

/// Claim the recovered queue before accepting API requests. Transfers run in the
/// same bounded background workers as interactive downloads.
pub fn resume_queued(state: &Arc<AppState>) -> Result<()> {
    let jobs = state
        .db
        .lock()
        .map_err(|_| anyhow!("db lock"))?
        .list_downloads()?;
    for mut job in jobs.into_iter().rev().filter(|j| j.status == "queued") {
        if let Err(e) = spawn_download(state.clone(), job.item_id.clone())
            && !e.is::<DownloadBusy>()
        {
            job.status = "failed".into();
            job.error = Some(sanitize_url_secrets(&e.to_string()));
            save_job(state, &mut job)?;
        }
    }
    Ok(())
}

/// Deletes its file on drop unless disarmed, so errors, panics and cancellation leave nothing.
struct TempFile(Option<PathBuf>);

impl TempFile {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

// ---- Upstream ----

/// What to ask Jellyfin for when playing an item.
#[derive(Clone, Debug)]
struct Source {
    item_id: String,
    media_source_id: String,
    container: Option<String>,
}

impl Source {
    fn new(item_id: &str, item: Option<&MediaItem>) -> Self {
        Self {
            item_id: item_id.to_string(),
            media_source_id: item
                .and_then(|i| i.media_source_id.clone())
                .unwrap_or_else(|| item_id.to_string()),
            container: item.and_then(|i| i.container.clone()),
        }
    }

    async fn send(
        &self,
        jf: &JellyfinClient,
        head: bool,
        range: Option<String>,
    ) -> Result<reqwest::Response> {
        let mut req = jf.stream_request(
            &self.item_id,
            &self.media_source_id,
            self.container.as_deref(),
            head,
        )?;
        if let Some(range) = range {
            req = req.header(header::RANGE, range);
        }
        req.send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Jellyfin stream request failed")
    }

    async fn head(&self, jf: &JellyfinClient) -> Result<Representation> {
        let resp = self.send(jf, true, None).await?;
        ensure!(
            resp.status() == StatusCode::OK,
            "Jellyfin returned {}",
            resp.status()
        );
        Ok(Representation {
            total: content_length(resp.headers()).context("Jellyfin did not report a length")?,
            content_type: content_type(resp.headers()),
            validator: validator(resp.headers()),
        })
    }

    /// Requests `[start, end)` and accepts only exactly those bytes of the expected file.
    async fn range(
        &self,
        jf: &JellyfinClient,
        start: u64,
        end: u64,
        total: u64,
        expected_validator: Option<&str>,
    ) -> Result<reqwest::Response> {
        let last = end - 1;
        let resp = self
            .send(jf, false, Some(format!("bytes={start}-{last}")))
            .await?;
        let status = resp.status();
        if !matches!(
            status,
            StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE
        ) {
            bail!("Jellyfin returned {status}");
        }
        let same = status == StatusCode::PARTIAL_CONTENT
            && content_range(resp.headers()) == Some((start, last, total))
            && content_length(resp.headers()).is_none_or(|len| len == end - start)
            && expected_validator.is_none_or(|v| validator(resp.headers()).as_deref() == Some(v));
        if !same {
            return Err(SourceChanged.into());
        }
        Ok(resp)
    }
}

struct Representation {
    total: u64,
    content_type: String,
    validator: Option<String>,
}

/// Jellyfin answered, but not with the bytes the cache was built from.
#[derive(Debug)]
struct SourceChanged;

impl std::fmt::Display for SourceChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Jellyfin returned a different file or range than requested")
    }
}

impl std::error::Error for SourceChanged {}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok().map(str::trim)
}

/// Read from the header because reqwest reports the empty body of a HEAD response.
fn content_length(headers: &HeaderMap) -> Option<u64> {
    header_str(headers, header::CONTENT_LENGTH)?.parse().ok()
}

fn content_type(headers: &HeaderMap) -> String {
    header_str(headers, header::CONTENT_TYPE)
        .unwrap_or("video/x-matroska")
        .to_string()
}

/// Identifies one version of a file: a strong ETag, else Last-Modified.
fn validator(headers: &HeaderMap) -> Option<String> {
    if let Some(etag) = header_str(headers, header::ETAG)
        && etag.starts_with('"')
    {
        return Some(format!("etag {etag}"));
    }
    header_str(headers, header::LAST_MODIFIED)
        .filter(|v| !v.is_empty())
        .map(|v| format!("modified {v}"))
}

/// Parses `bytes first-last/total`.
fn content_range(headers: &HeaderMap) -> Option<(u64, u64, u64)> {
    let value = header_str(headers, header::CONTENT_RANGE)?.strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    let parsed = (first.parse().ok()?, last.parse().ok()?, total.parse().ok()?);
    (parsed.0 <= parsed.1 && parsed.1 < parsed.2).then_some(parsed)
}

// ---- Pre-warm cache ----

/// Manifest for `<id>.<generation>.head` and `.tail`. It is renamed into place last, and data
/// files are never modified once it refers to them.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct PrewarmMeta {
    generation: String,
    media_source_id: String,
    validator: String,
    validated_ms: i64,
    total_len: u64,
    content_type: String,
    head_len: u64,
    tail_start: u64,
    tail_len: u64,
}

fn meta_path(dir: &Path, item_id: &str) -> PathBuf {
    dir.join(format!("{}.json", sanitize_id(item_id)))
}

/// Data files belonging to a manifest at `meta_path`.
fn data_paths(meta_path: &Path, generation: &str) -> (PathBuf, PathBuf) {
    let generation = sanitize_id(generation);
    (
        meta_path.with_extension(format!("{generation}.head")),
        meta_path.with_extension(format!("{generation}.tail")),
    )
}

struct Cached {
    meta: PrewarmMeta,
    path: PathBuf,
    head: File,
    tail: Option<File>,
}

/// Opens a consistent cached generation. The handles stay readable if it is evicted meanwhile.
async fn open_cached(dir: &Path, source: &Source) -> Option<Cached> {
    let path = meta_path(dir, &source.item_id);
    let meta: PrewarmMeta = serde_json::from_slice(&tokio::fs::read(&path).await.ok()?).ok()?;
    let layout_ok = meta.head_len > 0
        && meta.head_len <= meta.tail_start
        && meta.tail_start.checked_add(meta.tail_len) == Some(meta.total_len);
    if !layout_ok || meta.media_source_id != source.media_source_id {
        return None;
    }
    let (head_path, tail_path) = data_paths(&path, &meta.generation);
    let head = open_exact(&head_path, meta.head_len).await?;
    let tail = if meta.tail_len > 0 {
        Some(open_exact(&tail_path, meta.tail_len).await?)
    } else {
        None
    };
    Some(Cached {
        meta,
        path,
        head,
        tail,
    })
}

async fn open_exact(path: &Path, len: u64) -> Option<File> {
    let file = File::open(path).await.ok()?;
    (file.metadata().await.ok()?.len() == len).then_some(file)
}

/// The manifest's modification time records last use for eviction.
fn touch(path: &Path) {
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// Drops one generation, leaving a newer one that has replaced it alone.
fn invalidate(path: &Path, generation: &str) {
    let current = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<PrewarmMeta>(&b).ok());
    if current.is_some_and(|m| m.generation == generation) {
        let _ = std::fs::remove_file(path);
    }
    let (head, tail) = data_paths(path, generation);
    let _ = std::fs::remove_file(head);
    let _ = std::fs::remove_file(tail);
}

/// Removes leftovers no manifest refers to, then the least recently used entries until `reserve`
/// more bytes fit under `cap`. The caller holds `prewarm_lock`. Returns whether they fit.
fn make_room(dir: &Path, cap: u64, reserve: u64) -> std::io::Result<bool> {
    struct Entry {
        files: Vec<PathBuf>,
        bytes: u64,
        used_at: SystemTime,
    }

    let mut ours = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let known = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e, "json" | "head" | "tail" | "tmp"));
        if known && path.is_file() {
            ours.push(path);
        }
    }

    let mut kept = HashSet::new();
    let mut entries = Vec::new();
    for path in ours
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
    {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<PrewarmMeta>(&bytes) else {
            continue;
        };
        let (head, tail) = data_paths(path, &meta.generation);
        let files = vec![path.clone(), head, tail];
        entries.push(Entry {
            bytes: files
                .iter()
                .filter_map(|f| std::fs::metadata(f).ok())
                .map(|m| m.len())
                .sum(),
            used_at: std::fs::metadata(path)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH),
            files: files.clone(),
        });
        kept.extend(files);
    }

    let mut used: u64 = entries.iter().map(|e| e.bytes).sum();
    for path in ours.iter().filter(|p| !kept.contains(*p)) {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            // Still on disk, so it still counts.
            used += std::fs::metadata(path).map_or(0, |m| m.len());
        }
    }

    entries.sort_by_key(|e| e.used_at);
    for entry in entries {
        if used.saturating_add(reserve) <= cap {
            break;
        }
        for file in &entry.files {
            match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        used -= entry.bytes;
    }
    Ok(used.saturating_add(reserve) <= cap)
}

/// Pre-warms the head (first `prewarm_mib` MiB, covering MKV headers and embedded ASS fonts)
/// and tail (last 512 KiB, covering MKV Cues or a trailing MP4 moov) of `item_id` on disk.
///
/// One runs at a time, which also makes the disk cap exact.
pub async fn prewarm_item(state: Arc<AppState>, item_id: String) -> Result<()> {
    ensure!(valid_id(&item_id), "invalid item id");
    let Ok(_guard) = tokio::time::timeout(PREWARM_QUEUE_WAIT, state.prewarm_lock.lock()).await
    else {
        return Ok(());
    };
    tokio::time::timeout(PREWARM_TIMEOUT, prewarm_locked(&state, &item_id))
        .await
        .map_err(|_| anyhow!("prewarm timed out"))?
}

async fn prewarm_locked(state: &AppState, item_id: &str) -> Result<()> {
    let source = {
        let db = state.db.lock().map_err(|_| anyhow!("db lock"))?;
        if db
            .get_download(item_id)?
            .is_some_and(|d| d.status == "completed")
        {
            return Ok(());
        }
        Source::new(item_id, db.get_item(item_id)?.as_ref())
    };
    let want_head = u64::from(
        state
            .config
            .read()
            .await
            .playback
            .prewarm_mib
            .clamp(2, MAX_HEAD_MIB),
    ) * MIB;

    let cached = open_cached(&state.prewarm_dir, &source)
        .await
        .filter(|c| c.meta.head_len >= want_head.min(c.meta.total_len));
    let now_ms = chrono::Utc::now().timestamp_millis();
    if let Some(c) = &cached
        && (0..REVALIDATE_AFTER_MS).contains(&(now_ms - c.meta.validated_ms))
    {
        touch(&c.path);
        return Ok(());
    }

    let jf = jellyfin(state).await?;
    let remote = source.head(&jf).await?;
    let path = meta_path(&state.prewarm_dir, item_id);
    if let Some(c) = cached
        && c.meta.total_len == remote.total
        && Some(&c.meta.validator) == remote.validator.as_ref()
    {
        let meta = PrewarmMeta {
            validated_ms: now_ms,
            ..c.meta
        };
        return write_manifest(&path, &meta).await;
    }
    // Anything still here is stale; `make_room` collects its data files.
    let _ = tokio::fs::remove_file(&path).await;
    // Without a validator, a replaced file could be stitched onto the old one's header.
    let Some(validator) = remote.validator.filter(|_| remote.total > 0) else {
        return Ok(());
    };

    let total = remote.total;
    let head_len = want_head.min(total);
    let tail_start = head_len.max(total.saturating_sub(TAIL_PREWARM_BYTES));
    let reserve = head_len + (total - tail_start) + MANIFEST_BYTES;
    let dir = state.prewarm_dir.clone();
    let fits =
        tokio::task::spawn_blocking(move || make_room(&dir, PREWARM_CACHE_CAP, reserve)).await??;
    ensure!(fits, "prewarm cache is full");

    let generation = uuid::Uuid::new_v4().simple().to_string();
    let (head_path, tail_path) = data_paths(&path, &generation);

    let head_file = TempFile::new(head_path.clone());
    let resp = source
        .range(&jf, 0, head_len, total, Some(&validator))
        .await?;
    write_body(&head_path, resp, head_len).await?;

    let tail_file = TempFile::new(tail_path.clone());
    let mut tail_len = total - tail_start;
    if tail_len > 0 {
        let fetched = async {
            let resp = source
                .range(&jf, tail_start, total, total, Some(&validator))
                .await?;
            write_body(&tail_path, resp, tail_len).await
        }
        .await;
        if let Err(e) = fetched {
            if e.is::<SourceChanged>() {
                return Err(e);
            }
            // The head alone is still worth keeping.
            let _ = tokio::fs::remove_file(&tail_path).await;
            tail_len = 0;
        }
    }

    let meta = PrewarmMeta {
        generation,
        media_source_id: source.media_source_id,
        validator,
        validated_ms: now_ms,
        total_len: total,
        content_type: remote.content_type,
        head_len,
        tail_start: total - tail_len,
        tail_len,
    };
    write_manifest(&path, &meta).await?;
    head_file.disarm();
    tail_file.disarm();

    tracing::info!(
        item_id = %item_id,
        head_mib = head_len / MIB,
        tail_kib = tail_len / 1024,
        "prewarmed stream headers"
    );
    Ok(())
}

async fn write_manifest(path: &Path, meta: &impl Serialize) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let guard = TempFile::new(tmp.clone());
    let mut file = File::create_new(&tmp).await?;
    file.write_all(&serde_json::to_vec(meta)?).await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(&tmp, path).await?;
    guard.disarm();
    Ok(())
}

/// Writes a response body of exactly `expected` bytes and syncs it.
async fn write_body(path: &Path, mut resp: reqwest::Response, expected: u64) -> Result<()> {
    let mut file = File::create_new(path).await?;
    let mut written = 0u64;
    while let Some(chunk) = resp.chunk().await.map_err(reqwest::Error::without_url)? {
        written += chunk.len() as u64;
        ensure!(
            written <= expected,
            "Jellyfin sent more than {expected} bytes"
        );
        file.write_all(&chunk).await?;
    }
    ensure!(
        written == expected,
        "Jellyfin sent {written} of {expected} bytes"
    );
    file.sync_all().await?;
    Ok(())
}

async fn jellyfin(state: &AppState) -> Result<JellyfinClient> {
    state
        .jellyfin
        .read()
        .await
        .clone()
        .ok_or_else(|| anyhow!("Jellyfin client not initialized (check API key)"))
}

// ---- Downloads ----

#[derive(Debug)]
pub(crate) struct DownloadBusy;

impl std::fmt::Display for DownloadBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("item is already queued or downloading")
    }
}

impl std::error::Error for DownloadBusy {}

/// Holds an item's place in `downloads_in_flight`.
struct ActiveDownload {
    state: Arc<AppState>,
    item_id: String,
    held: bool,
}

impl ActiveDownload {
    fn claim(state: &Arc<AppState>, item_id: &str) -> Result<Self> {
        let mut active = state
            .downloads_in_flight
            .lock()
            .map_err(|_| anyhow!("downloads lock"))?;
        ensure!(active.insert(item_id.to_string()), DownloadBusy);
        Ok(Self {
            state: state.clone(),
            item_id: item_id.to_string(),
            held: true,
        })
    }

    /// Releases the claim and announces the result in one step, so whoever hears the event can
    /// act on the item at once and no newer job's events can come first.
    fn finish(mut self, job: &DownloadJob) {
        if let Ok(mut active) = self.state.downloads_in_flight.lock() {
            active.remove(&self.item_id);
            emit_job(&self.state, job);
        }
        // Dropping must not release a claim taken after this one.
        self.held = false;
    }
}

impl Drop for ActiveDownload {
    fn drop(&mut self) {
        if self.held
            && let Ok(mut active) = self.state.downloads_in_flight.lock()
        {
            active.remove(&self.item_id);
        }
    }
}

fn emit_job(state: &AppState, job: &DownloadJob) {
    state.emit(
        "download.progress",
        serde_json::to_value(job).unwrap_or_default(),
    );
}

fn save_job(state: &AppState, job: &mut DownloadJob) -> Result<()> {
    job.updated_at = chrono::Utc::now().to_rfc3339();
    state
        .db
        .lock()
        .map_err(|_| anyhow!("db lock"))?
        .upsert_download(job)
}

/// The file of a completed download, if it is still there in full.
pub(crate) fn intact_download(job: &DownloadJob) -> Option<PathBuf> {
    if job.status != "completed" {
        return None;
    }
    let path = PathBuf::from(job.local_path.as_deref()?);
    let meta = std::fs::metadata(&path).ok()?;
    (meta.is_file() && meta.len() > 0 && meta.len() == job.total_bytes).then_some(path)
}

/// Removes partial files a crash left behind. Only call while holding the item's claim.
fn remove_partials(dir: &Path, item_id: &str) -> std::io::Result<()> {
    let prefix = format!("{}.", sanitize_id(item_id));
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().is_some_and(|n| {
            n.starts_with(&prefix) && (n.ends_with(".part") || n.ends_with(".part.meta"))
        }) {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct PartialMeta {
    media_source_id: String,
    total: u64,
    validator: Option<String>,
}

fn partial_path(state: &AppState, id: &str) -> PathBuf {
    state.offline_dir.join(format!("{id}.video.part"))
}

fn resume_point(part: &Path, source: &Source) -> Option<(u64, PartialMeta)> {
    let file = std::fs::symlink_metadata(part).ok()?;
    let manifest = part.with_added_extension("meta");
    let info = std::fs::symlink_metadata(&manifest).ok()?;
    if !info.is_file() || info.len() > MANIFEST_BYTES {
        return None;
    }
    let meta: PartialMeta = serde_json::from_slice(&std::fs::read(manifest).ok()?).ok()?;
    (file.is_file()
        && file.len() > 0
        && file.len() < meta.total
        && meta.media_source_id == source.media_source_id)
        .then_some((file.len(), meta))
}

fn partial_counts(state: &AppState, item: &MediaItem) -> (u64, u64) {
    resume_point(
        &partial_path(state, &item.id),
        &Source::new(&item.id, Some(item)),
    )
    .map(|(len, meta)| (len, meta.total))
    .unwrap_or_default()
}

async fn download_response(
    jf: &JellyfinClient,
    source: &Source,
    part: &Path,
) -> Result<(reqwest::Response, u64, u64)> {
    if let Some((have, meta)) = resume_point(part, source) {
        let resp = source
            .send(jf, false, Some(format!("bytes={have}-")))
            .await?;
        match resp.status() {
            StatusCode::PARTIAL_CONTENT
                if content_range(resp.headers()) == Some((have, meta.total - 1, meta.total))
                    && content_length(resp.headers()).is_none_or(|n| n == meta.total - have)
                    && validator(resp.headers()) == meta.validator =>
            {
                return Ok((resp, have, meta.total));
            }
            StatusCode::OK => return full_download(resp),
            StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE => {}
            status => bail!("Jellyfin returned {status}"),
        }
    }
    full_download(source.send(jf, false, None).await?)
}

fn full_download(resp: reqwest::Response) -> Result<(reqwest::Response, u64, u64)> {
    ensure!(
        resp.status() == StatusCode::OK && !resp.headers().contains_key(header::CONTENT_RANGE),
        "expected a full Jellyfin response, got {}",
        resp.status()
    );
    let total = content_length(resp.headers())
        .filter(|n| *n > 0)
        .context("Jellyfin did not report a file length")?;
    Ok((resp, 0, total))
}

/// Downloads the original file and its external subtitles into `~/.local/share/runefin/offline/`.
///
/// Fails if the item is already queued or downloading. An intact completed download is returned
/// as is.
pub fn spawn_download(state: Arc<AppState>, item_id: String) -> Result<DownloadJob> {
    ensure!(valid_id(&item_id), "invalid item id");
    let claim = ActiveDownload::claim(&state, &item_id)?;
    let (item, existing) = {
        let db = state.db.lock().map_err(|_| anyhow!("db lock"))?;
        let item = db
            .get_item(&item_id)?
            .ok_or_else(|| anyhow!("item {item_id} not found in local catalog"))?;
        (item, db.get_download(&item_id)?)
    };
    if let Some(job) = existing
        && intact_download(&job).is_some()
    {
        return Ok(job);
    }

    let ext = item
        .container
        .as_deref()
        .and_then(|c| c.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 5 && s.chars().all(|ch| ch.is_ascii_alphanumeric()))
        .unwrap_or("mkv");
    let dest = state
        .offline_dir
        .join(format!("{}.{ext}", sanitize_id(&item_id)));

    let (bytes_downloaded, total_bytes) = partial_counts(&state, &item);
    let mut job = DownloadJob {
        title: item.name.clone(),
        subtitle: item
            .series_name
            .clone()
            .or_else(|| item.library_name.clone())
            .unwrap_or_default(),
        item_id,
        status: "queued".into(),
        bytes_downloaded,
        total_bytes,
        local_path: Some(dest.display().to_string()),
        error: None,
        updated_at: String::new(),
    };
    save_job(&state, &mut job)?;
    emit_job(&state, &job);

    let queued = job.clone();
    tokio::spawn(async move {
        if let Err(e) = run_download(&state, &item, &dest, &mut job).await {
            // Nothing intact was at `dest` before this job, or it would not have started.
            let _ = tokio::fs::remove_file(&dest).await;
            crate::subtitle::remove_sidecars(&dest);
            job.status = "failed".into();
            (job.bytes_downloaded, job.total_bytes) = partial_counts(&state, &item);
            job.local_path = None;
            let error = sanitize_url_secrets(&format!("{e:#}"));
            tracing::warn!(item_id = %job.item_id, %error, "download failed");
            job.error = Some(error);
            if let Err(e) = save_job(&state, &mut job) {
                tracing::warn!(item_id = %job.item_id, error = %e, "could not record failed download");
            }
        }
        claim.finish(&job);
    });

    Ok(queued)
}

/// Leaves `job` completed and committed, or returns an error.
async fn run_download(
    state: &AppState,
    item: &MediaItem,
    dest: &Path,
    job: &mut DownloadJob,
) -> Result<()> {
    let _slot = state.download_slots.acquire().await?;
    let jf = match jellyfin(state).await {
        Ok(jf) => jf,
        Err(_) => state.client_and_user().await?.0,
    };
    let source = Source::new(&item.id, Some(item));
    let part = partial_path(state, &item.id);
    let manifest = part.with_added_extension("meta");
    let (mut resp, have, total) = download_response(&jf, &source, &part).await?;
    let mut file = if have > 0 {
        let file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&part)
            .await?;
        ensure!(file.metadata().await?.len() == have, "partial file changed");
        file
    } else {
        // Remove old bytes before publishing a new identity, even across a crash.
        remove_partials(&state.offline_dir, &item.id)?;
        let file = File::create_new(&part).await?;
        write_manifest(
            &manifest,
            &PartialMeta {
                media_source_id: source.media_source_id,
                total,
                validator: validator(resp.headers()),
            },
        )
        .await?;
        file
    };
    job.status = "downloading".into();
    job.bytes_downloaded = have;
    job.total_bytes = total;
    save_job(state, job)?;
    emit_job(state, job);

    let mut last_emit = Instant::now();
    loop {
        let chunk = match resp.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(e) => {
                file.flush().await?;
                return Err(e.without_url().into());
            }
        };
        job.bytes_downloaded += chunk.len() as u64;
        ensure!(
            job.bytes_downloaded <= total,
            "Jellyfin sent more than the {total} bytes it announced"
        );
        file.write_all(&chunk).await?;

        if last_emit.elapsed() >= Duration::from_millis(400) {
            last_emit = Instant::now();
            // Progress is cosmetic; the final commit below is what must succeed.
            let _ = save_job(state, job);
            emit_job(state, job);
        }
    }
    file.flush().await?;
    ensure!(
        job.bytes_downloaded == total,
        "download ended after {} of {total} bytes",
        job.bytes_downloaded
    );
    file.sync_all().await?;
    ensure!(
        file.metadata().await?.len() == total,
        "incorrect download size"
    );
    drop(file);
    tokio::fs::rename(&part, dest).await?;
    let _ = tokio::fs::remove_file(manifest).await;

    crate::subtitle::download_sidecars(state, &jf, item, dest).await;

    job.status = "completed".into();
    save_job(state, job)
}

/// Removes a download's row, video, sidecars and partial files. Fails while it is active.
///
/// Does not emit an event. If a file cannot be removed the row stays, so the call can be retried.
pub fn delete_download(state: &AppState, item_id: &str) -> Result<()> {
    ensure!(valid_id(item_id), "invalid item id");
    // Held throughout so no download of this item can start halfway.
    let active = state
        .downloads_in_flight
        .lock()
        .map_err(|_| anyhow!("downloads lock"))?;
    ensure!(!active.contains(item_id), DownloadBusy);

    let job = state
        .db
        .lock()
        .map_err(|_| anyhow!("db lock"))?
        .get_download(item_id)?;
    if let Some(video) = job.and_then(|j| j.local_path).map(PathBuf::from) {
        if video.parent() == Some(state.offline_dir.as_path()) {
            crate::subtitle::remove_sidecars(&video);
            match std::fs::remove_file(&video) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).context("could not remove the downloaded file");
                }
                _ => {}
            }
        } else {
            tracing::warn!(
                item_id,
                "download is outside the offline folder; leaving its file"
            );
        }
    }
    remove_partials(&state.offline_dir, item_id)?;
    state
        .db
        .lock()
        .map_err(|_| anyhow!("db lock"))?
        .delete_download(item_id)?;
    Ok(())
}

// ---- Range requests ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ByteRange {
    From(u64),
    Between(u64, u64),
    Suffix(u64),
}

impl ByteRange {
    /// `None` for anything a server may ignore: other units, several ranges, malformed or
    /// reversed bounds.
    fn parse(value: &str) -> Option<Self> {
        let (unit, spec) = value.split_once('=')?;
        if !unit.trim().eq_ignore_ascii_case("bytes") {
            return None;
        }
        let (first, last) = spec.trim().split_once('-')?;
        match (first.is_empty(), last.is_empty()) {
            (true, true) => None,
            (true, false) => Some(Self::Suffix(decimal(last)?)),
            (false, true) => Some(Self::From(decimal(first)?)),
            (false, false) => {
                let (first, last) = (decimal(first)?, decimal(last)?);
                (first <= last).then_some(Self::Between(first, last))
            }
        }
    }

    /// Half-open byte interval within `total`, or `None` if it cannot be satisfied.
    fn resolve(self, total: u64) -> Option<(u64, u64)> {
        let (start, end) = match self {
            Self::From(first) => (first, total),
            Self::Between(first, last) => (first, last.saturating_add(1).min(total)),
            Self::Suffix(len) => (total.saturating_sub(len), total),
        };
        (start < end).then_some((start, end))
    }
}

impl std::fmt::Display for ByteRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::From(first) => write!(f, "bytes={first}-"),
            Self::Between(first, last) => write!(f, "bytes={first}-{last}"),
            Self::Suffix(len) => write!(f, "bytes=-{len}"),
        }
    }
}

/// Digits only. Values too large for `u64` saturate, which puts them past any end of file.
fn decimal(s: &str) -> Option<u64> {
    s.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| s.parse().unwrap_or(u64::MAX))
}

/// The range to honor. HEAD, repeated headers and `If-Range` all mean the whole file.
fn requested_range(method: &Method, headers: &HeaderMap) -> Option<ByteRange> {
    if method == Method::HEAD || headers.contains_key(header::IF_RANGE) {
        return None;
    }
    let mut values = headers.get_all(header::RANGE).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    ByteRange::parse(value.to_str().ok()?)
}

fn not_satisfiable(total: u64) -> Response {
    (
        StatusCode::RANGE_NOT_SATISFIABLE,
        [
            (header::CONTENT_RANGE, format!("bytes */{total}")),
            (header::ACCEPT_RANGES, "bytes".to_string()),
        ],
    )
        .into_response()
}

/// Response for `[start, end)` of a `total`-byte file: 206 if a range was asked for, else 200.
fn media_response(
    content_type: &str,
    ranged: bool,
    (start, end): (u64, u64),
    total: u64,
    body: Body,
) -> Response {
    let mut resp = Response::new(body);
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if ranged {
        let range = format!("bytes {start}-{}/{total}", end - 1);
        if let Ok(value) = HeaderValue::from_str(&range) {
            headers.insert(header::CONTENT_RANGE, value);
        }
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    resp
}

// ---- Bodies ----

type Chunks = mpsc::Sender<std::io::Result<Bytes>>;

/// Runs `produce` against a bounded channel. It is cancelled when the client goes away, and an
/// error aborts the response instead of ending it as if complete.
fn stream_body<F, Fut>(produce: F) -> Body
where
    F: FnOnce(Chunks) -> Fut,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let (tx, rx) = mpsc::channel(4);
    let work = produce(tx.clone());
    tokio::spawn(async move {
        tokio::select! {
            () = tx.closed() => {}
            result = work => if let Err(e) = result {
                let error = sanitize_url_secrets(&format!("{e:#}"));
                tracing::debug!(%error, "stream ended early");
                let _ = tx.send(Err(std::io::Error::other(error))).await;
            }
        }
    });
    Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx))
}

async fn send_file(tx: &Chunks, file: &mut File, offset: u64, len: u64) -> Result<()> {
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    let mut buf = vec![0u8; CHUNK_BYTES];
    let mut remaining = len;
    while remaining > 0 {
        let want = remaining.min(CHUNK_BYTES as u64) as usize;
        let n = file.read(&mut buf[..want]).await?;
        ensure!(n > 0, "local file is shorter than expected");
        tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await?;
        remaining -= n as u64;
    }
    Ok(())
}

/// Relay [start, end) with a single retry budget across every disconnect. Without
/// an announced length we cannot distinguish a replacement from the original.
async fn send_upstream(
    tx: &Chunks,
    mut resp: reqwest::Response,
    jf: &JellyfinClient,
    source: &Source,
    span: Option<(u64, u64, u64)>,
) -> Result<()> {
    let Some((mut cursor, end, total)) = span else {
        while let Some(chunk) = resp.chunk().await.map_err(reqwest::Error::without_url)? {
            tx.send(Ok(chunk)).await?;
        }
        return Ok(());
    };
    let expected = validator(resp.headers());
    let mut delays = RECONNECT_DELAYS_MS.into_iter();
    loop {
        while let Ok(Some(chunk)) = resp.chunk().await {
            let len = chunk.len() as u64;
            ensure!(len <= end - cursor, "Jellyfin sent too many bytes");
            tx.send(Ok(chunk)).await?;
            cursor += len;
        }
        if cursor == end {
            return Ok(());
        }
        resp = loop {
            let delay = delays.next().context("Jellyfin closed the stream early")?;
            tokio::time::sleep(Duration::from_millis(delay)).await;
            match source
                .range(jf, cursor, end, total, expected.as_deref())
                .await
            {
                Ok(next) => break next,
                Err(e) if e.is::<SourceChanged>() || delays.len() == 0 => return Err(e),
                Err(_) => continue,
            }
        };
    }
}

// ---- Handler ----

/// `GET` and `HEAD /proxy/stream/{id}` with single-range support for `libmpv`.
pub async fn stream_handler(
    State(state): State<Arc<AppState>>,
    UrlPath(item_id): UrlPath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let (item_id, item) = match crate::api::media_item(&state, &item_id) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let head_only = method == Method::HEAD;
    let range = requested_range(&method, &headers);

    let source = Source::new(&item_id, item.as_ref());
    let offline = match state.db.lock() {
        Ok(db) => db.get_download(&item_id).ok().flatten(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    if let Some(path) = offline.as_ref().and_then(intact_download)
        && let Ok(resp) = serve_local_file(&path, range, head_only).await
    {
        return resp;
    }

    let jf = state.jellyfin.read().await.clone();
    if let Some(cached) = open_cached(&state.prewarm_dir, &source).await
        && let Some(resp) = serve_cached(cached, range, head_only, &source, jf.clone())
    {
        return resp;
    }

    let Some(jf) = jf else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "offline and item not downloaded",
        )
            .into_response();
    };
    match serve_upstream(&jf, &source, range, head_only, item.is_none()).await {
        Ok(resp) => resp,
        Err(e) => {
            let error = sanitize_url_secrets(&format!("{e:#}"));
            tracing::warn!(item_id = %item_id, %error, "upstream stream failed");
            (
                StatusCode::BAD_GATEWAY,
                "Jellyfin could not serve this item",
            )
                .into_response()
        }
    }
}

async fn serve_local_file(
    path: &Path,
    range: Option<ByteRange>,
    head_only: bool,
) -> Result<Response> {
    let mut file = File::open(path).await?;
    let total = file.metadata().await?.len();
    let content_type = match path.extension().and_then(|e| e.to_str()) {
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        _ => "video/x-matroska",
    };
    let span = match range {
        Some(range) => match range.resolve(total) {
            Some(span) => span,
            None => return Ok(not_satisfiable(total)),
        },
        None => (0, total),
    };
    let body = if head_only {
        Body::empty()
    } else {
        stream_body(
            move |tx| async move { send_file(&tx, &mut file, span.0, span.1 - span.0).await },
        )
    };
    Ok(media_response(
        content_type,
        range.is_some(),
        span,
        total,
        body,
    ))
}

/// Serves from the pre-warmed head and tail, filling the gap from Jellyfin. `None` when the
/// request starts inside the gap, or needs it while there is no server.
fn serve_cached(
    cached: Cached,
    range: Option<ByteRange>,
    head_only: bool,
    source: &Source,
    jf: Option<JellyfinClient>,
) -> Option<Response> {
    let Cached {
        meta,
        path,
        mut head,
        mut tail,
    } = cached;
    let total = meta.total_len;
    if head_only {
        return Some(media_response(
            &meta.content_type,
            false,
            (0, total),
            total,
            Body::empty(),
        ));
    }
    let (start, end) = match range {
        Some(range) => match range.resolve(total) {
            Some(span) => span,
            None => return Some(not_satisfiable(total)),
        },
        None => (0, total),
    };
    if start >= meta.head_len && start < meta.tail_start {
        return None;
    }
    let gap = (meta.head_len, meta.tail_start.min(end));
    let needs_gap = start < meta.head_len && gap.0 < gap.1;
    if needs_gap && jf.is_none() {
        return None;
    }
    touch(&path);

    let content_type = meta.content_type.clone();
    let source = source.clone();
    let body = stream_body(move |tx| async move {
        let head_end = meta.head_len.min(end);
        if let Some(jf) = jf.filter(|_| needs_gap) {
            let lead = head_end.saturating_sub(GAP_LEAD_BYTES).max(start);
            send_file(&tx, &mut head, start, lead - start).await?;
            let (local, upstream) = tokio::join!(
                send_file(&tx, &mut head, lead, head_end - lead),
                source.range(&jf, gap.0, gap.1, total, Some(&meta.validator)),
            );
            local?;
            let invalidate_changed = |e: &anyhow::Error| {
                if e.is::<SourceChanged>() {
                    invalidate(&path, &meta.generation);
                }
            };
            let upstream = upstream.inspect_err(invalidate_changed)?;
            send_upstream(&tx, upstream, &jf, &source, Some((gap.0, gap.1, total)))
                .await
                .inspect_err(invalidate_changed)?;
        } else if start < head_end {
            send_file(&tx, &mut head, start, head_end - start).await?;
        }
        if let Some(tail) = tail.as_mut()
            && end > meta.tail_start
        {
            let from = start.max(meta.tail_start);
            send_file(&tx, tail, from - meta.tail_start, end - from).await?;
        }
        Ok(())
    });
    Some(media_response(
        &content_type,
        range.is_some(),
        (start, end),
        total,
        body,
    ))
}

async fn serve_upstream(
    jf: &JellyfinClient,
    source: &Source,
    range: Option<ByteRange>,
    head_only: bool,
    uncatalogued: bool,
) -> Result<Response> {
    // `bytes=-0` is never satisfiable, but the 416 has to state the length.
    if range == Some(ByteRange::Suffix(0)) {
        return Ok(not_satisfiable(source.head(jf).await?.total));
    }
    let resp = source
        .send(jf, head_only, range.map(|r| r.to_string()))
        .await?;
    let length = content_length(resp.headers());
    let content_type = content_type(resp.headers());

    match (resp.status(), range) {
        (StatusCode::BAD_REQUEST | StatusCode::INTERNAL_SERVER_ERROR, _) if uncatalogued => {
            Ok(StatusCode::NOT_FOUND.into_response())
        }
        (StatusCode::NOT_FOUND, _) => Ok(StatusCode::NOT_FOUND.into_response()),
        // Also correct for a server that ignores Range: it is sending the whole file.
        (StatusCode::OK, _) => {
            let body = if head_only {
                Body::empty()
            } else {
                let (jf, source) = (jf.clone(), source.clone());
                stream_body(move |tx| async move {
                    send_upstream(&tx, resp, &jf, &source, length.map(|n| (0, n, n))).await
                })
            };
            let total = length.unwrap_or(0);
            let mut out = media_response(&content_type, false, (0, total), total, body);
            if length.is_none() {
                out.headers_mut().remove(header::CONTENT_LENGTH);
            }
            Ok(out)
        }
        (StatusCode::PARTIAL_CONTENT, Some(range)) => {
            let (first, last, total) =
                content_range(resp.headers()).context("invalid Content-Range from Jellyfin")?;
            let span = (first, last + 1);
            ensure!(
                range.resolve(total) == Some(span) && length.is_none_or(|n| n == span.1 - span.0),
                "Jellyfin returned a different range than requested"
            );
            let (jf, source) = (jf.clone(), source.clone());
            let body = stream_body(move |tx| async move {
                send_upstream(&tx, resp, &jf, &source, Some((span.0, span.1, total))).await
            });
            Ok(media_response(&content_type, true, span, total, body))
        }
        (StatusCode::RANGE_NOT_SATISFIABLE, Some(range)) => {
            let total = match header_str(resp.headers(), header::CONTENT_RANGE)
                .and_then(|v| v.strip_prefix("bytes */"))
                .and_then(|v| v.parse().ok())
            {
                Some(total) => total,
                None => source.head(jf).await?.total,
            };
            ensure!(
                range.resolve(total).is_none(),
                "Jellyfin rejected a satisfiable range"
            );
            Ok(not_satisfiable(total))
        }
        (status, _) => bail!("Jellyfin returned {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use runefin_core::Config;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Semaphore;

    const KEY: &str = "sentinel-secret-key";
    const MOVIE: &str = "abcdef0123456789abcdef0123456789";

    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        None,
        Error,
        IgnoreRange,
        WrongOffset,
        Truncate,
        TruncateOnce,
        TruncateOnceChanged,
        EarlyEofOnce,
    }

    struct Upstream {
        data: Vec<u8>,
        modified: Mutex<&'static str>,
        fault: Mutex<Fault>,
        /// One-shot faults fire on the first request only.
        acted_once: AtomicBool,
        /// `METHOD range` of every request.
        log: Mutex<Vec<String>>,
        authenticated: AtomicBool,
        gate: Semaphore,
    }

    impl Upstream {
        fn set(&self, fault: Fault) {
            *self.fault.lock().unwrap() = fault;
        }

        fn take_log(&self) -> Vec<String> {
            std::mem::take(&mut self.log.lock().unwrap())
        }
    }

    async fn upstream_handler(
        State(up): State<Arc<Upstream>>,
        method: Method,
        uri: axum::http::Uri,
        headers: HeaderMap,
    ) -> Response {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !auth.contains(KEY) || uri.to_string().contains(KEY) {
            up.authenticated.store(false, Ordering::SeqCst);
        }
        let raw = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
        up.log
            .lock()
            .unwrap()
            .push(format!("{method} {}", raw.unwrap_or("full")));
        up.gate.acquire().await.unwrap().forget();
        up.gate.add_permits(1);

        let fault = *up.fault.lock().unwrap();
        if fault == Fault::Error {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("/stream?api_key={KEY}"),
            )
                .into_response();
        }
        let total = up.data.len() as u64;
        let range = raw
            .filter(|_| fault != Fault::IgnoreRange)
            .and_then(ByteRange::parse);
        let span = match range.map(|r| r.resolve(total)) {
            Some(None) => return not_satisfiable(total),
            Some(Some(span)) => span,
            None => (0, total),
        };
        let truncate = match fault {
            Fault::Truncate => true,
            Fault::TruncateOnce | Fault::TruncateOnceChanged | Fault::EarlyEofOnce => {
                !up.acted_once.swap(true, Ordering::SeqCst)
            }
            _ => false,
        };
        let mut slice = up.data[span.0 as usize..span.1 as usize].to_vec();
        if truncate {
            slice.truncate(slice.len() / 2);
        }
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            let early_eof = fault == Fault::EarlyEofOnce;
            stream_body(move |tx| async move {
                tx.send(Ok(Bytes::from(slice))).await?;
                if truncate && early_eof {
                    return Ok(());
                }
                if truncate {
                    // Let the headers and first half reach the client before cutting it off.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    bail!("cut off");
                }
                Ok(())
            })
        };
        let mut resp = media_response("video/x-matroska", range.is_some(), span, total, body);
        if fault == Fault::EarlyEofOnce && truncate {
            resp.headers_mut().remove(header::CONTENT_LENGTH);
        }
        if fault == Fault::WrongOffset && range.is_some() {
            let wrong = format!("bytes {}-{}/{total}", span.0 + 1, span.1);
            resp.headers_mut()
                .insert(header::CONTENT_RANGE, wrong.parse().unwrap());
        }
        let modified = match fault {
            Fault::TruncateOnceChanged if !truncate => "Tue, 02 Jan 2024 00:00:00 GMT",
            _ => *up.modified.lock().unwrap(),
        };
        resp.headers_mut()
            .insert(header::LAST_MODIFIED, HeaderValue::from_static(modified));
        resp
    }

    struct Rig {
        state: Arc<AppState>,
        up: Arc<Upstream>,
        dir: PathBuf,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Rig {
        async fn new(len: usize) -> Self {
            let up = Arc::new(Upstream {
                data: (0..len).map(|i| (i % 251) as u8).collect(),
                modified: Mutex::new("Mon, 01 Jan 2024 00:00:00 GMT"),
                fault: Mutex::new(Fault::None),
                acted_once: AtomicBool::new(false),
                log: Mutex::default(),
                authenticated: AtomicBool::new(true),
                gate: Semaphore::new(1),
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let app = axum::Router::new()
                .fallback(upstream_handler)
                .with_state(up.clone());
            tokio::spawn(async move { axum::serve(listener, app).await });

            let dir = std::env::temp_dir().join(format!("runefin-proxy-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let mut db = crate::db::Db::open_in_memory().unwrap();
            db.upsert_items_batch(&[MediaItem {
                id: MOVIE.into(),
                name: "Movie".into(),
                item_type: "Movie".into(),
                container: Some("mkv".into()),
                ..Default::default()
            }])
            .unwrap();
            let mut config = Config::default();
            config.playback.prewarm_mib = 2;
            let state = AppState::isolated(config, db, dir.clone());
            *state.jellyfin.write().await = Some(JellyfinClient::new(base, KEY).unwrap());
            Self { state, up, dir }
        }

        async fn request(&self, method: Method, headers: &[(&'static str, &str)]) -> Response {
            let mut map = HeaderMap::new();
            for (name, value) in headers {
                map.append(*name, value.parse().unwrap());
            }
            stream_handler(
                State(self.state.clone()),
                UrlPath(MOVIE.into()),
                method,
                map,
            )
            .await
        }

        async fn get(&self, range: &str) -> Response {
            self.request(Method::GET, &[("range", range)]).await
        }

        async fn prewarm(&self) -> Result<()> {
            prewarm_item(self.state.clone(), MOVIE.into()).await
        }

        fn job(&self) -> DownloadJob {
            let db = self.state.db.lock().unwrap();
            db.get_download(MOVIE).unwrap().unwrap()
        }

        async fn wait_for(&self, status: &str) -> DownloadJob {
            for _ in 0..500 {
                let idle = self.state.downloads_in_flight.lock().unwrap().is_empty();
                if idle && self.job().status == status {
                    return self.job();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("download never became {status}: {:?}", self.job());
        }

        fn files(&self, sub: &str) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(self.dir.join(sub))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        /// Asserts the range contract shared by offline, cached and direct playback.
        async fn check_ranges(&self) {
            let data = &self.up.data;
            let len = data.len();
            for (range, start, end) in [
                ("bytes=0-".to_string(), 0, len),
                ("bytes=5-9".into(), 5, 10),
                (format!("bytes={}-", len - 3), len - 3, len),
                ("bytes=-1".into(), len - 1, len),
                (format!("bytes=-{}", len * 2), 0, len),
                (format!("bytes=7-{}", u64::MAX), 7, len),
            ] {
                let resp = self.get(&range).await;
                assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT, "{range}");
                let headers = resp.headers();
                assert_eq!(
                    headers[header::CONTENT_RANGE],
                    format!("bytes {start}-{}/{len}", end - 1)
                );
                assert_eq!(headers[header::CONTENT_LENGTH], (end - start).to_string());
                assert_eq!(headers.get_all(header::ACCEPT_RANGES).iter().count(), 1);
                let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
                assert!(body == data[start..end], "{range}: wrong bytes");
            }

            for range in [
                format!("bytes={len}-"),
                "bytes=-0".into(),
                "bytes=99999999999999999999999-".into(),
            ] {
                let resp = self.get(&range).await;
                assert_eq!(resp.status(), StatusCode::RANGE_NOT_SATISFIABLE, "{range}");
                assert_eq!(
                    resp.headers()[header::CONTENT_RANGE],
                    format!("bytes */{len}")
                );
            }

            for headers in [
                &[][..],
                &[("range", "bytes=9-5")],
                &[("range", "bytes=0-1,4-5")],
                &[("range", "items=0-1")],
                &[("range", "bytes=0-1"), ("range", "bytes=2-3")],
                &[("range", "bytes=0-1"), ("if-range", r#""other""#)],
            ] {
                let resp = self.request(Method::GET, headers).await;
                assert_eq!(resp.status(), StatusCode::OK, "{headers:?}");
                assert!(!resp.headers().contains_key(header::CONTENT_RANGE));
                let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
                assert!(body == data[..], "{headers:?}: wrong bytes");
            }

            let resp = self.request(Method::HEAD, &[("range", "bytes=0-1")]).await;
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(resp.headers()[header::CONTENT_LENGTH], len.to_string());
            let body = to_bytes(resp.into_body(), 1).await.unwrap();
            assert!(body.is_empty());
        }
    }

    #[test]
    fn ranges_on_an_empty_file_are_unsatisfiable() {
        for range in ["bytes=0-", "bytes=0-5", "bytes=-1", "bytes=-0"] {
            assert_eq!(ByteRange::parse(range).unwrap().resolve(0), None, "{range}");
        }
        for ignored in ["bytes=-", "bytes=+1-2", "bytes=a-b", "bytes=1", "1-2"] {
            assert_eq!(ByteRange::parse(ignored), None, "{ignored}");
        }
    }

    #[tokio::test]
    async fn ranges_direct_from_jellyfin() {
        let rig = Rig::new(10_000).await;
        rig.check_ranges().await;
        rig.up.take_log();
        rig.request(Method::HEAD, &[]).await;
        assert_eq!(rig.up.take_log(), ["HEAD full"]);
        assert!(rig.up.authenticated.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn direct_stream_rejects_mislabeled_bodies() {
        let rig = Rig::new(10_000).await;
        rig.up.set(Fault::WrongOffset);
        assert_eq!(rig.get("bytes=5-9").await.status(), StatusCode::BAD_GATEWAY);

        rig.up.set(Fault::IgnoreRange);
        let resp = rig.get("bytes=5-9").await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        assert!(body == rig.up.data[..]);

        rig.up.set(Fault::Error);
        let resp = rig.get("bytes=0-").await;
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        assert!(!String::from_utf8_lossy(&body).contains(KEY));
    }

    #[tokio::test]
    async fn full_stream_reconnects_at_the_first_missing_byte() {
        let rig = Rig::new(10_001).await;
        rig.up.set(Fault::TruncateOnce);
        let resp = rig.request(Method::GET, &[]).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&body[..], &rig.up.data);
        assert_eq!(rig.up.take_log(), ["GET full", "GET bytes=5000-10000"]);
    }

    #[tokio::test]
    async fn direct_stream_reconnects_after_midbody_drop_or_early_eof() {
        for fault in [Fault::TruncateOnce, Fault::EarlyEofOnce] {
            let rig = Rig::new(10_000).await;
            rig.up.set(fault);
            let resp = rig.get("bytes=100-5099").await;
            assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(
                resp.headers()[header::CONTENT_RANGE],
                "bytes 100-5099/10000"
            );
            assert_eq!(resp.headers()[header::CONTENT_LENGTH], "5000");
            let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            assert_eq!(&body[..], &rig.up.data[100..5100]);
            assert_eq!(
                rig.up.take_log(),
                ["GET bytes=100-5099", "GET bytes=2600-5099"]
            );
            assert!(rig.up.authenticated.load(Ordering::SeqCst));
        }
    }

    #[tokio::test]
    async fn direct_stream_fails_closed_when_reconnected_file_changed() {
        let rig = Rig::new(10_000).await;
        rig.up.set(Fault::TruncateOnceChanged);
        let resp = rig.get("bytes=0-").await;
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert!(to_bytes(resp.into_body(), usize::MAX).await.is_err());
        assert_eq!(rig.up.take_log(), ["GET bytes=0-", "GET bytes=5000-9999"]);
    }

    #[tokio::test]
    async fn prewarmed_gap_reconnects_after_midbody_drop_or_early_eof() {
        for fault in [Fault::TruncateOnce, Fault::EarlyEofOnce] {
            let len = 7 * MIB as usize;
            let rig = Rig::new(len).await;
            rig.prewarm().await.unwrap();
            rig.up.take_log();
            rig.up.set(fault);
            let resp = rig.get("bytes=100-200").await;
            assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
            let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            assert_eq!(&body[..], &rig.up.data[100..201]);
            assert_eq!(rig.files("prewarm").len(), 3);

            // A full-file read crosses the gap and resumes inside it.
            let resp = rig.get("bytes=0-").await;
            assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
            let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            assert_eq!(&body[..], &rig.up.data[..]);
            let gap_start = 2 * MIB;
            let gap_end = len as u64 - TAIL_PREWARM_BYTES - 1;
            let resumed = gap_start + (gap_end + 1 - gap_start) / 2;
            assert_eq!(
                rig.up.take_log(),
                [
                    format!("GET bytes={gap_start}-{gap_end}"),
                    format!("GET bytes={resumed}-{gap_end}"),
                ]
            );
            assert_eq!(rig.files("prewarm").len(), 3);
        }
    }

    #[tokio::test]
    async fn prewarmed_gap_mismatch_fails_closed_and_invalidates_cache() {
        let len = 7 * MIB as usize;
        let rig = Rig::new(len).await;
        rig.prewarm().await.unwrap();
        rig.up.take_log();
        rig.up.set(Fault::TruncateOnceChanged);
        let resp = rig.get("bytes=0-").await;
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert!(to_bytes(resp.into_body(), usize::MAX).await.is_err());
        assert!(rig.files("prewarm").is_empty());
        let gap_start = 2 * MIB;
        let gap_end = len as u64 - TAIL_PREWARM_BYTES - 1;
        let resumed = gap_start + (gap_end + 1 - gap_start) / 2;
        assert_eq!(
            rig.up.take_log(),
            [
                format!("GET bytes={gap_start}-{gap_end}"),
                format!("GET bytes={resumed}-{gap_end}"),
            ]
        );
    }

    #[tokio::test]
    async fn prewarmed_stream_fetches_only_the_gap() {
        let len = 7 * MIB as usize;
        let rig = Rig::new(len).await;
        rig.prewarm().await.unwrap();
        rig.up.take_log();

        let resp = rig.get("bytes=0-").await;
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        assert!(body == rig.up.data[..]);
        let gap_end = len as u64 - TAIL_PREWARM_BYTES - 1;
        assert_eq!(
            rig.up.take_log(),
            [format!("GET bytes={}-{gap_end}", 2 * MIB)]
        );

        // Head, tail, HEAD and unsatisfiable requests need no server.
        *rig.state.jellyfin.write().await = None;
        for (range, status) in [
            ("bytes=0-99", StatusCode::PARTIAL_CONTENT),
            ("bytes=-100", StatusCode::PARTIAL_CONTENT),
            ("bytes=-0", StatusCode::RANGE_NOT_SATISFIABLE),
            ("bytes=0-", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            assert_eq!(rig.get(range).await.status(), status, "{range}");
        }
        let head = rig.request(Method::HEAD, &[]).await;
        assert_eq!(head.headers()[header::CONTENT_LENGTH], len.to_string());
        assert!(rig.up.take_log().is_empty());
    }

    #[tokio::test]
    async fn ranges_from_prewarmed_cache() {
        let rig = Rig::new(3 * MIB as usize).await;
        rig.prewarm().await.unwrap();
        rig.check_ranges().await;
        // Small enough that head and tail are the whole file.
        let small = Rig::new(2 * MIB as usize + 1000).await;
        small.prewarm().await.unwrap();
        small.up.take_log();
        small.check_ranges().await;
        assert!(small.up.take_log().is_empty());
    }

    #[tokio::test]
    async fn replaced_file_is_never_stitched_to_the_old_header() {
        let rig = Rig::new(7 * MIB as usize).await;
        rig.prewarm().await.unwrap();
        *rig.up.modified.lock().unwrap() = "Tue, 02 Jan 2024 00:00:00 GMT";

        let resp = rig.get("bytes=0-").await;
        assert!(to_bytes(resp.into_body(), usize::MAX).await.is_err());
        assert!(rig.files("prewarm").is_empty());
        let resp = rig.get("bytes=0-").await;
        assert!(to_bytes(resp.into_body(), usize::MAX).await.is_ok());
    }

    #[tokio::test]
    async fn failed_prewarm_publishes_nothing() {
        let rig = Rig::new(7 * MIB as usize).await;
        for fault in [
            Fault::Error,
            Fault::IgnoreRange,
            Fault::WrongOffset,
            Fault::Truncate,
        ] {
            rig.up.set(fault);
            let error = format!("{:#}", rig.prewarm().await.unwrap_err());
            assert!(!error.contains(KEY));
            assert!(rig.files("prewarm").is_empty());
        }
    }

    #[tokio::test]
    async fn concurrent_prewarms_fetch_once() {
        let rig = Rig::new(7 * MIB as usize).await;
        let (a, b, c) = tokio::join!(rig.prewarm(), rig.prewarm(), rig.prewarm());
        a.and(b).and(c).unwrap();
        assert_eq!(rig.up.take_log().len(), 3, "HEAD, head and tail");
        assert_eq!(rig.files("prewarm").len(), 3);
    }

    #[tokio::test]
    async fn eviction_drops_leftovers_then_least_recently_used() {
        let rig = Rig::new(1).await;
        let dir = &rig.state.prewarm_dir;
        for (age, id) in [(30, "old"), (20, "mid"), (10, "new")] {
            let path = meta_path(dir, id);
            let meta = PrewarmMeta {
                generation: "g".into(),
                media_source_id: id.into(),
                validator: "v".into(),
                validated_ms: 0,
                total_len: 10_000,
                content_type: "video/mp4".into(),
                head_len: 10_000,
                tail_start: 10_000,
                tail_len: 0,
            };
            write_manifest(&path, &meta).await.unwrap();
            std::fs::write(data_paths(&path, "g").0, vec![0; 10_000]).unwrap();
            std::fs::File::open(&path)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
        }
        std::fs::write(dir.join("legacy.head"), vec![0; 50_000]).unwrap();
        std::fs::write(dir.join("legacy.json"), "{}").unwrap();
        std::fs::write(dir.join("unrelated.txt"), "keep").unwrap();

        touch(&meta_path(dir, "old"));
        assert!(make_room(dir, 32_000, 10_000).unwrap());
        assert_eq!(
            rig.files("prewarm"),
            [
                "new.g.head",
                "new.json",
                "old.g.head",
                "old.json",
                "unrelated.txt"
            ]
        );
        assert!(!make_room(dir, 32_000, 40_000).unwrap());
    }

    #[tokio::test]
    async fn season_route_queues_once_in_episode_order() {
        use tower::ServiceExt;
        let rig = Rig::new(1024).await;
        let episode = |id: &str, season, number| MediaItem {
            id: id.into(),
            item_type: "Episode".into(),
            series_id: Some("show".into()),
            season_number: Some(season),
            episode_number: Some(number),
            ..Default::default()
        };
        rig.state
            .db
            .lock()
            .unwrap()
            .upsert_items_batch(&[
                episode(MOVIE, 1, 2),
                episode("m2", 1, 1),
                episode("m3", 2, 1),
            ])
            .unwrap();
        let gate = rig.up.gate.acquire().await.unwrap();
        let app = crate::api::router(rig.state.clone());
        let request = async || {
            let req = axum::http::Request::post("/downloads/season/show/1")
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(req).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice::<serde_json::Value>(
                &to_bytes(response.into_body(), 4096).await.unwrap(),
            )
            .unwrap()
        };
        assert_eq!(request().await["queued"], serde_json::json!(["m2", MOVIE]));
        assert_eq!(request().await["skipped"].as_array().unwrap().len(), 2);
        drop(gate);
        let mut events = rig.state.events.subscribe();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !rig.state.downloads_in_flight.lock().unwrap().is_empty() {
                events.recv().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert_eq!(rig.up.take_log(), ["GET full", "GET full"]);
        assert_eq!(request().await["skipped"].as_array().unwrap().len(), 2);
        assert_eq!(
            rig.files("offline"),
            [format!("{MOVIE}.mkv"), "m2.mkv".to_string()]
        );
    }

    #[tokio::test]
    async fn restart_discards_unverified_bytes_and_keeps_completed_video() {
        let rig = Rig::new(2048).await;
        spawn_download(rig.state.clone(), MOVIE.into()).unwrap();
        let mut job = rig.wait_for("completed").await;
        job.item_id = "m2".into();
        job.status = "downloading".into();
        job.local_path = None;
        rig.state.db.lock().unwrap().upsert_download(&job).unwrap();
        std::fs::write(rig.state.offline_dir.join("m2.dead.part"), "partial").unwrap();
        std::fs::write(rig.state.prewarm_dir.join("stale.head"), "partial").unwrap();
        recover(&rig.state).unwrap();
        assert_eq!(rig.job().status, "completed");
        let db = rig.state.db.lock().unwrap();
        let queued = db.get_download("m2").unwrap().unwrap();
        assert_eq!(queued.status, "queued");
        assert_eq!(queued.bytes_downloaded, 0);
        assert_eq!(rig.files("offline"), [format!("{MOVIE}.mkv")]);
        assert!(rig.files("prewarm").is_empty());
    }

    #[tokio::test]
    async fn duplicate_download_is_rejected_and_active_one_cannot_be_deleted() {
        let rig = Rig::new(50_000).await;
        let gate = rig.up.gate.acquire().await.unwrap();
        spawn_download(rig.state.clone(), MOVIE.into()).unwrap();
        assert!(spawn_download(rig.state.clone(), MOVIE.into()).is_err());
        assert!(delete_download(&rig.state, MOVIE).is_err());
        drop(gate);

        let job = rig.wait_for("completed").await;
        assert_eq!((job.bytes_downloaded, job.total_bytes), (50_000, 50_000));
        assert_eq!(rig.up.take_log(), ["GET full"]);
        let path = PathBuf::from(job.local_path.unwrap());
        assert!(std::fs::read(&path).unwrap() == rig.up.data);
        assert_eq!(rig.files("offline"), [format!("{MOVIE}.mkv")]);

        // Already here: no second transfer. Plays with no server.
        spawn_download(rig.state.clone(), MOVIE.into()).unwrap();
        assert!(rig.state.downloads_in_flight.lock().unwrap().is_empty());
        *rig.state.jellyfin.write().await = None;
        rig.check_ranges().await;
        assert!(rig.up.take_log().is_empty());

        std::fs::write(
            rig.state.offline_dir.join(format!("{MOVIE}.crashed.part")),
            "x",
        )
        .unwrap();
        delete_download(&rig.state, MOVIE).unwrap();
        assert!(rig.files("offline").is_empty());
        assert!(
            rig.state
                .db
                .lock()
                .unwrap()
                .get_download(MOVIE)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn failed_download_keeps_only_resumable_bytes_and_no_secrets() {
        let rig = Rig::new(50_000).await;
        let mut events = rig.state.events.subscribe();
        for fault in [Fault::Error, Fault::Truncate] {
            rig.up.set(fault);
            spawn_download(rig.state.clone(), MOVIE.into()).unwrap();
            let job = rig.wait_for("failed").await;
            assert!(!job.error.unwrap().contains(KEY));
            if fault == Fault::Error {
                assert!(rig.files("offline").is_empty());
            } else {
                assert_eq!((job.bytes_downloaded, job.total_bytes), (25_000, 50_000));
            }
        }
        while let Ok(event) = events.try_recv() {
            assert!(!event.payload.to_string().contains(KEY));
        }
        rig.up.set(Fault::None);
        spawn_download(rig.state.clone(), MOVIE.into()).unwrap();
        rig.wait_for("completed").await;
        assert_eq!(
            rig.up.take_log(),
            ["GET full", "GET full", "GET bytes=25000-"]
        );
    }

    #[tokio::test]
    async fn unsatisfiable_resume_restarts_from_zero() {
        let rig = Rig::new(2048).await;
        let part = partial_path(&rig.state, MOVIE);
        std::fs::write(&part, [0xff; 2500]).unwrap();
        write_manifest(
            &part.with_added_extension("meta"),
            &PartialMeta {
                media_source_id: MOVIE.into(),
                total: 3000,
                validator: None,
            },
        )
        .await
        .unwrap();
        spawn_download(rig.state.clone(), MOVIE.into()).unwrap();
        let completed = rig.wait_for("completed").await;
        assert_eq!(rig.up.take_log(), ["GET bytes=2500-", "GET full"]);
        assert_eq!(
            std::fs::read(completed.local_path.unwrap()).unwrap(),
            rig.up.data
        );
    }

    #[tokio::test]
    async fn ignored_range_or_changed_validator_replaces_the_entire_partial() {
        for fault in [Fault::IgnoreRange, Fault::None, Fault::WrongOffset] {
            let rig = Rig::new(2048).await;
            let part = partial_path(&rig.state, MOVIE);
            std::fs::write(&part, [0xff; 100]).unwrap();
            write_manifest(
                &part.with_added_extension("meta"),
                &PartialMeta {
                    media_source_id: MOVIE.into(),
                    total: 2048,
                    validator: Some("etag \"retired\"".into()),
                },
            )
            .await
            .unwrap();
            rig.up.set(fault);
            spawn_download(rig.state.clone(), MOVIE.into()).unwrap();
            let completed = rig.wait_for("completed").await;
            let requests = rig.up.take_log();
            assert_eq!(requests[0], "GET bytes=100-");
            if fault == Fault::IgnoreRange {
                assert_eq!(requests.len(), 1);
            } else {
                assert_eq!(requests[1], "GET full");
            }
            assert_eq!(
                std::fs::read(completed.local_path.unwrap()).unwrap(),
                rig.up.data
            );
            assert_eq!(rig.files("offline"), [format!("{MOVIE}.mkv")]);
        }
    }

    #[tokio::test]
    async fn truncated_offline_file_is_not_served() {
        let rig = Rig::new(50_000).await;
        spawn_download(rig.state.clone(), MOVIE.into()).unwrap();
        let job = rig.wait_for("completed").await;
        std::fs::write(job.local_path.unwrap(), "short").unwrap();
        let resp = rig.get("bytes=0-").await;
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        assert!(body == rig.up.data[..]);
    }
}
