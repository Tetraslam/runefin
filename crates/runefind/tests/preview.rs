//! Real decoder smoke test, isolated from the user's server and caches.
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use runefin_core::{Config, DownloadJob, JellyfinClient, MediaItem, TrickplayInfo};
use runefind::{AppState, api, db::Db};
use tower::ServiceExt;

const ID: &str = "0123456789abcdef0123456789abcdef";

async fn frame(app: &Router, secs: u32) -> Bytes {
    let req = Request::get(format!("/items/{ID}/preview?t={secs}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(
        res.headers()[header::CACHE_CONTROL],
        "public, max-age=604800"
    );
    let jpeg = to_bytes(res.into_body(), 512 * 1024).await.unwrap();
    assert!(jpeg.starts_with(&[0xff, 0xd8]) && jpeg.ends_with(&[0xff, 0xd9]));
    jpeg
}

#[tokio::test]
async fn shared_tile_yields_distinct_frames_and_offline_bucket_survives_source_removal() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let state = AppState::isolated(
        Config::default(),
        Db::open_in_memory().unwrap(),
        dir.clone(),
    );
    let video = state.offline_dir.join("movie.mkv");
    let tile = dir.join("tile.jpg");
    let status = Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=640x180:r=2:d=2",
        ])
        .args(["-frames:v", "1", "-update", "1"])
        .arg(&tile)
        .args(["-c:v", "mpeg4"])
        .arg(&video)
        .status();
    if matches!(&status, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    assert!(status.unwrap().success());
    let bytes = std::fs::read(tile).unwrap();
    let hits = Arc::new(AtomicUsize::default());
    let count = hits.clone();
    let jf = Router::new().route(
        &format!("/Videos/{ID}/Trickplay/320/0.jpg"),
        get(move || {
            count.fetch_add(1, Ordering::Relaxed);
            let bytes = bytes.clone();
            async move { bytes }
        }),
    );
    let movie = std::fs::read(&video).unwrap();
    let jf = jf.route(
        &format!("/Videos/{ID}/stream.mkv"),
        get(move || {
            let movie = movie.clone();
            async move { movie }
        }),
    );
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", tcp.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(tcp, jf).await.unwrap() });
    *state.jellyfin.write().await = Some(JellyfinClient::new(url, "fixture").unwrap());
    *state.user_id.write().await = Some(ID.into());
    let mut item = MediaItem {
        id: ID.into(),
        item_type: "Movie".into(),
        runtime_secs: 1200.,
        trickplay: Some(TrickplayInfo {
            width: 320,
            height: 180,
            tile_width: 2,
            tile_height: 1,
            thumbnail_count: 2,
            interval_ms: 1000,
            media_source_id: ID.into(),
        }),
        ..Default::default()
    };
    state
        .db
        .lock()
        .unwrap()
        .upsert_items_batch(std::slice::from_ref(&item))
        .unwrap();
    let app = api::router(state.clone());
    let (left, right) = tokio::join!(frame(&app, 0), frame(&app, 1));
    assert_ne!(left, right);
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    item.trickplay = None;
    let size = video.metadata().unwrap().len();
    {
        let mut db = state.db.lock().unwrap();
        db.upsert_items_batch(&[item]).unwrap();
        db.upsert_download(&DownloadJob {
            item_id: ID.into(),
            status: "completed".into(),
            title: String::new(),
            subtitle: String::new(),
            bytes_downloaded: size,
            total_bytes: size,
            local_path: Some(video.to_string_lossy().into()),
            error: None,
            updated_at: String::new(),
        })
        .unwrap();
    }
    let local = frame(&app, 0).await;
    assert_eq!(
        std::fs::read(dir.join("trickplay").join(ID).join("0.jpg")).unwrap(),
        local
    );
    std::fs::remove_file(video).unwrap();
    assert_eq!(frame(&app, 4).await, local);
    // A missing download and a cold cache must go through the real loopback proxy.
    std::fs::remove_file(dir.join("trickplay").join(ID).join("0.jpg")).unwrap();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    state.config.write().await.daemon_addr = tcp.local_addr().unwrap().to_string();
    let proxy = app.clone();
    let daemon = tokio::spawn(async move { axum::serve(tcp, proxy).await.unwrap() });
    assert_eq!(frame(&app, 0).await, local);
    daemon.abort();
    task.abort();
    std::fs::remove_dir_all(dir).unwrap();
}
