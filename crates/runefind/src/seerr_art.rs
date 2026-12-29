//! SSRF-safe TMDB artwork proxy.
//!
//! The request target is validated in its raw form before anything is decoded. Only a fixed
//! `https://image.tmdb.org/t/p/{size}/{filename}` URL is ever constructed, and the anonymous
//! client has no ambient proxy, credentials, cookies or redirects. Downloaded bytes are
//! signature-checked and cached under a hard disk budget.
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde_json::json;
use tokio::sync::{Semaphore, watch};

use crate::AppState;

const ORIGIN: &str = "https://image.tmdb.org/t/p";
const SIZES: [&str; 5] = ["w185", "w342", "w500", "w780", "w1280"];
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_DISK_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 2000;
const DOWNLOAD_SLOTS: usize = 4;
const QUEUE_SLOTS: usize = 8;
const TEMP_PREFIX: &str = ".seerr-art-";
const TEMP_SUFFIX: &str = ".tmp";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArtError {
    BadRequest,
    NotFound,
    BadGateway,
    Timeout,
    Busy,
}

impl ArtError {
    fn status(self) -> StatusCode {
        match self {
            Self::BadRequest => StatusCode::BAD_REQUEST,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::BadGateway => StatusCode::BAD_GATEWAY,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Busy => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::BadRequest => "invalid_image",
            Self::NotFound => "image_not_found",
            Self::BadGateway => "image_upstream",
            Self::Timeout => "image_timeout",
            Self::Busy => "image_busy",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::BadRequest => "invalid image request",
            Self::NotFound => "image not found",
            Self::BadGateway => "image upstream error",
            Self::Timeout => "image upstream timeout",
            Self::Busy => "image service busy",
        }
    }

    fn response(self) -> Response {
        (
            self.status(),
            axum::Json(json!({ "error": self.message(), "code": self.code() })),
        )
            .into_response()
    }
}

struct Image {
    bytes: Bytes,
    mime: &'static str,
}

type Outcome = Result<Arc<Image>, ArtError>;

struct Flight {
    tx: watch::Sender<Option<Outcome>>,
    done: AtomicBool,
}

impl Flight {
    fn new() -> Self {
        let (tx, _) = watch::channel(None);
        Self {
            tx,
            done: AtomicBool::new(false),
        }
    }

    fn finish(&self, outcome: Outcome) {
        let _ = self.tx.send_replace(Some(outcome));
        self.done.store(true, Ordering::Release);
    }
}

/// Ensures waiters never hang if the detached leader panics or is cancelled before publishing.
struct FinishGuard {
    flight: Arc<Flight>,
    armed: bool,
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        if self.armed {
            self.flight.finish(Err(ArtError::BadGateway));
        }
    }
}

#[derive(Clone, Copy)]
struct Limits {
    bytes: u64,
    entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            bytes: MAX_DISK_BYTES,
            entries: MAX_ENTRIES,
        }
    }
}

#[derive(Clone, Copy)]
struct Timeouts {
    connect: Duration,
    total: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(3),
            total: Duration::from_secs(10),
        }
    }
}

struct Inner {
    dir: PathBuf,
    base: String,
    client: reqwest::Client,
    limits: Limits,
    timeouts: Timeouts,
    accounting: Mutex<()>,
    flights: Mutex<HashMap<String, Weak<Flight>>>,
    slots: Arc<Semaphore>,
    queue: Arc<Semaphore>,
}

/// Handle to the daemon's TMDB artwork proxy and its bounded disk cache.
#[derive(Clone)]
pub(crate) struct SeerrArt {
    inner: Arc<Inner>,
}

impl SeerrArt {
    pub(crate) fn new(dir: PathBuf) -> anyhow::Result<Self> {
        Self::build(
            dir,
            ORIGIN.to_owned(),
            Limits::default(),
            Timeouts::default(),
            true,
        )
    }

    fn build(
        dir: PathBuf,
        base: String,
        limits: Limits,
        timeouts: Timeouts,
        https_only: bool,
    ) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("create seerr art cache {}", dir.display()))?;
        anyhow::ensure!(
            std::fs::symlink_metadata(&dir)?.is_dir(),
            "invalid Seerr artwork cache"
        );
        let builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(timeouts.connect)
            .timeout(timeouts.total)
            .retry(reqwest::retry::never());
        let client = if https_only {
            builder.https_only(true).build()
        } else {
            builder.build()
        }
        .context("build seerr artwork client")?;
        let art = Self {
            inner: Arc::new(Inner {
                dir,
                base: base.trim_end_matches('/').to_owned(),
                client,
                limits,
                timeouts,
                accounting: Mutex::new(()),
                flights: Mutex::new(HashMap::new()),
                slots: Arc::new(Semaphore::new(DOWNLOAD_SLOTS)),
                queue: Arc::new(Semaphore::new(QUEUE_SLOTS)),
            }),
        };
        art.inner.recover()?;
        Ok(art)
    }

    async fn handle(&self, uri: &Uri) -> Response {
        let (size, filename, mime) = match parse_target(uri) {
            Ok(target) => target,
            Err(err) => return err.response(),
        };
        match self.load(size, filename, mime).await {
            Ok(image) => serve(&image),
            Err(err) => err.response(),
        }
    }

    async fn load(&self, size: &'static str, filename: &str, mime: &'static str) -> Outcome {
        let name = cache_name(size, filename);
        let path = self.inner.dir.join(&name);
        let (flight, leader) = self.flight(&name);
        if !leader {
            return wait_flight(&flight).await;
        }

        let inner = self.inner.clone();
        let guard = FinishGuard {
            flight,
            armed: true,
        };
        let owned_filename = filename.to_owned();
        let join = tokio::spawn(async move {
            let mut guard = guard;
            let outcome = inner
                .fetch_and_store(name, path, size, &owned_filename, mime)
                .await;
            guard.flight.finish(outcome.clone());
            guard.armed = false;
            outcome
        });
        match join.await {
            Ok(outcome) => outcome,
            Err(_) => Err(ArtError::BadGateway),
        }
    }

    fn flight(&self, name: &str) -> (Arc<Flight>, bool) {
        let mut flights = self
            .inner
            .flights
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        flights.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = flights.get(name).and_then(Weak::upgrade)
            && !existing.done.load(Ordering::Acquire)
        {
            return (existing, false);
        }
        let flight = Arc::new(Flight::new());
        flights.insert(name.to_owned(), Arc::downgrade(&flight));
        (flight, true)
    }
}

async fn wait_flight(flight: &Arc<Flight>) -> Outcome {
    let mut rx = flight.tx.subscribe();
    loop {
        let current = rx.borrow_and_update().clone();
        if let Some(outcome) = current {
            return outcome;
        }
        if rx.changed().await.is_err() {
            return Err(ArtError::BadGateway);
        }
    }
}

impl Inner {
    fn lock_accounting(&self) -> std::sync::MutexGuard<'_, ()> {
        self.accounting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn hit(&self, path: &Path, mime: &'static str) -> Option<Arc<Image>> {
        let _guard = self.lock_accounting();
        self.hit_locked(path, mime)
    }

    fn hit_locked(&self, path: &Path, mime: &'static str) -> Option<Arc<Image>> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BYTES as u64 {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        if bytes.is_empty() || bytes.len() > MAX_BYTES || sniff(&bytes) != Some(mime) {
            return None;
        }
        touch(path);
        Some(Arc::new(Image {
            bytes: Bytes::from(bytes),
            mime,
        }))
    }

    async fn fetch_and_store(
        self: &Arc<Self>,
        name: String,
        path: PathBuf,
        size: &'static str,
        filename: &str,
        mime: &'static str,
    ) -> Outcome {
        // Bound queued disk work too. Only the leader reads or publishes bytes.
        let queue_permit = match self.queue.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => return Err(ArtError::Busy),
        };
        let inner = self.clone();
        let hit_path = path.clone();
        if let Some(image) = tokio::task::spawn_blocking(move || inner.hit(&hit_path, mime))
            .await
            .map_err(|_| ArtError::BadGateway)?
        {
            return Ok(image);
        }
        let slot =
            match tokio::time::timeout(self.timeouts.total, self.slots.clone().acquire_owned())
                .await
            {
                Ok(Ok(slot)) => slot,
                Ok(Err(_)) => return Err(ArtError::BadGateway),
                Err(_) => return Err(ArtError::Timeout),
            };
        drop(queue_permit);
        let _slot = slot;

        let bytes = self.download(size, filename, mime).await?;
        let inner = self.clone();
        let cached = bytes.clone();
        tokio::task::spawn_blocking(move || inner.publish(&name, &path, &cached))
            .await
            .map_err(|_| ArtError::BadGateway)?;
        Ok(Arc::new(Image { bytes, mime }))
    }

    async fn download(
        &self,
        size: &'static str,
        filename: &str,
        mime: &'static str,
    ) -> Result<Bytes, ArtError> {
        let url = format!("{}/{size}/{filename}", self.base);
        let request = async {
            let response = self.client.get(&url).send().await.map_err(map_reqwest)?;
            let status = response.status();
            if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
                return Err(ArtError::NotFound);
            }
            if status != StatusCode::OK {
                return Err(ArtError::BadGateway);
            }
            if response
                .content_length()
                .is_some_and(|len| len > MAX_BYTES as u64)
            {
                return Err(ArtError::BadGateway);
            }
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            let declared = content_type.split(';').next().unwrap_or_default().trim();
            if !declared.eq_ignore_ascii_case(mime) {
                return Err(ArtError::BadGateway);
            }

            let mut bytes = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(map_reqwest)?;
                if chunk.len() > MAX_BYTES - bytes.len() {
                    return Err(ArtError::BadGateway);
                }
                bytes.extend_from_slice(&chunk);
            }
            if bytes.is_empty() || sniff(&bytes) != Some(mime) {
                return Err(ArtError::BadGateway);
            }
            Ok(Bytes::from(bytes))
        };
        match tokio::time::timeout(self.timeouts.total, request).await {
            Ok(result) => result,
            Err(_) => Err(ArtError::Timeout),
        }
    }

    /// Publish validated bytes atomically when the cache budget allows it. Failures are soft:
    /// the caller still serves the validated bytes without caching them.
    fn publish(&self, name: &str, path: &Path, bytes: &[u8]) {
        if bytes.len() as u64 > self.limits.bytes || self.limits.entries == 0 {
            return;
        }
        let tmp = self.dir.join(format!(
            "{TEMP_PREFIX}{}{TEMP_SUFFIX}",
            uuid::Uuid::new_v4()
        ));
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => file,
            Err(_) => return,
        };
        if file.write_all(bytes).is_err() {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        drop(file);

        let guard = self.lock_accounting();
        if !self.make_room_locked(name, bytes.len() as u64) {
            drop(guard);
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        let published = std::fs::rename(&tmp, path).is_ok();
        drop(guard);
        if !published {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    fn make_room_locked(&self, name: &str, new_size: u64) -> bool {
        let Ok(mut entries) = self.scan_entries(Some(name)) else {
            return false;
        };
        let mut total: u64 = entries.iter().map(|entry| entry.2).sum();
        let mut count = entries.len();
        entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, entry_name, len) in entries {
            if total + new_size <= self.limits.bytes && count < self.limits.entries {
                break;
            }
            if std::fs::remove_file(self.dir.join(&entry_name)).is_ok() {
                total = total.saturating_sub(len);
                count = count.saturating_sub(1);
            }
        }
        total + new_size <= self.limits.bytes && count < self.limits.entries
    }

    /// Remove abandoned temp files and enforce both cache limits on startup.
    fn recover(&self) -> anyhow::Result<()> {
        let _guard = self.lock_accounting();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = match entry.file_name().into_string() {
                Ok(name) => name,
                Err(_) => continue,
            };
            let path = entry.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            if !meta.is_file() {
                continue;
            }
            if is_temp_name(&name) {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(err).with_context(|| format!("remove temp file {name}"));
                    }
                }
            }
        }

        let mut entries = self.scan_entries(None)?;
        let mut total: u64 = entries.iter().map(|entry| entry.2).sum();
        let mut count = entries.len();
        entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, name, len) in entries {
            if total <= self.limits.bytes && count <= self.limits.entries {
                break;
            }
            match std::fs::remove_file(self.dir.join(&name)) {
                Ok(()) => {
                    total = total.saturating_sub(len);
                    count = count.saturating_sub(1);
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    total = total.saturating_sub(len);
                    count = count.saturating_sub(1);
                }
                Err(err) => return Err(err).with_context(|| format!("trim cached image {name}")),
            }
        }
        Ok(())
    }

    fn scan_entries(
        &self,
        exclude: Option<&str>,
    ) -> std::io::Result<Vec<(SystemTime, String, u64)>> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if exclude == Some(name.as_str()) || !valid_cache_name(&name) {
                continue;
            }
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if !meta.is_file() {
                continue;
            }
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            entries.push((mtime, name, meta.len()));
        }
        Ok(entries)
    }
}

fn touch(path: &Path) {
    if let Ok(file) = std::fs::OpenOptions::new().read(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn map_reqwest(error: reqwest::Error) -> ArtError {
    if error.is_timeout() {
        ArtError::Timeout
    } else {
        ArtError::BadGateway
    }
}

fn serve(image: &Image) -> Response {
    let headers = [
        (header::CONTENT_TYPE, image.mime),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    (headers, image.bytes.clone()).into_response()
}

fn parse_target(uri: &Uri) -> Result<(&'static str, &str, &'static str), ArtError> {
    let Some(path_and_query) = uri.path_and_query() else {
        return Err(ArtError::BadRequest);
    };
    // Even an empty `?` is a query and is refused.
    if path_and_query.query().is_some() {
        return Err(ArtError::BadRequest);
    }
    parse_path(uri.path())
}

fn parse_path(path: &str) -> Result<(&'static str, &str, &'static str), ArtError> {
    if path.contains('%')
        || path.contains('\\')
        || path.contains("..")
        || path.contains('?')
        || path.contains('#')
    {
        return Err(ArtError::BadRequest);
    }
    let rest = path
        .strip_prefix("/seerr/image/")
        .ok_or(ArtError::BadRequest)?;
    let mut segments = rest.split('/');
    let (Some(size_raw), Some(filename), None) =
        (segments.next(), segments.next(), segments.next())
    else {
        return Err(ArtError::BadRequest);
    };
    if size_raw.is_empty() || filename.is_empty() {
        return Err(ArtError::BadRequest);
    }
    let size = SIZES
        .iter()
        .find(|candidate| **candidate == size_raw)
        .copied()
        .ok_or(ArtError::BadRequest)?;
    let mime = validate_filename(filename).ok_or(ArtError::BadRequest)?;
    Ok((size, filename, mime))
}

fn validate_filename(filename: &str) -> Option<&'static str> {
    if filename.is_empty() || filename.len() > 128 || filename.contains("..") {
        return None;
    }
    if !filename
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
    {
        return None;
    }
    let (stem, extension) = filename.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    match extension {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn cache_name(size: &str, filename: &str) -> String {
    format!("{size}_{filename}")
}

fn valid_cache_name(name: &str) -> bool {
    let Some((size, filename)) = name.split_once('_') else {
        return false;
    };
    SIZES.contains(&size) && validate_filename(filename).is_some()
}

fn is_temp_name(name: &str) -> bool {
    name.starts_with(TEMP_PREFIX) && name.ends_with(TEMP_SUFFIX)
}

fn sniff(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\xFF\xD8\xFF") {
        Some("image/jpeg")
    } else if data.starts_with(b"\x89PNG\r\n\x1A\n") {
        Some("image/png")
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// GET `/seerr/image/{size}/{filename}`.
pub(crate) async fn image(
    State(state): State<Arc<AppState>>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    state.seerr_art.handle(&uri).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;

    const JPEG: &[u8] = b"\xFF\xD8\xFF\xE0test";
    const PNG: &[u8] = b"\x89PNG\r\n\x1A\nrest";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("rf-seerr-art-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> PathBuf {
            self.0.join("seerr-art")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Server {
        base: String,
        task: tokio::task::JoinHandle<()>,
    }

    impl Server {
        async fn start(router: Router) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            });
            Self {
                base: format!("http://{addr}/t/p"),
                task,
            }
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn test_art(dir: PathBuf, base: &str, limits: Limits, timeouts: Timeouts) -> SeerrArt {
        SeerrArt::build(dir, base.to_owned(), limits, timeouts, false).unwrap()
    }

    fn uri(path: &str) -> Uri {
        path.parse().unwrap()
    }

    async fn body_status(response: Response) -> (StatusCode, HeaderMap, Bytes) {
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap();
        (status, headers, body)
    }

    #[test]
    fn validates_raw_targets_and_filenames() {
        for bad in [
            "/seerr/image",
            "/seerr/image/",
            "/seerr/image/w500",
            "/seerr/image/w500/",
            "/seerr/image/w500/a.jpg/extra",
            "/seerr/image/w500//a.jpg",
            "/seerr/image//w500/a.jpg",
            "/seerr/image/w999/a.jpg",
            "/seerr/image/W500/a.jpg",
            "/seerr/image/w500/a.txt",
            "/seerr/image/w500/a.JPG",
            "/seerr/image/w500/a.jpg?",
            "/seerr/image/w500/a.jpg?x=1",
            "/seerr/image/w500/%2e%2e.jpg",
            "/seerr/image/w500/a%2fb.jpg",
            "/seerr/image/w500/a\\b.jpg",
            "/seerr/image/w500/../a.jpg",
            "/seerr/image/w500/a..jpg",
            "/seerr/image/w500/.jpg",
        ] {
            let parsed = bad.parse::<Uri>().ok();
            let result = match parsed {
                Some(uri) => parse_target(&uri).map(|_| ()),
                None => parse_path(bad).map(|_| ()),
            };
            assert!(result.is_err(), "accepted {bad:?}");
        }
        let long = format!("{}.jpg", "a".repeat(125));
        assert!(validate_filename(&long).is_none());
        assert_eq!(validate_filename("a.jpg"), Some("image/jpeg"));
        assert_eq!(validate_filename("A_b-1.jpeg"), Some("image/jpeg"));
        assert_eq!(validate_filename("x.png"), Some("image/png"));
        assert_eq!(validate_filename("x.webp"), Some("image/webp"));
        assert!(validate_filename("a\\b.jpg").is_none());
        assert!(validate_filename("a%20b.jpg").is_none());
        assert!(valid_cache_name("w500_a.jpg"));
        assert!(!valid_cache_name("w500_a..jpg"));
        assert!(!valid_cache_name("w999_a.jpg"));
        assert!(!is_temp_name("w500_a.jpg"));
        assert_eq!(sniff(JPEG), Some("image/jpeg"));
        assert_eq!(sniff(PNG), Some("image/png"));
        assert_eq!(sniff(b"RIFFxxxxWEBP"), Some("image/webp"));
        assert_eq!(sniff(b"short"), None);
        assert!(parse_path("/seerr/image/w500/a.jpg#frag").is_err());
    }

    #[tokio::test]
    async fn invalid_requests_make_no_outbound_call() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let router = Router::new().fallback(move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], JPEG)
            }
        });
        let server = Server::start(router).await;
        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits::default(),
            Timeouts::default(),
        );

        let targets = [
            "/seerr/image/w500/poster.jpg?",
            "/seerr/image/w500/poster.jpg?cache=1",
            "/seerr/image/w500/%2e%2e.jpg",
            "/seerr/image/w500/poster.jpg/more",
            "/seerr/image/w999/poster.jpg",
            "/seerr/image/w500/poster.txt",
            "/seerr/image/w500/a..jpg",
            "/seerr/image/w500/..",
            "/seerr/image/w500/",
            "/seerr/image/",
        ];
        for target in targets {
            let response = art.handle(&uri(target)).await;
            let (status, _, body) = body_status(response).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{target}");
            let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(parsed["code"], "invalid_image");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn serves_signature_checked_cache_hit_and_refreshes_mtime() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen_paths = Arc::new(Mutex::new(Vec::new()));
        let seen_headers = Arc::new(Mutex::new(Vec::new()));
        let handler = {
            let calls = calls.clone();
            let seen_paths = seen_paths.clone();
            let seen_headers = seen_headers.clone();
            move |uri: Uri, headers: HeaderMap| {
                let calls = calls.clone();
                let seen_paths = seen_paths.clone();
                let seen_headers = seen_headers.clone();
                async move {
                    assert!(uri.query().is_none());
                    calls.fetch_add(1, Ordering::SeqCst);
                    seen_paths.lock().unwrap().push(uri.path().to_owned());
                    seen_headers.lock().unwrap().push(headers);
                    (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], JPEG)
                }
            }
        };
        let router = Router::new().fallback(handler);
        let server = Server::start(router).await;
        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits::default(),
            Timeouts::default(),
        );

        let target = "/seerr/image/w500/poster.jpg";
        let response = art.handle(&uri(target)).await;
        let (status, headers, body) = body_status(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(body.as_ref(), JPEG);

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        {
            let paths = seen_paths.lock().unwrap();
            assert_eq!(paths.as_slice(), ["/t/p/w500/poster.jpg"]);
            let headers = &seen_headers.lock().unwrap()[0];
            for name in [
                header::AUTHORIZATION,
                header::COOKIE,
                header::PROXY_AUTHORIZATION,
                header::FORWARDED,
            ] {
                assert!(!headers.contains_key(&name), "forwarded {name}");
            }
            assert!(!headers.contains_key("x-forwarded-for"));
            assert!(!headers.contains_key("x-api-key"));
        }

        let cached = temp.path().join("w500_poster.jpg");
        assert!(cached.exists());
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&cached)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let response = art.handle(&uri(target)).await;
        let (status, _, body) = body_status(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), JPEG);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let touched = std::fs::metadata(&cached).unwrap().modified().unwrap();
        assert!(touched > old);

        // A cached file with the wrong signature is not served.
        std::fs::write(&cached, b"not an image").unwrap();
        let response = art.handle(&uri(target)).await;
        let (status, _, body) = body_status(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), JPEG);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn maps_upstream_failures_and_never_caches_them() {
        async fn run(
            status: StatusCode,
            content_type: &'static str,
            body: &'static [u8],
            location: Option<&'static str>,
            target: &'static str,
        ) -> (StatusCode, u64) {
            let calls = Arc::new(AtomicUsize::new(0));
            let counter = calls.clone();
            let router = Router::new().fallback(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let mut response =
                        (status, [(header::CONTENT_TYPE, content_type)], body).into_response();
                    if let Some(location) = location {
                        response
                            .headers_mut()
                            .insert(header::LOCATION, location.parse().unwrap());
                    }
                    response
                }
            });
            let server = Server::start(router).await;
            let temp = TempDir::new();
            let art = test_art(
                temp.path(),
                &server.base,
                Limits::default(),
                Timeouts::default(),
            );
            let response = art.handle(&uri(target)).await;
            let (got, _, _) = body_status(response).await;
            (
                got,
                std::fs::read_dir(temp.path()).unwrap().flatten().count() as u64,
            )
        }

        let target = "/seerr/image/w500/poster.jpg";
        assert_eq!(
            run(StatusCode::NOT_FOUND, "text/plain", b"", None, target)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            run(StatusCode::GONE, "text/plain", b"", None, target)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            run(
                StatusCode::FOUND,
                "image/jpeg",
                JPEG,
                Some("https://image.tmdb.org/t/p/w500/other.jpg"),
                target
            )
            .await
            .0,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            run(
                StatusCode::INTERNAL_SERVER_ERROR,
                "image/jpeg",
                JPEG,
                None,
                target
            )
            .await
            .0,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            run(StatusCode::OK, "text/html", JPEG, None, target).await.0,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            run(StatusCode::OK, "image/jpeg", b"not an image", None, target)
                .await
                .0,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            run(StatusCode::OK, "image/jpeg", b"", None, target).await.0,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            run(StatusCode::OK, "image/png", JPEG, None, target).await.0,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            run(
                StatusCode::OK,
                "image/jpeg",
                JPEG,
                None,
                "/seerr/image/w500/poster.png"
            )
            .await
            .0,
            StatusCode::BAD_GATEWAY
        );
        let (got, files) = run(StatusCode::NOT_FOUND, "text/plain", b"", None, target).await;
        assert_eq!(got, StatusCode::NOT_FOUND);
        assert_eq!(files, 0);
    }

    #[tokio::test]
    async fn maps_timeouts() {
        let router = Router::new().fallback(|| async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], JPEG)
        });
        let server = Server::start(router).await;
        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits::default(),
            Timeouts {
                connect: Duration::from_millis(50),
                total: Duration::from_millis(100),
            },
        );
        let response = art.handle(&uri("/seerr/image/w500/poster.jpg")).await;
        let (status, _, body) = body_status(response).await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["code"], "image_timeout");
    }

    #[tokio::test]
    async fn rejects_declared_and_streamed_oversized_bodies() {
        let huge = vec![0xFFu8, 0xD8, 0xFF];
        let body = vec![0u8; MAX_BYTES + 1];
        let mut declared = huge.clone();
        declared.extend_from_slice(&body[..MAX_BYTES]);
        let declared = Bytes::from(declared);
        let router = Router::new().route(
            "/t/p/{*rest}",
            get(move || {
                let declared = declared.clone();
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "image/jpeg")],
                        declared,
                    )
                }
            }),
        );
        let server = Server::start(router).await;
        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits::default(),
            Timeouts::default(),
        );
        let response = art.handle(&uri("/seerr/image/w500/poster.jpg")).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);

        // No declared Content-Length: the streaming cap still applies.
        let chunk = Bytes::from(vec![0u8; 3 * 1024 * 1024]);
        let first = Bytes::from_static(JPEG);
        let router = Router::new().route(
            "/t/p/{*rest}",
            get(move || {
                let chunk = chunk.clone();
                let first = first.clone();
                async move {
                    let (tx, rx) = tokio::sync::mpsc::channel(4);
                    tokio::spawn(async move {
                        let _ = tx.send(Ok::<Bytes, std::io::Error>(first)).await;
                        for _ in 0..3 {
                            let _ = tx.send(Ok(chunk.clone())).await;
                        }
                    });
                    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "image/jpeg")],
                        Body::from_stream(stream),
                    )
                        .into_response()
                }
            }),
        );
        let server = Server::start(router).await;
        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits::default(),
            Timeouts::default(),
        );
        let response = art.handle(&uri("/seerr/image/w500/poster.jpg")).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn single_flight_shares_bytes_and_typed_failures() {
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let router = Router::new().fallback({
            let calls = calls.clone();
            let started = started.clone();
            let release = release.clone();
            move || {
                let calls = calls.clone();
                let started = started.clone();
                let release = release.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    release.notified().await;
                    (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], JPEG)
                }
            }
        });
        let server = Server::start(router).await;
        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits::default(),
            Timeouts::default(),
        );
        let mut tasks = Vec::new();
        for _ in 0..5 {
            let art = art.clone();
            tasks.push(tokio::spawn(async move {
                let response = art.handle(&uri("/seerr/image/w500/poster.jpg")).await;
                body_status(response).await
            }));
        }
        started.notified().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        release.notify_waiters();
        for task in tasks {
            let (status, _, body) = task.await.unwrap();
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body.as_ref(), JPEG);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // A 404 is shared with in-flight waiters as 404, not flattened to 502, and not cached.
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let released = Arc::new(AtomicBool::new(false));
        let router = Router::new().fallback({
            let calls = calls.clone();
            let started = started.clone();
            let release = release.clone();
            let released = released.clone();
            move || {
                let calls = calls.clone();
                let started = started.clone();
                let release = release.clone();
                let released = released.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    if !released.load(Ordering::SeqCst) {
                        release.notified().await;
                    }
                    StatusCode::NOT_FOUND
                }
            }
        });
        let server = Server::start(router).await;
        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits::default(),
            Timeouts::default(),
        );
        let mut tasks = Vec::new();
        for _ in 0..2 {
            let art = art.clone();
            tasks.push(tokio::spawn(async move {
                art.handle(&uri("/seerr/image/w500/missing.jpg"))
                    .await
                    .status()
            }));
        }
        started.notified().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        released.store(true, Ordering::SeqCst);
        release.notify_waiters();
        for task in tasks {
            assert_eq!(task.await.unwrap(), StatusCode::NOT_FOUND);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let response = art.handle(&uri("/seerr/image/w500/missing.jpg")).await;
        let (status, _, _) = body_status(response).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn detached_leader_finishes_after_caller_disconnect() {
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let router = Router::new().fallback({
            let calls = calls.clone();
            let started = started.clone();
            let release = release.clone();
            move || {
                let calls = calls.clone();
                let started = started.clone();
                let release = release.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    release.notified().await;
                    (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], JPEG)
                }
            }
        });
        let server = Server::start(router).await;
        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits::default(),
            Timeouts::default(),
        );
        let caller = {
            let art = art.clone();
            tokio::spawn(async move {
                let _ = art.handle(&uri("/seerr/image/w500/poster.jpg")).await;
            })
        };
        started.notified().await;
        caller.abort();
        let _ = caller.await;
        release.notify_waiters();

        let cached = temp.path().join("w500_poster.jpg");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !cached.exists() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(cached.exists(), "detached download did not publish");
        assert_eq!(std::fs::read(&cached).unwrap(), JPEG);

        let response = art.handle(&uri("/seerr/image/w500/poster.jpg")).await;
        let (status, _, body) = body_status(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), JPEG);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn enforces_entry_and_byte_limits_and_serves_uncached_when_full() {
        let router = Router::new()
            .fallback(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], JPEG) });
        let server = Server::start(router).await;

        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits {
                bytes: u64::MAX,
                entries: 2,
            },
            Timeouts::default(),
        );
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            let response = art.handle(&uri(&format!("/seerr/image/w500/{name}"))).await;
            assert_eq!(response.status(), StatusCode::OK);
        }
        let mut names: Vec<String> = std::fs::read_dir(temp.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["w500_b.jpg", "w500_c.jpg"]);

        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits {
                bytes: 10,
                entries: 100,
            },
            Timeouts::default(),
        );
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            let response = art.handle(&uri(&format!("/seerr/image/w500/{name}"))).await;
            assert_eq!(response.status(), StatusCode::OK);
        }
        let names: Vec<String> = std::fs::read_dir(temp.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["w500_c.jpg"]);

        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits {
                bytes: 1024,
                entries: 0,
            },
            Timeouts::default(),
        );
        let response = art.handle(&uri("/seerr/image/w500/poster.jpg")).await;
        let (status, _, body) = body_status(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), JPEG);
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn startup_cleans_temps_ignores_symlinks_and_enforces_limits() {
        let temp = TempDir::new();
        let dir = temp.path();
        let art = || {
            SeerrArt::build(
                dir.clone(),
                ORIGIN.to_owned(),
                Limits::default(),
                Timeouts::default(),
                false,
            )
            .unwrap()
        };
        let _ = art();

        std::fs::write(dir.join(".seerr-art-abandoned.tmp"), b"temp").unwrap();
        std::fs::write(dir.join("unrelated.txt"), b"keep").unwrap();
        for (name, secs) in [
            ("w500_one.jpg", 100),
            ("w500_two.jpg", 200),
            ("w500_three.jpg", 300),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, b"1234").unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap();
        }
        #[cfg(unix)]
        let link = dir.join("w500_link.jpg");
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("unrelated.txt"), &link).unwrap();

        let _art = SeerrArt::build(
            dir.clone(),
            ORIGIN.to_owned(),
            Limits {
                bytes: 100,
                entries: 2,
            },
            Timeouts::default(),
            false,
        )
        .unwrap();
        assert!(!dir.join(".seerr-art-abandoned.tmp").exists());
        assert!(dir.join("unrelated.txt").exists());
        assert!(!dir.join("w500_one.jpg").exists());
        assert!(dir.join("w500_two.jpg").exists());
        assert!(dir.join("w500_three.jpg").exists());
        #[cfg(unix)]
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // Startup also enforces the byte budget.
        let _art = SeerrArt::build(
            dir.clone(),
            ORIGIN.to_owned(),
            Limits {
                bytes: 6,
                entries: 100,
            },
            Timeouts::default(),
            false,
        )
        .unwrap();
        assert!(!dir.join("w500_two.jpg").exists());
        assert!(dir.join("w500_three.jpg").exists());
    }

    #[tokio::test]
    async fn caps_outbound_concurrency_and_bounds_the_queue() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let (gate_tx, gate_rx) = tokio::sync::watch::channel(false);
        let router = Router::new().fallback({
            let active = active.clone();
            let max_active = max_active.clone();
            let gate = gate_rx.clone();
            move || {
                let active = active.clone();
                let max_active = max_active.clone();
                let mut gate = gate.clone();
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(now, Ordering::SeqCst);
                    loop {
                        let released = *gate.borrow();
                        if released {
                            break;
                        }
                        if gate.changed().await.is_err() {
                            break;
                        }
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                    (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], JPEG)
                }
            }
        });
        let server = Server::start(router).await;
        let temp = TempDir::new();
        let art = test_art(
            temp.path(),
            &server.base,
            Limits::default(),
            Timeouts {
                connect: Duration::from_secs(1),
                total: Duration::from_secs(5),
            },
        );

        let mut running = Vec::new();
        for idx in 0..4 {
            let art = art.clone();
            running.push(tokio::spawn(async move {
                art.handle(&uri(&format!("/seerr/image/w500/a{idx}.jpg")))
                    .await
                    .status()
            }));
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while active.load(Ordering::SeqCst) < 4 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(active.load(Ordering::SeqCst), 4);

        let mut queued = Vec::new();
        for idx in 0..QUEUE_SLOTS {
            let art = art.clone();
            queued.push(tokio::spawn(async move {
                art.handle(&uri(&format!("/seerr/image/w500/q{idx}.jpg")))
                    .await
                    .status()
            }));
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while art.inner.queue.available_permits() > 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(art.inner.queue.available_permits(), 0);
        let overflow = art.handle(&uri("/seerr/image/w500/overflow.jpg")).await;
        assert_eq!(overflow.status(), StatusCode::SERVICE_UNAVAILABLE);
        let _ = gate_tx.send_replace(true);

        for task in running.into_iter().chain(queued) {
            assert_eq!(task.await.unwrap(), StatusCode::OK);
        }
        assert!(max_active.load(Ordering::SeqCst) <= DOWNLOAD_SLOTS);
    }
}
