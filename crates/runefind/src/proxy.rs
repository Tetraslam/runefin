//! Loopback HTTP range-cache & offline stream proxy + background pre-warmer & downloader.
//!
//! `libmpv` always opens `http://127.0.0.1:<port>/proxy/stream/<item_id>`:
//! 1. If a completed offline download exists on disk, serves straight from local NVMe with full
//!    HTTP `206 Partial Content` support (works 100% offline).
//! 2. Otherwise, serves pre-warmed head (MKV headers / embedded ASS fonts) and tail (MKV Cues)
//!    ranges directly from `~/.cache/runefin/prewarm/` in <1ms, and streams uncached byte ranges
//!    upstream from Jellyfin.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use runefin_core::models::DownloadJob;

use crate::AppState;

const TAIL_PREWARM_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PrewarmMeta {
    total_len: u64,
    content_type: String,
    head_len: u64,
    tail_start: u64,
    tail_len: u64,
}

fn prewarm_paths(state: &AppState, item_id: &str) -> (PathBuf, PathBuf, PathBuf) {
    let safe = sanitize_id(item_id);
    (
        state.prewarm_dir.join(format!("{safe}.json")),
        state.prewarm_dir.join(format!("{safe}.head")),
        state.prewarm_dir.join(format!("{safe}.tail")),
    )
}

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

/// Pre-warms the head (first `prewarm_mib` MiB — covers MKV headers + embedded ASS fonts)
/// and tail (last 512 KiB — covers MKV Cues / MP4 trailing moov) of `item_id` on local NVMe.
pub async fn prewarm_item(state: Arc<AppState>, item_id: String) -> anyhow::Result<()> {
    let (meta_path, head_path, tail_path) = prewarm_paths(&state, &item_id);
    if meta_path.exists() && head_path.exists() {
        return Ok(());
    }

    let container = {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        if let Some(dl) = db.get_download(&item_id)?
            && dl.status == "completed"
        {
            return Ok(());
        }
        db.get_item(&item_id)?.and_then(|i| i.container)
    };
    let (jf, _) = state.client_and_user().await?;
    let url = jf.direct_stream_url(&item_id, container.as_deref());
    let prewarm_bytes =
        u64::from(state.config.read().await.playback.prewarm_mib.max(2)) * 1024 * 1024;

    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(8))
        .timeout(std::time::Duration::from_secs(60))
        .build()?;

    // HEAD to learn exact total size & content-type.
    let head_resp = http.head(&url).send().await?.error_for_status()?;
    let total_len = head_resp
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    if total_len == 0 {
        return Ok(());
    }
    let content_type = head_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("video/x-matroska")
        .to_string();

    let head_end = prewarm_bytes.min(total_len).saturating_sub(1);
    let r1 = http
        .get(&url)
        .header(header::RANGE, format!("bytes=0-{head_end}"))
        .send()
        .await?
        .error_for_status()?;
    let head_bytes = r1.bytes().await?;
    let tmp_head = head_path.with_extension("head.tmp");
    tokio::fs::write(&tmp_head, &head_bytes).await?;
    tokio::fs::rename(&tmp_head, &head_path).await?;

    let mut tail_start = total_len;
    let mut tail_len = 0u64;
    if total_len > head_bytes.len() as u64 + TAIL_PREWARM_BYTES {
        let ts = total_len - TAIL_PREWARM_BYTES;
        let te = total_len - 1;
        if let Ok(r2) = http
            .get(&url)
            .header(header::RANGE, format!("bytes={ts}-{te}"))
            .send()
            .await
            && r2.status().is_success()
            && let Ok(tb) = r2.bytes().await
        {
            let tmp_tail = tail_path.with_extension("tail.tmp");
            tokio::fs::write(&tmp_tail, &tb).await?;
            tokio::fs::rename(&tmp_tail, &tail_path).await?;
            tail_start = ts;
            tail_len = tb.len() as u64;
        }
    }

    let meta = PrewarmMeta {
        total_len,
        content_type,
        head_len: head_bytes.len() as u64,
        tail_start,
        tail_len,
    };
    let tmp_meta = meta_path.with_extension("json.tmp");
    tokio::fs::write(&tmp_meta, serde_json::to_vec(&meta)?).await?;
    tokio::fs::rename(&tmp_meta, &meta_path).await?;

    tracing::info!(
        item_id = %item_id,
        head_mib = head_bytes.len() / (1024 * 1024),
        tail_kib = tail_len / 1024,
        "prewarmed stream headers"
    );
    Ok(())
}

/// Downloads the full original file for `item_id` into `~/.local/share/runefin/offline/`.
pub fn spawn_download(state: Arc<AppState>, item_id: String) -> anyhow::Result<DownloadJob> {
    let (title, subtitle, container) = {
        let db = state.db.lock().map_err(|_| anyhow::anyhow!("db lock"))?;
        let item = db
            .get_item(&item_id)?
            .ok_or_else(|| anyhow::anyhow!("item {item_id} not found in local catalog"))?;
        let subtitle = item
            .series_name
            .clone()
            .or_else(|| item.library_name.clone())
            .unwrap_or_default();
        (item.name, subtitle, item.container)
    };

    let ext = container
        .as_deref()
        .and_then(|c| c.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 5 && s.chars().all(|ch| ch.is_ascii_alphanumeric()))
        .unwrap_or("mkv");
    let dest = state
        .offline_dir
        .join(format!("{}.{ext}", sanitize_id(&item_id)));

    let job = DownloadJob {
        item_id: item_id.clone(),
        title: title.clone(),
        subtitle: subtitle.clone(),
        status: "downloading".into(),
        bytes_downloaded: 0,
        total_bytes: 0,
        local_path: Some(dest.display().to_string()),
        error: None,
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    if let Ok(db) = state.db.lock() {
        let _ = db.upsert_download(&job);
    }
    state.emit(
        "download.progress",
        serde_json::to_value(&job).unwrap_or_default(),
    );

    let job_ret = job.clone();
    tokio::spawn(async move {
        let res = run_download_task(
            state.clone(),
            item_id.clone(),
            title.clone(),
            subtitle.clone(),
            container,
            dest,
        )
        .await;
        if let Err(e) = res {
            let failed = DownloadJob {
                item_id,
                title,
                subtitle,
                status: "failed".into(),
                bytes_downloaded: 0,
                total_bytes: 0,
                local_path: None,
                error: Some(e.to_string()),
                updated_at: chrono::Utc::now().to_rfc3339(),
            };
            if let Ok(db) = state.db.lock() {
                let _ = db.upsert_download(&failed);
            }
            state.emit(
                "download.progress",
                serde_json::to_value(&failed).unwrap_or_default(),
            );
        }
    });

    Ok(job_ret)
}

async fn run_download_task(
    state: Arc<AppState>,
    item_id: String,
    title: String,
    subtitle: String,
    container: Option<String>,
    dest: PathBuf,
) -> anyhow::Result<()> {
    let (jf, _) = state.client_and_user().await?;
    let url = jf.direct_stream_url(&item_id, container.as_deref());
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()?;
    let resp = http.get(&url).send().await?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);

    let tmp = dest.with_extension("part");
    let mut file = File::create(&tmp).await?;
    let mut stream = resp.bytes_stream();
    let mut downloaded = 0u64;
    let mut last_emit = std::time::Instant::now();

    while let Some(chunk) = stream.next().await {
        let bytes = chunk?;
        file.write_all(&bytes).await?;
        downloaded += bytes.len() as u64;

        if last_emit.elapsed() >= std::time::Duration::from_millis(400) {
            last_emit = std::time::Instant::now();
            let job = DownloadJob {
                item_id: item_id.clone(),
                title: title.clone(),
                subtitle: subtitle.clone(),
                status: "downloading".into(),
                bytes_downloaded: downloaded,
                total_bytes: total,
                local_path: Some(dest.display().to_string()),
                error: None,
                updated_at: chrono::Utc::now().to_rfc3339(),
            };
            if let Ok(db) = state.db.lock() {
                let _ = db.upsert_download(&job);
            }
            state.emit(
                "download.progress",
                serde_json::to_value(&job).unwrap_or_default(),
            );
        }
    }

    file.flush().await?;
    drop(file);
    tokio::fs::rename(&tmp, &dest).await?;

    let done = DownloadJob {
        item_id,
        title,
        subtitle,
        status: "completed".into(),
        bytes_downloaded: downloaded,
        total_bytes: total.max(downloaded),
        local_path: Some(dest.display().to_string()),
        error: None,
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    if let Ok(db) = state.db.lock() {
        let _ = db.upsert_download(&done);
    }
    state.emit(
        "download.progress",
        serde_json::to_value(&done).unwrap_or_default(),
    );
    Ok(())
}

/// Axum handler for `GET /proxy/stream/{id}` (full HTTP Range support for `libmpv`).
pub async fn stream_handler(
    State(state): State<Arc<AppState>>,
    Path(item_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);

    // 1. Check completed offline download first.
    let (offline_path, container) = match state.db.lock() {
        Ok(db) => {
            let offline = db
                .get_download(&item_id)
                .ok()
                .flatten()
                .filter(|d| d.status == "completed")
                .and_then(|d| d.local_path);
            let container = db
                .get_item(&item_id)
                .ok()
                .flatten()
                .and_then(|i| i.container);
            (offline, container)
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    if let Some(path) = offline_path
        && let Ok(resp) = serve_local_file(&PathBuf::from(&path), range_hdr.as_deref()).await
    {
        return resp;
    }

    // 2. Check if the requested Range lies completely inside our prewarmed head or tail chunk!
    let (meta_path, head_path, tail_path) = prewarm_paths(&state, &item_id);
    if let Ok(meta_bytes) = tokio::fs::read(&meta_path).await
        && let Ok(meta) = serde_json::from_slice::<PrewarmMeta>(&meta_bytes)
        && let Some(ref rh) = range_hdr
        && let Some((start, end)) = parse_byte_range(rh, meta.total_len)
    {
        if end < meta.head_len {
            if let Ok(resp) = serve_slice_from_file(
                &head_path,
                start,
                end,
                start,
                meta.total_len,
                &meta.content_type,
            )
            .await
            {
                return resp;
            }
        } else if meta.tail_len > 0 && start >= meta.tail_start && end < meta.total_len {
            let local_off = start - meta.tail_start;
            if let Ok(resp) = serve_slice_from_file(
                &tail_path,
                local_off,
                end - meta.tail_start,
                start,
                meta.total_len,
                &meta.content_type,
            )
            .await
            {
                return resp;
            }
        }
    }

    // 3. Stream directly from Jellyfin upstream, forwarding Range headers cleanly.
    let Ok((jf, _)) = state.client_and_user().await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "offline and item not downloaded",
        )
            .into_response();
    };
    let upstream_url = jf.direct_stream_url(&item_id, container.as_deref());
    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
    else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut req = client.get(&upstream_url);
    if let Some(ref rh) = range_hdr {
        req = req.header(header::RANGE, rh);
    }
    let Ok(upstream) = req.send().await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::OK);
    let mut builder = Response::builder().status(status);
    for h in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
    ] {
        if let Some(val) = upstream.headers().get(&h)
            && let Ok(v) = HeaderValue::from_bytes(val.as_bytes())
        {
            builder = builder.header(h, v);
        }
    }
    builder = builder.header(header::ACCEPT_RANGES, "bytes");
    let body = Body::from_stream(upstream.bytes_stream());
    builder
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn serve_local_file(path: &PathBuf, range_hdr: Option<&str>) -> anyhow::Result<Response> {
    let meta = tokio::fs::metadata(path).await?;
    let total = meta.len();
    let content_type = match path.extension().and_then(|e| e.to_str()) {
        Some("mp4") | Some("m4v") => "video/mp4",
        Some("webm") => "video/webm",
        _ => "video/x-matroska",
    };

    if let Some(rh) = range_hdr
        && let Some((start, end)) = parse_byte_range(rh, total)
    {
        return serve_slice_from_file(path, start, end, start, total, content_type).await;
    }

    let file = File::open(path).await?;
    let stream = tokio_stream::wrappers::ReceiverStream::new(file_to_chunks(file, 0, total));
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, total.to_string())
        .header(header::ACCEPT_RANGES, "bytes")
        .body(Body::from_stream(stream))?)
}

async fn serve_slice_from_file(
    path: &PathBuf,
    local_start: u64,
    local_end: u64,
    logical_start: u64,
    logical_total: u64,
    content_type: &str,
) -> anyhow::Result<Response> {
    let len = local_end - local_start + 1;
    let file = File::open(path).await?;
    let stream =
        tokio_stream::wrappers::ReceiverStream::new(file_to_chunks(file, local_start, len));
    let logical_end = logical_start + len - 1;
    Ok(Response::builder()
        .status(StatusCode::PARTIAL_CONTENT)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(
            header::CONTENT_RANGE,
            format!("bytes {logical_start}-{logical_end}/{logical_total}"),
        )
        .header(header::ACCEPT_RANGES, "bytes")
        .body(Body::from_stream(stream))?)
}

fn file_to_chunks(
    mut file: File,
    offset: u64,
    mut remaining: u64,
) -> tokio::sync::mpsc::Receiver<Result<axum::body::Bytes, std::io::Error>> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move {
        if offset > 0
            && let Err(e) = file.seek(std::io::SeekFrom::Start(offset)).await
        {
            let _ = tx.send(Err(e)).await;
            return;
        }
        let mut buf = vec![0u8; 256 * 1024];
        while remaining > 0 {
            let to_read = (buf.len() as u64).min(remaining) as usize;
            match file.read(&mut buf[..to_read]).await {
                Ok(0) => break,
                Ok(n) => {
                    remaining -= n as u64;
                    if tx
                        .send(Ok(axum::body::Bytes::copy_from_slice(&buf[..n])))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }
    });
    rx
}

fn parse_byte_range(header_val: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header_val.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (s, e) = spec.split_once('-')?;
    if s.is_empty() {
        let suffix: u64 = e.parse().ok()?;
        let start = total.saturating_sub(suffix);
        Some((start, total - 1))
    } else {
        let start: u64 = s.parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if e.is_empty() {
            total - 1
        } else {
            e.parse::<u64>().ok()?.min(total - 1)
        };
        if end < start {
            return None;
        }
        Some((start, end))
    }
}
