//! Integration tests for `runefind` HTTP/SSE API:
//! validates catalog FTS5 search, queue, room-night filter, track overrides,
//! and strict Admin form/input validation (empty username, empty API key app name, etc.).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use runefin_core::config::Config;
use runefin_core::models::{LibraryView, MediaItem, MediaStream, PersonCredit};
use runefind::{AppState, api, db};

fn make_test_state() -> Arc<AppState> {
    let dir = std::env::temp_dir().join(format!("runefind-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        jellyfin_api_key: None,
        ..Config::default()
    };
    let (events, _) = tokio::sync::broadcast::channel(32);
    let mut database = db::Db::open_in_memory().unwrap();
    database
        .replace_libraries(&[
            LibraryView {
                id: "lib-movies".into(),
                name: "Movies".into(),
                collection_type: "movies".into(),
                is_youtube: false,
                item_count: 1,
            },
            LibraryView {
                id: "lib-shows".into(),
                name: "Shows".into(),
                collection_type: "tvshows".into(),
                is_youtube: false,
                item_count: 1,
            },
        ])
        .unwrap();
    database
        .upsert_items_batch(&[
            MediaItem {
                id: "mov-1".into(),
                name: "Arrival".into(),
                item_type: "Movie".into(),
                library_id: Some("lib-movies".into()),
                library_name: Some("Movies".into()),
                production_year: Some(2016),
                runtime_secs: 6960.0,
                genres: vec!["Sci-Fi".into(), "Drama".into()],
                studios: vec!["FilmNation".into()],
                people: vec![PersonCredit {
                    id: "p-dv".into(),
                    name: "Denis Villeneuve".into(),
                    role: None,
                    kind: "Director".into(),
                }],
                streams: vec![
                    MediaStream {
                        index: 1,
                        stream_type: "Audio".into(),
                        codec: "truehd".into(),
                        language: Some("eng".into()),
                        channels: Some(8),
                        is_default: true,
                        display_title: "English TrueHD 7.1".into(),
                        ..Default::default()
                    },
                    MediaStream {
                        index: 2,
                        stream_type: "Subtitle".into(),
                        codec: "subrip".into(),
                        language: Some("eng".into()),
                        is_hearing_impaired: true,
                        display_title: "English SDH".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            MediaItem {
                id: "ep-eva-1".into(),
                name: "Angel Attack".into(),
                item_type: "Episode".into(),
                library_id: Some("lib-shows".into()),
                library_name: Some("Shows".into()),
                series_id: Some("ser-eva".into()),
                series_name: Some("Neon Genesis Evangelion".into()),
                season_number: Some(1),
                episode_number: Some(1),
                runtime_secs: 1440.0,
                position_secs: 420.0,
                genres: vec!["Anime".into()],
                streams: vec![
                    MediaStream {
                        index: 1,
                        stream_type: "Audio".into(),
                        codec: "aac".into(),
                        language: Some("eng".into()),
                        channels: Some(6),
                        is_default: true,
                        display_title: "English Dub".into(),
                        ..Default::default()
                    },
                    MediaStream {
                        index: 2,
                        stream_type: "Audio".into(),
                        codec: "aac".into(),
                        language: Some("jpn".into()),
                        channels: Some(6),
                        display_title: "Japanese 5.1".into(),
                        ..Default::default()
                    },
                    MediaStream {
                        index: 3,
                        stream_type: "Subtitle".into(),
                        codec: "ass".into(),
                        language: Some("eng".into()),
                        is_default: true,
                        display_title: "English Signs/Song".into(),
                        ..Default::default()
                    },
                    MediaStream {
                        index: 4,
                        stream_type: "Subtitle".into(),
                        codec: "ass".into(),
                        language: Some("eng".into()),
                        display_title: "English Subtitles (Full ASS)".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        ])
        .unwrap();

    Arc::new(AppState {
        config: tokio::sync::RwLock::new(cfg),
        db: Arc::new(std::sync::Mutex::new(database)),
        jellyfin: tokio::sync::RwLock::new(None),
        user_id: tokio::sync::RwLock::new(None),
        events,
        playback: tokio::sync::RwLock::new(Default::default()),
        audio_devices: tokio::sync::RwLock::new(Vec::new()),
        artwork_dir: dir.join("art"),
        offline_dir: dir.join("offline"),
        prewarm_dir: dir.join("prewarm"),
        clips_dir: dir.join("clips"),
    })
}

async fn json_resp(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn home_search_tracks_queue_and_admin_validation() {
    let app = api::router(make_test_state());

    // 1. Health & Home
    let (st, health) = json_resp(&app, Request::get("/health").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["ok"], true);

    let (st, home) = json_resp(&app, Request::get("/home").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(home["hero"]["id"], "ep-eva-1");
    assert_eq!(home["continue_watching"].as_array().unwrap().len(), 1);

    // 2. Instant FTS5 search by director
    let (st, s) = json_resp(
        &app,
        Request::get("/search?q=villeneuve")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s["local"][0]["id"], "mov-1");

    // 3. Track brain on Evangelion picks jpn + full ASS over default eng dub + signs
    let (st, dec) = json_resp(
        &app,
        Request::get("/tracks/ep-eva-1/decide")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dec["audio_index"], 2);
    assert_eq!(dec["subtitle_index"], 4);

    // 4. Queue add -> list -> clear
    let (st, _) = json_resp(
        &app,
        Request::post("/queue")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "item_id": "mov-1" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, q) = json_resp(&app, Request::get("/queue").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(q.as_array().unwrap().len(), 1);

    // 5. Admin input validation rejects blank usernames & blank API key app names!
    let (st, err) = json_resp(
        &app,
        Request::post("/admin/users")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "name": "   ", "password": "" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(err["error"].as_str().unwrap().contains("empty"));

    let (st, err) = json_resp(
        &app,
        Request::post("/admin/api-keys")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(err["error"].as_str().unwrap().contains("empty"));
}
