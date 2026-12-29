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
    let calls = Arc::new(AtomicI32::new(0));
    let upstream = Router::new().route(
        "/Items/show/PlaybackInfo",
        get({
            let choice = choice.clone();
            let calls = calls.clone();
            move |uri: Uri| async move {
                calls.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(std::time::Duration::from_millis(280)).await;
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
    let decide = async || {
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
        assert_eq!(decision.subtitle_index, None);
        decision
    };
    let first = decide().await;
    assert_eq!(first.audio_index, Some(2));
    choice.store(1, Ordering::Relaxed);
    let start = std::time::Instant::now();
    for _ in 0..10 {
        let cached = decide().await;
        assert_eq!(cached.audio_index, Some(2));
        assert_eq!(cached.stream_signature, first.stream_signature);
    }
    eprintln!("mean cached decision: {:?}", start.elapsed() / 10);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let progress = Request::post("/playback/progress")
        .header("content-type", "application/json")
        .body(Body::from(json!({"item_id":"show","position_secs":135,"duration_secs":1200,"paused":false,"stopped":false}).to_string())).unwrap();
    assert!(
        app.clone()
            .oneshot(progress)
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let updated = decide().await;
    assert_eq!(updated.audio_index, Some(1));
    assert_ne!(updated.stream_signature, first.stream_signature);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    task.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn restart_resumes_from_disk_unless_jellyfin_replaced_the_file() {
    use runefind::proxy;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::time::{Duration, timeout};

    for replaced in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            // Advertise ten bytes and close the socket after four. When the size
            // changes, even a syntactically valid 206 must trigger a fresh GET.
            let mut exchanges = vec![(None, "200 OK", 10, "", "abcd")];
            if replaced {
                exchanges.push((
                    Some("bytes=4-"),
                    "206 Partial Content",
                    7,
                    "Content-Range: bytes 4-10/11\r\n",
                    "EFGHIJK",
                ));
                exchanges.push((None, "200 OK", 11, "", "ABCDEFGHIJK"));
            } else {
                exchanges.push((
                    Some("bytes=4-"),
                    "206 Partial Content",
                    6,
                    "Content-Range: bytes 4-9/10\r\n",
                    "efghij",
                ));
            }
            for (expected, status, len, span, body) in exchanges {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                let mut range = None;
                while let Some(line) = lines.next_line().await.unwrap() {
                    if line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("range: ") {
                        range = Some(value.to_owned());
                    }
                }
                assert_eq!(range.as_deref(), expected);
                let reply = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nETag: \"v1\"\r\nContent-Length: {len}\r\n{span}\r\n{body}"
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let dir = std::env::temp_dir().join(format!("rf-restart-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let open = || {
            let db = Db::open(&dir.join("runefind.db")).unwrap();
            let state = AppState::isolated(Config::default(), db, dir.clone());
            *state.jellyfin.try_write().unwrap() =
                Some(JellyfinClient::new(&url, "fixture").unwrap());
            state
        };
        let run = async |state: &Arc<AppState>, restarting: bool| {
            let mut events = state.events.subscribe();
            if restarting {
                proxy::resume_queued(state).unwrap();
            } else {
                proxy::spawn_download(state.clone(), "movie".into()).unwrap();
            }
            timeout(Duration::from_secs(5), async {
                loop {
                    let event = events.recv().await.unwrap();
                    if matches!(
                        event.payload["status"].as_str(),
                        Some("failed" | "completed")
                    ) {
                        return state
                            .db
                            .lock()
                            .unwrap()
                            .get_download("movie")
                            .unwrap()
                            .unwrap();
                    }
                }
            })
            .await
            .unwrap()
        };
        {
            let state = open();
            state
                .db
                .lock()
                .unwrap()
                .upsert_items_batch(&[MediaItem {
                    id: "movie".into(),
                    item_type: "Movie".into(),
                    ..Default::default()
                }])
                .unwrap();
            let mut interrupted = run(&state, false).await;
            assert_eq!(interrupted.status, "failed");
            assert_eq!(interrupted.bytes_downloaded, 4);
            interrupted.status = "downloading".into();
            interrupted.bytes_downloaded = 1; // Last progress tick before the crash.
            state
                .db
                .lock()
                .unwrap()
                .upsert_download(&interrupted)
                .unwrap();
        }
        let state = open();
        proxy::recover(&state).unwrap();
        let job = state
            .db
            .lock()
            .unwrap()
            .get_download("movie")
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "queued");
        assert_eq!(job.bytes_downloaded, 4);
        let job = run(&state, true).await;
        assert_eq!(job.status, "completed", "{:?}", job.error);
        let expected = if replaced {
            "ABCDEFGHIJK"
        } else {
            "abcdefghij"
        };
        assert_eq!(
            std::fs::read_to_string(job.local_path.unwrap()).unwrap(),
            expected
        );
        timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
