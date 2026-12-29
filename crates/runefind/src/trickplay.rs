//! Timeline hover previews: Jellyfin trickplay frames when available, otherwise
//! short-lived ffmpeg keyframe grabs cached under `<cache>/trickplay`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime};

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use tokio::process::Command;
use tokio::sync::{OnceCell, Semaphore};

use runefin_core::JellyfinClient;
use runefin_core::models::{MediaItem, TrickplayInfo};

use crate::AppState;

/// Whole trickplay cache budget. Eviction happens on every write.
const CACHE_BYTES: u64 = 256 * 1024 * 1024;
/// Upper bound for any single cached JPEG (also bounds memory reads).
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// At most this many ffmpeg processes (crops and fallback grabs) run at once.
const MAX_FFMPEG_JOBS: usize = 2;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(12);
const CACHE_CONTROL: &str = "public, max-age=604800";
const TEMP_PREFIX: &str = ".tmp-";
const JPEG_MAGIC: &[u8] = b"\xFF\xD8\xFF";

/// Handle to the daemon's cached timeline preview generator.
pub(crate) struct Trickplay {
    cache: Arc<Cache>,
    flights: Mutex<HashMap<PathBuf, Weak<Flight>>>,
    ffmpeg: Semaphore,
}

struct Cache {
    root: PathBuf,
    limit: u64,
    lock: Mutex<()>,
}

type Flight = OnceCell<Result<axum::body::Bytes, PreviewError>>;

impl Trickplay {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self::with_limit(root, CACHE_BYTES)
    }

    fn with_limit(root: PathBuf, cache_bytes: u64) -> Self {
        if let Err(error) = std::fs::create_dir_all(&root) {
            tracing::warn!(path = %root.display(), %error, "could not create trickplay cache");
        }
        Self {
            cache: Arc::new(Cache {
                root,
                limit: cache_bytes,
                lock: Mutex::default(),
            }),
            flights: Mutex::default(),
            ffmpeg: Semaphore::new(MAX_FFMPEG_JOBS),
        }
    }

    async fn frame(
        &self,
        jf: Option<&JellyfinClient>,
        item: &MediaItem,
        cache_id: &str,
        info: &TrickplayInfo,
        plan: &FramePlan,
    ) -> Result<axum::body::Bytes, PreviewError> {
        let path = frame_cache_path(&self.cache.root, cache_id, info, plan);
        self.coalesce(path, async {
            let tile = self.tile(jf, item, cache_id, info, plan.tile_index).await?;
            self.crop(cache_id, info, plan, &tile).await
        })
        .await
    }

    async fn tile(
        &self,
        jf: Option<&JellyfinClient>,
        item: &MediaItem,
        cache_id: &str,
        info: &TrickplayInfo,
        tile_index: u32,
    ) -> Result<axum::body::Bytes, PreviewError> {
        let path = tile_cache_path(&self.cache.root, cache_id, info, tile_index);
        self.coalesce(path.clone(), async {
            let fetched = jf
                .ok_or(PreviewError::Unavailable)?
                .fetch_trickplay_tile(&item.id, &info.media_source_id, info.width, tile_index)
                .await
                .map_err(|error| {
                    tracing::debug!(item_id = %item.id, %error, "trickplay tile fetch failed");
                    PreviewError::Unavailable
                })?;
            if fetched.is_empty() || fetched.len() as u64 > MAX_FILE_BYTES || !is_jpeg(&fetched) {
                return Err(PreviewError::Unavailable);
            }
            let bytes = axum::body::Bytes::from(fetched);
            // A soft cache failure still lets the crop run from a temporary input.
            let _ = self.publish_bytes(path, bytes.clone()).await;
            Ok(bytes)
        })
        .await
    }

    async fn crop(
        &self,
        cache_id: &str,
        info: &TrickplayInfo,
        plan: &FramePlan,
        tile: &[u8],
    ) -> Result<axum::body::Bytes, PreviewError> {
        let frames = self.cache.root.join("frames").join(cache_id);
        std::fs::create_dir_all(&frames).map_err(|_| PreviewError::Unavailable)?;
        let mut output =
            TempPath::new(frames.join(format!("{TEMP_PREFIX}{}.jpg", uuid::Uuid::new_v4())));

        let cached_tile = tile_cache_path(&self.cache.root, cache_id, info, plan.tile_index);
        let tile_is_cached = std::fs::metadata(&cached_tile)
            .map(|meta| meta.is_file() && meta.len() == tile.len() as u64)
            .unwrap_or(false);
        let mut input_guard = None;
        let input = if tile_is_cached {
            cached_tile
        } else {
            let temp =
                TempPath::new(frames.join(format!("{TEMP_PREFIX}{}-in.jpg", uuid::Uuid::new_v4())));
            std::fs::write(temp.path(), tile).map_err(|_| PreviewError::Unavailable)?;
            let path = temp.path().to_path_buf();
            input_guard = Some(temp);
            path
        };

        let mut cmd = Command::new("ffmpeg");
        cmd.kill_on_drop(true)
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-i")
            .arg(&input)
            .arg("-frames:v")
            .arg("1")
            .arg("-vf")
            .arg(format!(
                "crop={}:{}:{}:{}",
                info.width, info.height, plan.x, plan.y
            ))
            .arg("-q:v")
            .arg("4")
            .arg("-y")
            .arg(output.path());
        self.run_ffmpeg(&mut cmd).await?;

        let bytes = read_output(output.path())?;
        let dest = frame_cache_path(&self.cache.root, cache_id, info, plan);
        if self.publish_file(output.path(), dest).await {
            output.disarm();
        }
        drop(input_guard);
        Ok(bytes)
    }

    async fn fallback(
        &self,
        state: &AppState,
        item: &MediaItem,
        cache_id: &str,
        t: f64,
    ) -> Result<axum::body::Bytes, PreviewError> {
        let (_, bucket) = fallback_bucket(t, item.runtime_secs);
        let path = fallback_cache_path(&self.cache.root, cache_id, bucket);
        self.coalesce(path.clone(), async {
            let source = fallback_source(state, item).await;
            let dir = self.cache.root.join(cache_id);
            std::fs::create_dir_all(&dir).map_err(|_| PreviewError::Unavailable)?;
            let mut output =
                TempPath::new(dir.join(format!("{TEMP_PREFIX}{}.jpg", uuid::Uuid::new_v4())));

            let mut cmd = Command::new("ffmpeg");
            cmd.kill_on_drop(true)
                .arg("-hide_banner")
                .arg("-loglevel")
                .arg("error")
                .arg("-noaccurate_seek")
                .arg("-ss")
                .arg(bucket.to_string())
                .arg("-i")
                .arg(&source)
                .arg("-frames:v")
                .arg("1")
                .arg("-vf")
                .arg("scale=320:-2")
                .arg("-q:v")
                .arg("5")
                .arg("-y")
                .arg(output.path());
            self.run_ffmpeg(&mut cmd).await?;

            let bytes = read_output(output.path())?;
            if self.publish_file(output.path(), path).await {
                output.disarm();
            }
            Ok(bytes)
        })
        .await
    }

    fn flight(&self, key: &Path) -> Arc<Flight> {
        let mut flights = self
            .flights
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        flights.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = flights.get(key).and_then(Weak::upgrade) {
            return existing;
        }
        let flight = Arc::new(Flight::new());
        flights.insert(key.to_owned(), Arc::downgrade(&flight));
        flight
    }

    async fn coalesce<F>(&self, path: PathBuf, work: F) -> Result<axum::body::Bytes, PreviewError>
    where
        F: Future<Output = Result<axum::body::Bytes, PreviewError>>,
    {
        // If the first hover is cancelled, a remaining waiter takes over.
        self.flight(&path)
            .get_or_init(|| async {
                if let Ok(Some(bytes)) =
                    tokio::task::spawn_blocking(move || read_cache_sync(&path)).await
                {
                    return Ok(bytes);
                }
                work.await
            })
            .await
            .clone()
    }

    async fn publish_bytes(&self, path: PathBuf, bytes: axum::body::Bytes) -> bool {
        let cache = self.cache.clone();
        tokio::task::spawn_blocking(move || cache.publish_bytes_sync(&path, &bytes))
            .await
            .unwrap_or(false)
    }

    async fn publish_file(&self, tmp: &Path, dest: PathBuf) -> bool {
        let cache = self.cache.clone();
        let tmp = tmp.to_path_buf();
        tokio::task::spawn_blocking(move || cache.publish_file_sync(&tmp, &dest))
            .await
            .unwrap_or(false)
    }

    async fn run_ffmpeg(&self, cmd: &mut Command) -> Result<(), PreviewError> {
        let _permit = self
            .ffmpeg
            .acquire()
            .await
            .map_err(|_| PreviewError::Unavailable)?;
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|error| {
            tracing::debug!(%error, "spawn ffmpeg");
            PreviewError::Unavailable
        })?;
        match tokio::time::timeout(FFMPEG_TIMEOUT, child.wait()).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => {
                tracing::debug!(%status, "ffmpeg exited unsuccessfully");
                Err(PreviewError::Unavailable)
            }
            Ok(Err(error)) => {
                tracing::debug!(%error, "wait for ffmpeg");
                Err(PreviewError::Unavailable)
            }
            Err(_) => {
                let _ = child.start_kill();
                tracing::debug!("ffmpeg timed out");
                Err(PreviewError::Unavailable)
            }
        }
    }
}

impl Cache {
    fn publish_bytes_sync(&self, dest: &Path, bytes: &[u8]) -> bool {
        if bytes.is_empty()
            || bytes.len() as u64 > MAX_FILE_BYTES
            || bytes.len() as u64 > self.limit
        {
            return false;
        }
        let Some(parent) = dest.parent() else {
            return false;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return false;
        }
        let tmp = parent.join(format!("{TEMP_PREFIX}{}.jpg", uuid::Uuid::new_v4()));
        let mut guard = TempPath::new(tmp);
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(guard.path())
        {
            Ok(file) => file,
            Err(_) => return false,
        };
        if std::io::Write::write_all(&mut file, bytes).is_err() {
            return false;
        }
        drop(file);
        if self.publish_file_sync(guard.path(), dest) {
            guard.disarm();
            true
        } else {
            false
        }
    }

    fn publish_file_sync(&self, tmp: &Path, dest: &Path) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(tmp) else {
            return false;
        };
        if !meta.is_file()
            || meta.len() == 0
            || meta.len() > MAX_FILE_BYTES
            || meta.len() > self.limit
        {
            return false;
        }
        let Some(parent) = dest.parent() else {
            return false;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return false;
        }
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !make_room(&self.root, self.limit, meta.len(), dest) {
            return false;
        }
        std::fs::rename(tmp, dest).is_ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewError {
    Unavailable,
}

struct TempPath {
    path: PathBuf,
    armed: bool,
}

impl TempPath {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FramePlan {
    index: u32,
    tile_index: u32,
    col: u32,
    row: u32,
    x: u64,
    y: u64,
}

fn thumbnail_index(t: f64, interval_ms: u32, max_index: u32) -> u32 {
    if interval_ms == 0 {
        return max_index;
    }
    let pos = (t * 1000.0) / f64::from(interval_ms);
    if !pos.is_finite() || pos >= f64::from(max_index) {
        return max_index;
    }
    let floored = pos.floor();
    if floored <= 0.0 {
        0
    } else {
        (floored as u32).min(max_index)
    }
}

fn frame_plan(t: f64, info: &TrickplayInfo) -> Option<FramePlan> {
    if info.interval_ms == 0
        || info.width == 0
        || info.height == 0
        || info.tile_width == 0
        || info.tile_height == 0
    {
        return None;
    }
    let per_tile = info.tile_width.checked_mul(info.tile_height)?;
    let max_index = info.thumbnail_count.saturating_sub(1);
    let index = thumbnail_index(t, info.interval_ms, max_index);
    let tile_index = index / per_tile;
    let within = index % per_tile;
    let col = within % info.tile_width;
    let row = within / info.tile_width;
    let x = u64::from(col).checked_mul(u64::from(info.width))?;
    let y = u64::from(row).checked_mul(u64::from(info.height))?;
    Some(FramePlan {
        index,
        tile_index,
        col,
        row,
        x,
        y,
    })
}

fn fallback_step(runtime_secs: f64) -> u64 {
    if runtime_secs > 0.0 && runtime_secs <= 2100.0 {
        5
    } else {
        10
    }
}

fn fallback_bucket(t: f64, runtime_secs: f64) -> (u64, u64) {
    let step = fallback_step(runtime_secs);
    let secs = if t.is_finite() && t >= 0.0 {
        t as u64
    } else {
        0
    };
    (step, (secs / step) * step)
}

fn valid_item_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn parse_time(raw: Option<&str>) -> Option<f64> {
    let t = raw?.parse::<f64>().ok()?;
    (t.is_finite() && !t.is_sign_negative()).then_some(t)
}

fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(JPEG_MAGIC)
}

fn read_output(path: &Path) -> Result<axum::body::Bytes, PreviewError> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| PreviewError::Unavailable)?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FILE_BYTES {
        return Err(PreviewError::Unavailable);
    }
    let data = std::fs::read(path).map_err(|_| PreviewError::Unavailable)?;
    if !is_jpeg(&data) {
        return Err(PreviewError::Unavailable);
    }
    Ok(axum::body::Bytes::from(data))
}

fn source_tag(source: &str) -> String {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn frame_cache_path(
    root: &Path,
    cache_id: &str,
    info: &TrickplayInfo,
    plan: &FramePlan,
) -> PathBuf {
    root.join("frames").join(cache_id).join(format!(
        "{}_{}_{}_{}_{}_{}_{}_{}_{}.jpg",
        source_tag(&info.media_source_id),
        info.width,
        info.height,
        info.tile_width,
        info.tile_height,
        plan.index,
        plan.tile_index,
        plan.col,
        plan.row
    ))
}

fn tile_cache_path(root: &Path, cache_id: &str, info: &TrickplayInfo, tile_index: u32) -> PathBuf {
    root.join("tiles")
        .join(cache_id)
        .join(source_tag(&info.media_source_id))
        .join(format!("{}_{tile_index}.jpg", info.width))
}

fn fallback_cache_path(root: &Path, cache_id: &str, bucket: u64) -> PathBuf {
    root.join(cache_id).join(format!("{bucket}.jpg"))
}

fn touch(path: &Path) {
    if let Ok(file) = std::fs::OpenOptions::new().read(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn read_cache_sync(path: &Path) -> Option<axum::body::Bytes> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let len = meta.len();
    if len == 0 || len > MAX_FILE_BYTES {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    if data.len() as u64 != len || !is_jpeg(&data) {
        return None;
    }
    touch(path);
    Some(axum::body::Bytes::from(data))
}

fn collect_cache_files(root: &Path) -> Vec<(SystemTime, PathBuf, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with(TEMP_PREFIX) {
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("jpg") {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((mtime, path, meta.len()));
        }
    }
    out
}

/// Evict least recently used cache files until `new_size` fits in `cap`.
/// The destination itself is excluded so replacing it does not count twice.
fn make_room(root: &Path, cap: u64, new_size: u64, keep: &Path) -> bool {
    if new_size > cap {
        return false;
    }
    let mut entries = collect_cache_files(root);
    entries.retain(|(_, path, _)| path != keep);
    let mut total = entries
        .iter()
        .map(|(_, _, len)| *len)
        .fold(0u64, u64::saturating_add);
    if total.saturating_add(new_size) <= cap {
        return true;
    }
    entries.sort_unstable();
    for (_, path, len) in entries {
        if total.saturating_add(new_size) <= cap {
            break;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => total = total.saturating_sub(len),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                total = total.saturating_sub(len);
            }
            Err(_) => {}
        }
    }
    total.saturating_add(new_size) <= cap
}

async fn fallback_source(state: &AppState, item: &MediaItem) -> OsString {
    let local = match state.db.lock() {
        Ok(db) => db
            .get_download(&item.id)
            .ok()
            .flatten()
            .and_then(|job| crate::proxy::intact_download(&job)),
        Err(_) => None,
    };
    if let Some(path) = local {
        return path.into_os_string();
    }
    let base = state.config.read().await.daemon_base_url();
    OsString::from(format!(
        "{base}/proxy/stream/{}",
        urlencoding::encode(&item.id)
    ))
}

fn load_item(state: &AppState, id: &str) -> anyhow::Result<Option<MediaItem>> {
    let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
    if let Some(item) = db.get_item(id)? {
        return Ok(Some(item));
    }
    let lower = id.to_ascii_lowercase();
    if lower != id {
        return db.get_item(&lower);
    }
    Ok(None)
}

#[derive(Deserialize)]
pub(crate) struct PreviewQuery {
    #[serde(default)]
    t: Option<String>,
}

fn jpeg_response(bytes: axum::body::Bytes) -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, CACHE_CONTROL),
        ],
        bytes,
    )
        .into_response()
}

fn error_response(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({ "error": message }))).into_response()
}

/// `GET /items/{id}/preview?t=<secs>`.
pub(crate) async fn preview(
    State(state): State<Arc<AppState>>,
    UrlPath(id): UrlPath<String>,
    Query(query): Query<PreviewQuery>,
) -> Response {
    if !valid_item_id(&id) {
        return error_response(StatusCode::BAD_REQUEST, "invalid item id");
    }
    let Some(t) = parse_time(query.t.as_deref()) else {
        return error_response(StatusCode::BAD_REQUEST, "invalid preview time");
    };
    let item = match load_item(&state, &id) {
        Ok(Some(item)) => item,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "item not found"),
        Err(error) => {
            tracing::warn!(%error, "trickplay item lookup failed");
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "could not read item");
        }
    };
    let cache_id = if valid_item_id(&item.id) {
        item.id.as_str()
    } else {
        id.as_str()
    };

    let jf = state.jellyfin.read().await.clone();
    if let Some(info) = item.trickplay.as_ref()
        && let Some(plan) = frame_plan(t, info)
    {
        match state
            .trickplay
            .frame(jf.as_ref(), &item, cache_id, info, &plan)
            .await
        {
            Ok(bytes) => return jpeg_response(bytes),
            Err(_) => {
                tracing::debug!(
                    item_id = cache_id,
                    "trickplay unavailable; using ffmpeg preview"
                );
            }
        }
    }

    match state.trickplay.fallback(&state, &item, cache_id, t).await {
        Ok(bytes) => jpeg_response(bytes),
        Err(_) => error_response(StatusCode::BAD_GATEWAY, "preview unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, header};
    use tower::ServiceExt;

    use crate::db::Db;
    use runefin_core::config::Config;

    fn info() -> TrickplayInfo {
        TrickplayInfo {
            width: 160,
            height: 90,
            tile_width: 4,
            tile_height: 3,
            thumbnail_count: 10,
            interval_ms: 2000,
            media_source_id: "source".into(),
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rf-trickplay-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn state_with(item: MediaItem, dir: &Path) -> Arc<AppState> {
        let mut db = Db::open_in_memory().unwrap();
        db.upsert_items_batch(&[item]).unwrap();
        AppState::isolated(Config::default(), db, dir.to_path_buf())
    }

    async fn get_preview(state: &Arc<AppState>, uri: &str) -> Response {
        let app = Router::new()
            .route("/items/{id}/preview", axum::routing::get(preview))
            .with_state(state.clone());
        let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        app.oneshot(request).await.unwrap()
    }

    #[test]
    fn thumbnail_and_tile_math_maps_time_to_crop() {
        let info = info();
        let plan = frame_plan(0.0, &info).unwrap();
        assert_eq!(
            (
                plan.index,
                plan.tile_index,
                plan.col,
                plan.row,
                plan.x,
                plan.y
            ),
            (0, 0, 0, 0, 0, 0)
        );

        let plan = frame_plan(1.999, &info).unwrap();
        assert_eq!((plan.index, plan.col, plan.row), (0, 0, 0));
        let plan = frame_plan(2.0, &info).unwrap();
        assert_eq!(
            (plan.index, plan.col, plan.row, plan.x, plan.y),
            (1, 1, 0, 160, 0)
        );
        let plan = frame_plan(8.0, &info).unwrap();
        assert_eq!(
            (plan.index, plan.col, plan.row, plan.x, plan.y),
            (4, 0, 1, 0, 90)
        );
        let mut wide = info.clone();
        wide.thumbnail_count = 100;
        let plan = frame_plan(24.0, &wide).unwrap();
        assert_eq!(
            (
                plan.index,
                plan.tile_index,
                plan.col,
                plan.row,
                plan.x,
                plan.y
            ),
            (12, 1, 0, 0, 0, 0)
        );

        // Clamped to thumbnail_count - 1 (9 of a 4x3 tile).
        let plan = frame_plan(1000.0, &info).unwrap();
        assert_eq!(
            (
                plan.index,
                plan.tile_index,
                plan.col,
                plan.row,
                plan.x,
                plan.y
            ),
            (9, 0, 1, 2, 160, 180)
        );
        let plan = frame_plan(1e300, &info).unwrap();
        assert_eq!(plan.index, 9);

        let mut empty = info.clone();
        empty.thumbnail_count = 0;
        let plan = frame_plan(50.0, &empty).unwrap();
        assert_eq!(
            (plan.index, plan.tile_index, plan.col, plan.row),
            (0, 0, 0, 0)
        );
    }

    #[test]
    fn invalid_trickplay_metadata_falls_back() {
        let base = info();
        for mutate in [
            (|i: &mut TrickplayInfo| i.interval_ms = 0) as fn(&mut TrickplayInfo),
            |i| i.width = 0,
            |i| i.height = 0,
            |i| i.tile_width = 0,
            |i| i.tile_height = 0,
        ] {
            let mut info = base.clone();
            mutate(&mut info);
            assert!(frame_plan(1.0, &info).is_none());
        }
        // tile_width * tile_height overflow is treated as unavailable, not a panic.
        let mut info = base;
        info.tile_width = u32::MAX;
        info.tile_height = 2;
        assert!(frame_plan(1.0, &info).is_none());
    }

    #[test]
    fn fallback_bucket_uses_runtime_step_and_clamps_safely() {
        assert_eq!(fallback_step(0.0), 10);
        assert_eq!(fallback_step(-5.0), 10);
        assert_eq!(fallback_step(f64::NAN), 10);
        assert_eq!(fallback_step(0.001), 5);
        assert_eq!(fallback_step(2100.0), 5);
        assert_eq!(fallback_step(2100.001), 10);

        assert_eq!(fallback_bucket(4.999, 120.0), (5, 0));
        assert_eq!(fallback_bucket(5.0, 120.0), (5, 5));
        assert_eq!(fallback_bucket(12.9, 120.0), (5, 10));
        assert_eq!(fallback_bucket(210.0, 2100.0), (5, 210));
        assert_eq!(fallback_bucket(9.9, 3000.0), (10, 0));
        assert_eq!(fallback_bucket(10.0, 3000.0), (10, 10));
        assert_eq!(fallback_bucket(211.0, 0.0), (10, 210));
        assert_eq!(fallback_bucket(1e300, 120.0), (5, (u64::MAX / 5) * 5));
    }

    #[test]
    fn preview_time_rejects_negative_nan_and_nonfinite() {
        assert_eq!(parse_time(Some("0")), Some(0.0));
        assert_eq!(parse_time(Some("12.5")), Some(12.5));
        for bad in [
            None,
            Some(""),
            Some("abc"),
            Some("-1"),
            Some("-0"),
            Some("-0.0"),
            Some("NaN"),
            Some("nan"),
            Some("inf"),
            Some("-inf"),
            Some("infinity"),
            Some("1e999"),
            Some(" 1"),
        ] {
            assert!(parse_time(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn strict_item_id_rejects_traversal_and_malformed_ids() {
        assert!(valid_item_id(&"a".repeat(32)));
        assert!(valid_item_id("0123456789abcdefABCDEF0123456789"));
        let mut bad = vec![
            String::new(),
            "..".into(),
            "../etc/passwd".into(),
            "/etc/passwd".into(),
            "a".repeat(31),
            "a".repeat(33),
            format!("{}g", "a".repeat(31)),
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".into(),
            "a/b".into(),
            "..%2f..%2fetc%2fpasswd".into(),
            "0123456789abcdef0123456789abcde.".into(),
            "\0".repeat(32),
        ];
        bad.push("a".repeat(36));
        for id in bad {
            assert!(!valid_item_id(&id), "{id:?}");
        }
    }

    #[tokio::test]
    async fn preview_rejects_traversal_unknown_items_and_bad_times() {
        let id = "0123456789abcdef0123456789abcdef";
        let dir = temp_dir("validate");
        let state = state_with(
            MediaItem {
                id: id.into(),
                runtime_secs: 120.0,
                ..Default::default()
            },
            &dir,
        );

        for uri in [
            "/items/../preview?t=1",
            "/items/..%2F..%2Fetc%2Fpasswd/preview?t=1",
            "/items/nothex/preview?t=1",
            "/items/0123456789abcdef0123456789abcde/preview?t=1",
            "/items/0123456789abcdef0123456789abcdeff/preview?t=1",
            "/items/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa/preview?t=1",
        ] {
            let response = get_preview(&state, uri).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
        }

        let unknown = "ffffffffffffffffffffffffffffffff";
        let response = get_preview(&state, &format!("/items/{unknown}/preview?t=1")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        for t in ["-1", "-0.0", "NaN", "inf", "-inf", "1e999", "abc", ""] {
            let response = get_preview(&state, &format!("/items/{id}/preview?t={t}")).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "t={t}");
        }
        let response = get_preview(&state, &format!("/items/{id}/preview")).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // Nothing was written for the rejected traversal attempts.
        let root = dir.join("trickplay");
        assert!(!root.join("..%2F..%2Fetc%2Fpasswd").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fallback_cache_hit_sets_image_headers() {
        let id = "0123456789abcdef0123456789abcdef";
        let dir = temp_dir("hit");
        let state = state_with(
            MediaItem {
                id: id.into(),
                runtime_secs: 120.0,
                ..Default::default()
            },
            &dir,
        );
        let cached = b"\xFF\xD8\xFF\xE0cached-preview";
        let path = dir.join("trickplay").join(id).join("10.jpg");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, cached).unwrap();

        let response = get_preview(&state, &format!("/items/{id}/preview?t=12.9")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/jpeg"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=604800"
        );
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(&body[..], cached);

        // A hit touches the mtime for LRU.
        let old = SystemTime::now() - Duration::from_secs(60);
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(old).unwrap();
        drop(file);
        let response = get_preview(&state, &format!("/items/{id}/preview?t=12.9")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(std::fs::metadata(&path).unwrap().modified().unwrap() > old);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lru_eviction_removes_oldest_and_honors_touched_hits() {
        let root = temp_dir("lru");
        let trickplay = Trickplay::with_limit(root.clone(), 12);
        let cache = trickplay.cache.clone();
        let small = b"\xFF\xD8\xFFx";
        assert_eq!(small.len(), 4);

        let a = root.join("id").join("0.jpg");
        let b = root.join("id").join("5.jpg");
        let c = root.join("id").join("10.jpg");
        let d = root.join("id").join("15.jpg");
        let e = root.join("id").join("20.jpg");
        assert!(cache.publish_bytes_sync(&a, small));
        assert!(cache.publish_bytes_sync(&b, small));
        assert!(cache.publish_bytes_sync(&c, small));
        assert_eq!(std::fs::read_dir(root.join("id")).unwrap().count(), 3);

        let now = SystemTime::now();
        for (offset, path) in [(300, &a), (200, &b), (100, &c)] {
            let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(now - Duration::from_secs(offset))
                .unwrap();
        }
        // Touch B through a cache hit, so it becomes newer than C.
        assert!(read_cache_sync(&b).is_some());

        // D pushes total to 16 > 12: oldest A goes.
        assert!(cache.publish_bytes_sync(&d, small));
        assert!(!a.exists());
        assert!(b.exists() && c.exists() && d.exists());

        // E evicts C, not the touched B.
        assert!(cache.publish_bytes_sync(&e, small));
        assert!(!a.exists());
        assert!(!c.exists());
        assert!(b.exists() && d.exists() && e.exists());
        let total: u64 = [&b, &d, &e]
            .iter()
            .map(|p| std::fs::metadata(p).unwrap().len())
            .sum();
        assert_eq!(total, 12);

        // Keeping the destination out of the eviction math replaces it cleanly.
        assert!(cache.publish_bytes_sync(&b, b"\xFF\xD8\xFFy"));
        assert!(b.exists() && d.exists() && e.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn oversize_write_is_not_published() {
        let root = temp_dir("oversize");
        let trickplay = Trickplay::with_limit(root.clone(), 8);
        let cache = trickplay.cache.clone();
        let dest = root.join("id").join("0.jpg");
        assert!(!cache.publish_bytes_sync(&dest, b"\xFF\xD8\xFFtoo-long"));
        assert!(!dest.exists());
        assert!(!root.join("id").join("0.jpg").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
