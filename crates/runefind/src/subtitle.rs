//! Resolve only catalogued external text streams. No caller-provided URLs or file paths.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use axum::body::Bytes;
use axum::extract::{Path as Route, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use runefin_core::{JellyfinClient, MediaItem};
use tokio::fs;
use tokio::io::AsyncReadExt;
use tokio::sync::OnceCell;

use crate::AppState;

const LIMIT: usize = 16 * 1024 * 1024;
type Fetch = Result<Bytes, StatusCode>;
pub(crate) type Flight = OnceCell<Fetch>;

struct Track<'a> {
    item: &'a str,
    source: &'a str,
    index: i32,
    ext: &'static str,
    mime: &'static str,
}

impl<'a> Track<'a> {
    fn resolve(item: &'a MediaItem, index: i32) -> Option<Self> {
        let source = item.media_source_id.as_deref().unwrap_or(&item.id);
        if index < 0
            || source.is_empty()
            || !source
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return None;
        }
        let mut matching = item.streams.iter().filter(|s| s.index == index);
        let s = matching.next()?;
        if matching.next().is_some() || !s.is_external || s.stream_type != "Subtitle" {
            return None;
        }
        let (ext, mime) = match s.codec.trim().to_ascii_lowercase().as_str() {
            "ass" | "ssa" => ("ass", "text/x-ssa"),
            "subrip" | "srt" => ("srt", "application/x-subrip"),
            "webvtt" | "vtt" => ("vtt", "text/vtt"),
            _ => return None,
        };
        Some(Self {
            item: &item.id,
            source,
            index,
            ext,
            mime,
        })
    }

    fn path(&self, video: &Path) -> PathBuf {
        video
            .with_added_extension("subs")
            .join(format!("{}.{}.{}", self.source, self.index, self.ext))
    }

    async fn fetch(&self, state: &AppState, jf: &JellyfinClient) -> Fetch {
        let url = jf
            .external_subtitle_url(self.item, self.source, self.index, self.ext)
            .map_err(|_| StatusCode::NOT_FOUND)?;
        let flight = {
            let mut map = state
                .subtitle_flights
                .lock()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            map.retain(|_, weak| weak.strong_count() > 0);
            let entry = map.entry(url.clone()).or_default();
            if let Some(existing) = Weak::upgrade(entry) {
                existing
            } else {
                let cell = Arc::new(Flight::new());
                *entry = Arc::downgrade(&cell);
                cell
            }
        };
        flight
            .get_or_init(|| fetch_bytes(state, jf, url))
            .await
            .clone()
    }
}

fn valid(data: &[u8]) -> bool {
    let text = data
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(data)
        .trim_ascii_start();
    !text.is_empty()
        && data.len() <= LIMIT
        && ![b"<html".as_slice(), b"<!doctype", b"<head", b"<body"]
            .iter()
            .any(|prefix| {
                text.get(..prefix.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
            })
}

async fn fetch_bytes(state: &AppState, jf: &JellyfinClient, url: String) -> Fetch {
    let mut response = state
        .subtitle_http
        .get(url)
        .header(header::AUTHORIZATION, jf.authorization_header())
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    if response.status() == StatusCode::NOT_FOUND {
        return Err(StatusCode::NOT_FOUND);
    }
    if response.status() != StatusCode::OK
        || response.content_length().is_some_and(|n| n > LIMIT as u64)
        || response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|s| s.to_ascii_lowercase().contains("html"))
    {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?
    {
        if chunk.len() > LIMIT - bytes.len() {
            return Err(StatusCode::BAD_GATEWAY);
        }
        bytes.extend_from_slice(&chunk);
    }
    valid(&bytes)
        .then(|| bytes.into())
        .ok_or(StatusCode::BAD_GATEWAY)
}

pub async fn handler(
    State(state): State<Arc<AppState>>,
    Route((id, index)): Route<(String, i32)>,
) -> Result<Response, StatusCode> {
    let item = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .get_item(&id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let track = Track::resolve(&item, index).ok_or(StatusCode::NOT_FOUND)?;
    let headers = [
        (header::CONTENT_TYPE, track.mime),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    if item.offline_status.as_deref() == Some("completed")
        && let Some(video) = item.offline_path.as_deref().map(Path::new)
        && video.parent() == Some(&state.offline_dir)
        && let Ok(file) = fs::File::open(track.path(video)).await
    {
        let mut data = Vec::new();
        if file
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut data)
            .await
            .is_ok()
            && valid(&data)
        {
            return Ok((headers, data).into_response());
        }
    }
    let jf = state
        .jellyfin
        .read()
        .await
        .clone()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok((headers, track.fetch(&state, &jf).await?).into_response())
}

pub(crate) async fn download_sidecars(
    state: &AppState,
    jf: &JellyfinClient,
    item: &MediaItem,
    video: &Path,
) {
    for stream in item
        .streams
        .iter()
        .filter(|s| s.is_external && s.stream_type == "Subtitle")
    {
        let Some(track) = Track::resolve(item, stream.index) else {
            continue;
        };
        let path = track.path(video);
        let saved = async {
            let bytes = track.fetch(state, jf).await.ok()?;
            fs::create_dir_all(path.parent()?).await.ok()?;
            let tmp = path.with_added_extension("part");
            if fs::write(&tmp, bytes).await.is_err() || fs::rename(&tmp, &path).await.is_err() {
                let _ = fs::remove_file(tmp).await;
                return None;
            }
            Some(())
        }
        .await;
        if saved.is_none() {
            state.emit(
                "download.subtitle_failed",
                serde_json::json!({"item_id":item.id,"index":stream.index}),
            );
        }
    }
}

pub(crate) fn remove_sidecars(video: &Path) {
    let _ = std::fs::remove_dir_all(video.with_added_extension("subs"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use axum::Router;
    use axum::body::to_bytes;
    use axum::http::{HeaderMap, Uri};
    use axum::routing::get;
    use runefin_core::{Config, DownloadJob, MediaStream};

    fn fixture() -> MediaItem {
        MediaItem {
            id: "episode".into(),
            media_source_id: Some("alternate".into()),
            streams: vec![MediaStream {
                index: 3,
                stream_type: "Subtitle".into(),
                is_external: true,
                codec: "ssa".into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn reject_ambiguous_or_unsafe_tracks_and_error_pages() {
        let mut item = fixture();
        item.streams.push(item.streams[0].clone());
        assert!(Track::resolve(&item, 3).is_none());
        item.streams.pop();
        item.media_source_id = Some("../other".into());
        assert!(Track::resolve(&item, 3).is_none());
        assert!(!valid(b"\xef\xbb\xbf  <!DOCTYPE html>"));
        assert!(!valid(b"\n  "));
        assert!(!valid(&vec![1; LIMIT + 1]));
    }

    #[tokio::test]
    async fn sidecar_survives_disconnect_but_not_source_change_or_delete() {
        const ASS: &str = "[Script Info]\r\nTitle: test\r\n";
        let stub = Router::new().route(
            "/Videos/episode/alternate/Subtitles/3/0/Stream.ass",
            get(|uri: Uri, headers: HeaderMap| async move {
                assert!(uri.query().is_none());
                assert!(
                    headers[header::AUTHORIZATION]
                        .to_str()
                        .unwrap()
                        .contains("sentinel")
                );
                ASS
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let jf = JellyfinClient::new(
            format!("http://{}", socket.local_addr().unwrap()),
            "sentinel",
        )
        .unwrap();
        let task = tokio::spawn(async move { axum::serve(socket, stub).await.unwrap() });
        let dir = std::env::temp_dir().join(format!("rf-sub-{}", uuid::Uuid::new_v4()));
        let state = AppState::isolated(
            Config::default(),
            Db::open_in_memory().unwrap(),
            dir.clone(),
        );
        let video = state.offline_dir.join("episode.mkv");
        fs::write(&video, b"video").await.unwrap();
        let mut item = fixture();
        download_sidecars(&state, &jf, &item, &video).await;
        task.abort();
        {
            let mut db = state.db.lock().unwrap();
            db.upsert_items_batch(std::slice::from_ref(&item)).unwrap();
            db.upsert_download(&DownloadJob {
                item_id: item.id.clone(),
                title: String::new(),
                subtitle: String::new(),
                status: "completed".into(),
                bytes_downloaded: 5,
                total_bytes: 5,
                local_path: Some(video.display().to_string()),
                error: None,
                updated_at: String::new(),
            })
            .unwrap();
        }
        let request = || handler(State(state.clone()), Route(("episode".into(), 3)));
        let response = request().await.unwrap();
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/x-ssa");
        assert_eq!(to_bytes(response.into_body(), LIMIT).await.unwrap(), ASS);
        item.media_source_id = Some("other".into());
        state
            .db
            .lock()
            .unwrap()
            .upsert_items_batch(&[item])
            .unwrap();
        assert_eq!(
            request().await.unwrap_err(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        remove_sidecars(&video);
        assert!(!video.with_added_extension("subs").exists());
        fs::remove_dir_all(dir).await.unwrap();
    }
}
