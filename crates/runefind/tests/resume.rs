use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};

use axum::body::{Body, to_bytes};
use axum::http::{Request, Uri};
use axum::routing::get;
use axum::{Json, Router};
use runefin_core::{Config, JellyfinClient, MediaItem, MediaStream, TrackDecision};
use runefind::{AppState, api, db::Db};
use serde_json::json;
use tower::ServiceExt;

#[tokio::test]
async fn changing_remembered_audio_invalidates_only_the_matching_source_decision() {
    let choice = Arc::new(AtomicI32::new(2));
    let upstream = Router::new().route(
        "/Items/show/PlaybackInfo",
        get({
            let choice = choice.clone();
            move |uri: Uri| async move {
                assert_eq!(uri.query(), Some("userId=viewer"));
                Json(json!({"MediaSources":[
                    {"Id":"wrong", "DefaultAudioStreamIndex":1},
                    {"Id":"selected", "DefaultAudioStreamIndex":choice.load(Ordering::Relaxed),
                     "DefaultSubtitleStreamIndex":-1,
                     "MediaStreams":[
                         {"Index":1,"Type":"Audio","Language":"eng","Codec":"aac"},
                         {"Index":2,"Type":"Audio","Language":"jpn","Codec":"aac"}
                     ]}
                ]}))
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let jf = JellyfinClient::new(
        format!("http://{}", socket.local_addr().unwrap()),
        "fixture",
    )
    .unwrap();
    let task = tokio::spawn(async move { axum::serve(socket, upstream).await.unwrap() });
    let mut db = Db::open_in_memory().unwrap();
    db.upsert_items_batch(&[MediaItem {
        id: "show".into(),
        item_type: "Episode".into(),
        series_id: Some("series".into()),
        media_source_id: Some("selected".into()),
        position_secs: 120.,
        runtime_secs: 1200.,
        default_audio_index: Some(1),
        streams: [(1, "eng"), (2, "jpn")]
            .into_iter()
            .map(|(index, language)| MediaStream {
                index,
                language: Some(language.into()),
                codec: "aac".into(),
                stream_type: "Audio".into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }])
    .unwrap();
    let dir = std::env::temp_dir().join(format!("rf-resume-{}", uuid::Uuid::new_v4()));
    let mut cfg = Config::default();
    cfg.decider.enabled = false;
    let state = AppState::isolated(cfg, db, dir.clone());
    *state.jellyfin.write().await = Some(jf);
    *state.user_id.write().await = Some("viewer".into());
    let app = api::router(state);
    let mut previous = String::new();
    for expected in [2, 1] {
        choice.store(expected, Ordering::Relaxed);
        let response = app
            .clone()
            .oneshot(
                Request::get("/tracks/show/decide")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.status().is_success());
        let decision: TrackDecision =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(decision.audio_index, Some(expected));
        assert_eq!(decision.subtitle_index, None);
        assert_ne!(decision.stream_signature, previous);
        previous = decision.stream_signature;
    }
    task.abort();
    std::fs::remove_dir_all(dir).unwrap();
}
